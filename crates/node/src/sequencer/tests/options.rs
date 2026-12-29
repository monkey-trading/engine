//! Option series on a node's sequencer under the dev genesis, which names the option bounds: the operator
//! lists a BTC-USD call and sets its expiry's volatility surface through signed admin commands, a price
//! derives its mark from the index, the surface and the sequenced time, and a restart recovers the same
//! marks and the same root. Run by `scripts/dev-option-marks.sh`.

use super::*;

use chrono::{DateTime, TimeZone, Utc};
use engine_core::command::Command;
use engine_core::eip712;
use engine_core::event::Event;
use engine_core::market::MarketSpec;
use engine_core::options::{OptionKind, OptionSpec, SurfaceChange, price, vol_at};
use engine_core::price::SourceQuote;
use engine_core::{Engine, Fixed};
use k256::ecdsa::SigningKey;

use crate::admin::sign;
use crate::clock::Clock;
use crate::test_support::sources_of;

const START: Millis = 1_792_530_000_000;
const DAY: Duration = Duration::from_secs(86_400);
/// The BTC-USD market the dev genesis lists, and the call's market id.
const BTC: u32 = 1;
const CALL: u32 = 900;

/// A sequencer recovered from the log in `dir` on a test clock, with genesis run when `genesis`.
fn start(dir: &Path, clock: &Arc<TestClock>, genesis: bool) -> Sequencer {
    let cfg = SequencerConfig {
        clock: clock.clone(),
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

/// The operator signs `command` as the next admin command, returning the engine's events.
fn operate(seq: &mut Sequencer, clock: &TestClock, command: AdminCommand) -> Vec<Event> {
    let key = SigningKey::from_slice(&[0x42; 32]).unwrap();
    let nonce = seq.engine.next_request_nonce(eip712::address(key.verifying_key()));
    let signed = sign(&key, &seq.operator, command, nonce, clock.now_ms() + 150_000);
    seq.sequence(Command::SignedAdmin(Box::new(signed))).unwrap().expect("admitted").to_vec()
}

/// Two venues quote BTC-USD at `mid` at the clock's time.
fn price_btc(seq: &mut Sequencer, clock: &TestClock, mid: &str) {
    let quotes = sources_of(BTC)
        .map(|source| SourceQuote {
            source: source.into(),
            mid: mid.parse().unwrap(),
            ts: clock.now_ms(),
            contract: None,
        })
        .to_vec();
    seq.sequence(Command::Prices { market: BTC, quotes }).unwrap();
}

fn mark(engine: &Engine) -> Option<Fixed> {
    engine.markets()[&CALL].mark
}

#[test]
fn dev_scenario_an_option_series_is_marked_from_the_index_the_surface_and_time_and_recovers() {
    let dir = scratch_dir("option-marks");
    let clock = Arc::new(TestClock::at(START));
    let mut seq = start(&dir, &clock, true);
    let config = seq.engine.params().unwrap().options.expect("the dev genesis names the option bounds");
    price_btc(&mut seq, &clock, "100000");

    // The operator lists a call struck at the money, expiring in 30 days, on BTC-USD's own listing.
    let expiry: DateTime<Utc> = Utc.timestamp_millis_opt(clock.now_ms() + 30 * 86_400_000).unwrap();
    let strike: Fixed = "100000".parse().unwrap();
    let btc: MarketSpec = seq.engine.markets()[&BTC].spec.clone();
    let spec = MarketSpec {
        id: CALL,
        symbol: "BTC-USD-30D-100000-C".into(),
        option: Some(OptionSpec { underlying: BTC, kind: OptionKind::Call, strike, expiry }),
        guaranteed_stop: None,
        // A series takes no venue quote, so names none of BTC-USD's sources.
        sources: Vec::new(),
        ..btc
    };
    assert_eq!(operate(&mut seq, &clock, AdminCommand::UpsertMarket(spec)), [Event::AdminApplied]);
    assert!(mark(&seq.engine).is_none() && !seq.engine.markets()[&CALL].open);

    // A surface outside the bounds is refused; one inside prices the call at the index.
    let surface = |level: &str| {
        AdminCommand::SetOptionSurface(SurfaceChange {
            underlying: BTC,
            expiry,
            level: level.parse().unwrap(),
            skew: "-0.2".parse().unwrap(),
            curvature: "0.5".parse().unwrap(),
        })
    };
    let events = operate(&mut seq, &clock, surface("9"));
    assert!(matches!(&events[..], [Event::AdminRejected { reason }] if reason.contains("outside")), "{events:?}");
    assert_eq!(operate(&mut seq, &clock, surface("0.6")), [Event::AdminApplied]);
    let expected = |seq: &Sequencer, clock: &TestClock, spot: &str| {
        let held = seq.engine.option_surface(BTC, expiry.timestamp_millis()).expect("set above");
        let spot: Fixed = spot.parse().unwrap();
        let vol = vol_at(&config, held, spot, strike).unwrap();
        price(OptionKind::Call, spot, strike, vol, expiry.timestamp_millis() - clock.now_ms()).unwrap()
    };
    assert_eq!(mark(&seq.engine), Some(expected(&seq, &clock, "100000")));

    // The mark follows the index, then time: a day on, at the same index, the call is worth less.
    clock.advance(Duration::from_secs(1));
    price_btc(&mut seq, &clock, "103000");
    let up = mark(&seq.engine).unwrap();
    assert_eq!(Some(up), Some(expected(&seq, &clock, "103000")));
    assert!(up > expected(&seq, &clock, "100000"));
    clock.advance(DAY);
    // Trusted time admits a stamp only near a recent sample, so a day on takes a new one.
    seq.trust(sample_around(clock.as_ref())).unwrap();
    // The day's rollover is observed in the same command.
    let events = operate(&mut seq, &clock, surface("0.6"));
    assert_eq!(events.last(), Some(&Event::AdminApplied), "{events:?}");
    price_btc(&mut seq, &clock, "103000");
    let later = mark(&seq.engine).unwrap();
    assert!(later < up, "a day of time value is gone: {later} against {up}");
    assert_eq!(later, expected(&seq, &clock, "103000"));
    let root = seq.engine.state_root();
    drop(seq);

    // A restart replays the log to the same marks, surface and root.
    let mut recovered = start(&dir, &clock, false);
    assert_eq!(mark(&recovered.engine), Some(later));
    assert_eq!(recovered.engine.state_root(), root);
    assert!(recovered.engine.option_surface(BTC, expiry.timestamp_millis()).is_some());
}
