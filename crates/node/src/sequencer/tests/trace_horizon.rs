//! The dispute's horizon on a node's sequencer, built with `short-horizon`'s 2^9 units a command, under the dev
//! genesis on a test clock. Clients hold BTC-USD, and a quiet price there fits the horizon. The node then stops for
//! 400 days: the commands that catch up are deferred where their counts reach the horizon, and the sequencer
//! sequences more `Tick`s until a price stamped at the end applies undeferred. A restart replays the log to the same
//! root. Run by `scripts/dev-trace-horizon.sh`.

use super::*;

use engine_core::Fixed;
use engine_core::command::{Command, OrderKind, OrderRequest};
use engine_core::event::Event;
use engine_core::machine::{Horizon, TRACE_HORIZON, TRACE_RESERVE};
use engine_core::price::SourceQuote;
use engine_core::types::Side;

use crate::clock::Clock;
use crate::test_support::access;

const START: Millis = 1_792_530_000_000;
const DAY: Duration = Duration::from_secs(86_400);
/// The BTC-USD market the dev genesis lists.
const BTC: u32 = 1;
/// The clients that hold BTC-USD.
const HOLDERS: u8 = 20;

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

/// Client `seed`, declared, funded with 10,000 USD and long 0.05 BTC-USD.
fn holder(seq: &mut Sequencer, seed: u8) {
    let account = access::account(seed);
    assert!(matches!(sequence(seq, access::declaration(&seq.engine, seed))[..], [Event::EligibilityAttested { .. }]));
    let funding =
        access::funding(&seq.engine, Some(account), Some(account), Fixed::from_int(10_000), &format!("0x{seed:02x}:1"));
    assert_eq!(sequence(seq, funding), [Event::Deposited { account, amount: Fixed::from_int(10_000) }]);
    let request = OrderRequest {
        account,
        client_id: u64::from(seed),
        market: BTC,
        side: Side::Buy,
        qty: "0.05".parse().unwrap(),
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
    assert_eq!(TRACE_HORIZON, 1 << 9, "the scenario runs on the short-horizon build");
    let dir = scratch_dir("trace-horizon");
    let clock = Arc::new(TestClock::at(START));
    let mut seq = start(&dir, &clock, true);
    sequence(&mut seq, crate::test_support::empty_custody_frontier());
    price_btc(&mut seq, &clock, "100000");
    for seed in 1..=HOLDERS {
        holder(&mut seq, seed);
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
