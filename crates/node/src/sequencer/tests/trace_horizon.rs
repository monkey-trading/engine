//! The dispute's horizon on a node's sequencer, built with `short-horizon`'s 2^8 units a command, under the dev
//! genesis on a test clock, in three legs, each on a node of its own and ending in a restart that replays the log to
//! the same root. Run by `scripts/dev-trace-horizon.sh`.
//!
//! 1. Clients hold BTC-USD, and a quiet price there fits the horizon. The node then stops for 400 days: the commands
//!    that catch up are deferred where their counts reach the horizon, and the sequencer sequences more `Tick`s until
//!    a price stamped at the end applies undeferred.
//! 2. Clients hold BTC-USD at ten times their cash, and a crash whose close-outs pass the horizon is undone and
//!    refused under Critical `trace_horizon_refused`; the next price applies, and every unit of the log runs again
//!    from its witness, the refusal's return from the witness of the state before the crash.
//! 3. So many clients hold BTC-USD that a day's rollover alone passes the horizon: the catch-up's `Tick` is refused
//!    naming the rollover, sequencing halts under Critical `trace_horizon_stalled`, the price that waited on it is
//!    answered with nothing, and a restart halts again.

use super::*;

use engine_core::Fixed;
use engine_core::command::{Command, OrderKind, OrderRequest};
use engine_core::event::Event;
use engine_core::machine::{Horizon, TRACE_HORIZON, TRACE_RESERVE};
use engine_core::price::SourceQuote;
use engine_core::types::Side;

use crate::clock::Clock;
use crate::test_support::{Alert, access, capture_alerts};

const START: Millis = 1_792_530_000_000;
const DAY: Duration = Duration::from_secs(86_400);
/// The BTC-USD market the dev genesis lists.
const BTC: u32 = 1;
/// The clients that hold BTC-USD in the 400 days' leg.
const HOLDERS: usize = 20;
/// The clients at ten times their cash in the crash leg, enough that their close-outs pass the horizon.
const LEVERED: usize = 90;
/// The clients the rollover leg charges, enough that one rollover passes the horizon.
const CHARGED: usize = 240;

/// A sequencer recovered from the log in `dir` on a test clock, screening against the test source, with genesis run
/// when `genesis`.
fn start(dir: &Path, clock: &Arc<TestClock>, genesis: bool) -> Sequencer {
    let cfg = SequencerConfig {
        clock: clock.clone(),
        access_policy: Some(access::policy()),
        genesis: finished_genesis(&log_entries(dir)),
        ..sequencer_config(dir, watch::channel(Manifest::default()).0)
    };
    let mut seq = Sequencer::recover(
        cfg,
        Arc::new(EnclaveKey::test_key()),
        broadcast::channel(16).0,
        mpsc::unbounded_channel().0,
    )
    .unwrap();
    if genesis {
        seq.activate_protocol().unwrap();
        seq.genesis(&dev_config().genesis).unwrap();
    }
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq
}

/// Sequences `cmd`, admitted, returning its events.
fn sequence(seq: &mut Sequencer, cmd: Command) -> Vec<Event> {
    seq.sequence(cmd).unwrap().expect("admitted").to_vec()
}

/// Two venues quote BTC-USD at `mid` at the clock's time.
fn price_btc(seq: &mut Sequencer, clock: &TestClock, mid: &str) -> Vec<Event> {
    let quotes = ["venue-a", "venue-b"]
        .map(|source| SourceQuote {
            source: source.into(),
            mid: mid.parse().unwrap(),
            ts: clock.now_ms(),
            contract: None,
        })
        .to_vec();
    sequence(seq, Command::Prices { market: BTC, quotes })
}

/// The seeds of `n` clients: none the operator's key or the screening source's.
fn clients(n: usize) -> impl Iterator<Item = u8> {
    (1..=u8::MAX).filter(|seed| ![0x42, 0x77].contains(seed)).take(n)
}

/// Client `seed`, declared, funded with `cash` USD and long `qty` BTC-USD.
fn holder(seq: &mut Sequencer, seed: u8, cash: i64, qty: &str) {
    let account = access::account(seed);
    assert!(matches!(sequence(seq, access::declaration(&seq.engine, seed))[..], [Event::EligibilityAttested { .. }]));
    let funding =
        access::funding(&seq.engine, Some(account), Some(account), Fixed::from_int(cash), &format!("0x{seed:02x}:1"));
    assert_eq!(sequence(seq, funding), [Event::Deposited { account, amount: Fixed::from_int(cash) }]);
    let request = OrderRequest {
        account,
        client_id: u64::from(seed),
        market: BTC,
        side: Side::Buy,
        qty: qty.parse().unwrap(),
        kind: OrderKind::Market { quoted: "100000".parse().unwrap(), max_slippage_bps: None },
        reduce_only: false,
        take_profit: None,
        stop_loss: None,
        trail_bps: None,
        guaranteed_stop: false,
        auth: None,
    };
    let events = sequence(seq, access::order(&seq.engine, seed, request));
    assert!(events.iter().any(|event| matches!(event, Event::Fill(_))), "{events:?}");
}

