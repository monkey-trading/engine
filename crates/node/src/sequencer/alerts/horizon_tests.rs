//! The horizon's alerts on a node's sequencer under the dev genesis, its engine set to small horizons: a price that
//! reaches one is refused under Critical `trace_horizon_refused` past Warning `trace_horizon_near`, each refused
//! command an episode of its own, and sequencing goes on; a `Tick` that reaches one halts sequencing under Critical
//! `trace_horizon_stalled`, which `/v1/status` reads from the gauge. The node's checks of an admin or required
//! command's outcome read a refusal at the horizon as a refusal.

use std::sync::Arc;

use engine_core::command::Command;
use engine_core::event::Event;
use engine_core::machine::Horizon;
use engine_core::price::SourceQuote;
use tokio::sync::{broadcast, mpsc, watch};

use crate::alerts::{Status, capture_until_dropped, pages_for};
use crate::clock::Clock;
use crate::clock::test_clock::TestClock;
use crate::log::{LogEntry, Manifest};
use crate::sequencer::genesis::{HORIZON_REFUSAL, rejection};
use crate::sequencer::required::refusal;
use crate::sequencer::{Sequencer, SequencerConfig};
use crate::tee::EnclaveKey;
use crate::test_support::{
    Alert, capture_alerts, dev_config, log_entries, sample_around, scratch_dir, sequencer_config,
};

const START: i64 = 1_792_530_000_000;

#[test]
fn a_refused_price_pages_and_sequencing_goes_on_while_a_refused_tick_halts_it() {
    let (_guard, mut alerts) = capture_alerts();
    let dir = scratch_dir("horizon-alerts");
    let clock = Arc::new(TestClock::at(START));
    let cfg = SequencerConfig { clock: clock.clone(), ..sequencer_config(&dir, watch::channel(Manifest::default()).0) };
    let mut seq = Sequencer::recover(
        cfg,
        Arc::new(EnclaveKey::test_key()),
        broadcast::channel(16).0,
        mpsc::unbounded_channel().0,
    )
    .unwrap();
    seq.activate_protocol().unwrap();
    seq.genesis(&dev_config().genesis).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    // A horizon whose sixteenth every command's bound reaches, so each is counted.
    seq.engine.set_horizon(Horizon { units: 1 << 24, reserve: 1 << 12 });
    let price = |seq: &mut Sequencer, mid: &str| {
        let quotes = ["venue-a", "venue-b"]
            .map(|source| SourceQuote {
                source: source.into(),
                mid: mid.parse().unwrap(),
                ts: clock.now_ms(),
                contract: None,
            })
            .to_vec();
        seq.sequence(Command::Prices { market: 1, quotes }).unwrap().expect("admitted").to_vec()
    };
    price(&mut seq, "100000");
    let units = seq.engine.trace_units().expect("counted");

    // A horizon whose guard falls short of a price's units refuses the next price, and the node goes on.
    let horizon = Horizon { units: units - 2 + 16, reserve: 16 };
    seq.engine.set_horizon(horizon);
    let refused = price(&mut seq, "100010");
    assert_eq!(refused, vec![Event::TraceHorizonRefused { horizon: horizon.units, boundary: None }]);
    let raised = drain(&mut alerts);
    assert!(raised.iter().any(|alert| named(alert, "trace_horizon_near", "WARN")), "{raised:?}");
    assert!(raised.iter().any(|alert| named(alert, "trace_horizon_refused", "ERROR")), "{raised:?}");
    assert!(!seq.halted());
    assert_eq!(seq.metrics.trace_horizon_stalled.get(), 0);

    // A `Tick` refused at the horizon halts sequencing: nothing after it is stamped.
    seq.engine.set_horizon(Horizon { units: 24, reserve: 8 });
    let tick = seq.sequence(Command::Tick).unwrap().expect("admitted").to_vec();
    assert!(matches!(tick[..], [Event::TraceHorizonRefused { boundary: None, .. }]), "{tick:?}");
    let raised = drain(&mut alerts);
    assert!(raised.iter().any(|alert| named(alert, "trace_horizon_stalled", "ERROR")), "{raised:?}");
    assert!(seq.halted() && !seq.stopped(), "the stall halts stamps and leaves the log sealable");
    assert_eq!(seq.metrics.trace_horizon_stalled.get(), 1);
    assert!(seq.sequence(Command::Tick).unwrap().is_none(), "a halted sequencer stamps nothing");
    // The stall stamps nothing more, yet the log it wrote is still checkpointed, so a release can take it over.
    let stalled = seq.engine.last_seq();
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    let checkpointed = log_entries(&dir).iter().rev().find_map(|entry| match entry {
        LogEntry::Checkpoint(checkpoint) => Some(checkpoint.seq),
        _ => None,
    });
    assert_eq!(checkpointed, stalled);
}

/// The alerts raised so far.
fn drain(alerts: &mut mpsc::UnboundedReceiver<Alert>) -> Vec<Alert> {
    std::iter::from_fn(|| alerts.try_recv().ok()).collect()
}

/// Whether `alert` is `name` at `level`.
fn named(alert: &Alert, name: &str, level: &str) -> bool {
    alert.get("alert").map(String::as_str) == Some(name) && alert.get("level").map(String::as_str) == Some(level)
}

#[test]
fn two_commands_refused_at_the_horizon_page_apart() {
    let (_guard, mut router) = capture_until_dropped();
    let dir = scratch_dir("horizon-pages");
    let clock = Arc::new(TestClock::at(START));
    let cfg = SequencerConfig { clock: clock.clone(), ..sequencer_config(&dir, watch::channel(Manifest::default()).0) };
    let mut seq = Sequencer::recover(
        cfg,
        Arc::new(EnclaveKey::test_key()),
        broadcast::channel(16).0,
        mpsc::unbounded_channel().0,
    )
    .unwrap();
    seq.activate_protocol().unwrap();
    seq.genesis(&dev_config().genesis).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    let quotes = |mid: &str| {
        ["venue-a", "venue-b"]
            .map(|source| SourceQuote {
                source: source.into(),
                mid: mid.parse().unwrap(),
                ts: clock.now_ms(),
                contract: None,
            })
            .to_vec()
    };
    seq.sequence(Command::Prices { market: 1, quotes: quotes("100000") }).unwrap().expect("admitted");
    router.take();
    // A horizon whose guard every price passes, so the next two are refused.
    seq.engine.set_horizon(Horizon { units: 24, reserve: 8 });
    for mid in ["100010", "100020"] {
        let refused = seq.sequence(Command::Prices { market: 1, quotes: quotes(mid) }).unwrap().expect("admitted");
        assert!(matches!(refused[..], [Event::TraceHorizonRefused { boundary: None, .. }]), "{refused:?}");
    }
    let lines = router.take().into_iter().filter(|line| line.name == "trace_horizon_refused").collect();
    let pages = pages_for(lines);
    assert_eq!(pages.len(), 2, "{pages:?}");
    assert!(pages.iter().all(|(status, _)| *status == Status::Firing), "{pages:?}");
    assert_ne!(pages[0].1, pages[1].1, "each refused command is an episode of its own");
}

#[test]
fn a_refusal_at_the_horizon_is_an_admin_or_required_commands_refusal() {
    let refused = [Event::TraceHorizonRefused { horizon: 1 << 32, boundary: None }];
    assert_eq!(rejection(&refused), Some(HORIZON_REFUSAL));
    assert_eq!(refusal(&refused), Some(HORIZON_REFUSAL));
    assert_eq!(crate::sequencer::governance::admin_outcome(&refused), Some(&refused[0]));
}