#[test]
fn dev_scenario_a_catch_up_defers_where_its_count_reaches_the_horizon_and_a_quiet_price_fits() {
    let horizon = Horizon::RELEASE;
    assert_eq!((horizon.units, horizon.reserve), (TRACE_HORIZON, TRACE_RESERVE));
    assert_eq!(TRACE_HORIZON, 1 << 8, "the scenario runs on the short-horizon build");
    let dir = scratch_dir("trace-horizon");
    let clock = Arc::new(TestClock::at(START));
    let mut seq = start(&dir, &clock, true);
    sequence(&mut seq, crate::test_support::empty_custody_frontier());
    price_btc(&mut seq, &clock, "100000");
    for seed in clients(HOLDERS) {
        holder(&mut seq, seed, 10_000, "0.05");
    }

    // A quiet price on BTC-USD, the market every client holds, is counted and fits the horizon.
    clock.advance(Duration::from_secs(1));
    let events = price_btc(&mut seq, &clock, "100010");
    assert!(!events.iter().any(|event| matches!(event, Event::TraceHorizonRefused { .. })), "{events:?}");
    let quiet = seq.engine.trace_units().expect("a price on the short horizon is counted");
    assert!(quiet < horizon.guard_at(), "a quiet price took {quiet} units");

    // The node stops for 400 days. A price stamped at the end waits for the catch-up the sequencer sequences first.
    clock.advance(400 * DAY);
    seq.trust(sample_around(clock.as_ref())).unwrap();
    let before = log_entries(&dir).len();
    let events = price_btc(&mut seq, &clock, "100020");
    assert!(!events.iter().any(|event| matches!(event, Event::CatchUpDeferred { .. })), "{events:?}");
    seq.flush().unwrap();
    let entries = log_entries(&dir);
    let ticks: Vec<&CommandEntry> = entries[before..]
        .iter()
        .filter_map(|entry| match entry {
            LogEntry::Command(command) if matches!(command.sequenced.cmd, Command::Tick) => Some(command),
            _ => None,
        })
        .collect();
    assert!(ticks.len() >= 2, "the catch-up took {} ticks", ticks.len());

    // Each catch-up tick is deferred only where its count reached the horizon less its reserve, or where the 366
    // boundaries a command catches up on ran out: replayed, a tick the horizon deferred counted exactly that many.
    let mut replayed = replay(&entries).unwrap();
    let mut engine = Engine::new();
    let mut horizon_deferrals = 0;
    for entry in &entries {
        let LogEntry::Command(command) = entry else { continue };
        engine.apply(&command.sequenced).unwrap();
        let events = command.events.as_deref().unwrap_or_default();
        let deferred = events.iter().any(|event| matches!(event, Event::CatchUpDeferred { .. }));
        let units = engine.trace_units();
        if units == Some(horizon.guard_at()) {
            assert!(deferred, "seq {} reached the horizon and was not deferred: {events:?}", command.sequenced.seq);
            horizon_deferrals += 1;
        } else if let Some(units) = units {
            assert!(units < horizon.guard_at(), "seq {} took {units} units", command.sequenced.seq);
        }
    }
    assert!(horizon_deferrals >= 1, "no tick reached the horizon");

    // A restart replays the log to the same root.
    let root = seq.engine.state_root();
    assert_eq!(replayed.engine.state_root(), root);
    drop(seq);
    let mut recovered = start(&dir, &clock, false);
    assert_eq!(recovered.engine.state_root(), root);
}

#[test]
fn dev_scenario_a_crash_past_the_horizon_is_refused_under_the_alert_and_the_next_price_applies() {
    let (_guard, mut alerts) = capture_alerts();
    let dir = scratch_dir("trace-horizon-crash");
    let clock = Arc::new(TestClock::at(START));
    let mut seq = start(&dir, &clock, true);
    sequence(&mut seq, crate::test_support::empty_custody_frontier());
    price_btc(&mut seq, &clock, "100000");
    for seed in clients(LEVERED) {
        holder(&mut seq, seed, 1_000, "0.1");
    }

    // A 15% fall puts every client below its close-out level, and closing them out passes the horizon: the price is
    // undone and refused, and the node pages but goes on.
    clock.advance(Duration::from_secs(1));
    let events = price_btc(&mut seq, &clock, "85000");
    assert_eq!(events, vec![Event::TraceHorizonRefused { horizon: TRACE_HORIZON, boundary: None }]);
    let raised = drain(&mut alerts);
    assert!(raised.iter().any(|alert| named(alert, "trace_horizon_refused")), "{raised:?}");
    assert!(!seq.halted());
    let held = clients(LEVERED)
        .filter(|seed| seq.engine.accounts()[&access::account(*seed)].position(BTC).qty.is_positive())
        .count();
    assert_eq!(held, LEVERED, "no client was closed out");

    let refused = seq.engine.last_seq();

    // The next price, a quiet one, applies.
    clock.advance(Duration::from_secs(1));
    let events = price_btc(&mut seq, &clock, "100010");
    assert!(!events.iter().any(|event| matches!(event, Event::TraceHorizonRefused { .. })), "{events:?}");

    // A restart replays the log to the same root.
    let root = seq.engine.state_root();
    seq.flush().unwrap();
    assert_eq!(replay(&log_entries(&dir)).unwrap().engine.state_root(), root);
    drop(seq);
    assert_eq!(start(&dir, &clock, false).engine.state_root(), root);

    // As `engine replay --micro-steps --witness` runs it, every unit of the refused price, its return to the state
    // before it among them, reaches the whole replay's claim from its witness.
    let mut proved = None;
    crate::micro_steps::witness::replay(&dir, |witnessed| {
        if Some(witnessed.seq) == refused {
            proved = Some(witnessed.proved);
        }
    })
    .unwrap();
    assert!(proved.is_some_and(|proved| proved > 1), "{proved:?}");
}

#[test]
fn dev_scenario_a_rollover_that_alone_passes_the_horizon_halts_sequencing() {
    let (_guard, mut alerts) = capture_alerts();
    let dir = scratch_dir("trace-horizon-stall");
    let clock = Arc::new(TestClock::at(START));
    let mut seq = start(&dir, &clock, true);
    sequence(&mut seq, crate::test_support::empty_custody_frontier());
    price_btc(&mut seq, &clock, "100000");
    for seed in clients(CHARGED) {
        holder(&mut seq, seed, 10_000, "0.05");
    }

    // A day on, a price waits for the catch-up, whose first boundary, the rollover charging every client, passes the
    // horizon alone: its `Tick` is refused naming it, sequencing halts, and the price is answered with nothing.
    clock.advance(DAY + Duration::from_secs(1));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    let rollover = seq.engine.next_rollover().expect("a rollover is due");
    assert!(rollover < clock.now_ms());
    seq.flush().unwrap();
    let before = log_entries(&dir).len();
    let quotes = ["venue-a", "venue-b"]
        .map(|source| SourceQuote {
            source: source.into(),
            mid: "100010".parse().unwrap(),
            ts: clock.now_ms(),
            contract: None,
        })
        .to_vec();
    assert!(seq.sequence(Command::Prices { market: BTC, quotes: quotes.clone() }).unwrap().is_none());
    seq.flush().unwrap();
    let logged: Vec<CommandEntry> = log_entries(&dir)[before..]
        .iter()
        .filter_map(|entry| if let LogEntry::Command(command) = entry { Some(command.clone()) } else { None })
        .collect();
    let [tick] = logged.as_slice() else { panic!("one command logged: {logged:?}") };
    assert!(matches!(tick.sequenced.cmd, Command::Tick));
    let refused = Event::TraceHorizonRefused { horizon: TRACE_HORIZON, boundary: Some(rollover) };
    assert_eq!(tick.events.as_deref(), Some(&[refused][..]));
    let raised = drain(&mut alerts);
    assert!(raised.iter().any(|alert| named(alert, "trace_horizon_stalled")), "{raised:?}");
    assert!(seq.halted() && !seq.stopped(), "the stall halts stamps and leaves the log sealable");
    assert_eq!(seq.metrics.trace_horizon_stalled.get(), 1);

    // A restart replays the log to the same root, and halts again at the same catch-up.
    let root = seq.engine.state_root();
    assert_eq!(replay(&log_entries(&dir)).unwrap().engine.state_root(), root);
    drop(seq);
    let mut recovered = start(&dir, &clock, false);
    assert_eq!(recovered.engine.state_root(), root);
    assert!(recovered.sequence(Command::Prices { market: BTC, quotes }).unwrap().is_none());
    assert!(recovered.halted());
}

/// The alerts raised so far.
fn drain(alerts: &mut mpsc::UnboundedReceiver<Alert>) -> Vec<Alert> {
    std::iter::from_fn(|| alerts.try_recv().ok()).collect()
}

/// Whether `alert` is the Critical `name`.
fn named(alert: &Alert, name: &str) -> bool {
    alert.get("alert").map(String::as_str) == Some(name) && alert.get("level").map(String::as_str) == Some("ERROR")
}
