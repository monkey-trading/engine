use super::*;

use tokio::sync::mpsc;

use crate::test_support::capture_alerts_and_resolutions;

#[test]
fn a_hold_withholds_signing_at_once_and_alerts_once_it_has_lasted_its_bound() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let (sink, _queued) = mpsc::channel(1);
    let mut gate = Gate::new(sink, Default::default());
    let start = Instant::now();
    let why = || Some("the carried stakes are mirrored again".to_owned());

    assert!(gate.hold_for_inputs(7, why(), start));
    assert!(gate.withheld.contains(&Withheld::Inputs), "signing is withheld at once");
    assert!(gate.hold_for_inputs(8, why(), start + INPUT_HOLD_ALERT_AFTER - Duration::from_secs(1)));
    assert!(alerts.try_recv().is_err(), "no page within the bound");

    assert!(gate.hold_for_inputs(9, why(), start + INPUT_HOLD_ALERT_AFTER));
    let paged = alerts.try_recv().expect("a page once the hold lasts its bound");
    assert_eq!((paged["alert"].as_str(), paged["cause"].as_str()), ("checkpoint_withheld", "inputs"));
    assert!(gate.hold_for_inputs(10, why(), start + 2 * INPUT_HOLD_ALERT_AFTER));
    assert!(alerts.try_recv().is_err(), "one page an episode");

    assert!(!gate.hold_for_inputs(11, None, start + 2 * INPUT_HOLD_ALERT_AFTER));
    assert!(!gate.withheld.contains(&Withheld::Inputs));
    let ended = resolved.try_recv().expect("the episode ends");
    assert_eq!((ended["alert_resolved"].as_str(), ended["cause"].as_str()), ("checkpoint_withheld", "inputs"));
}

#[test]
fn a_hold_that_ends_within_its_bound_ends_no_episode() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let (sink, _queued) = mpsc::channel(1);
    let mut gate = Gate::new(sink, Default::default());
    let start = Instant::now();
    assert!(gate.hold_for_inputs(7, Some("no counters".into()), start));
    assert!(!gate.hold_for_inputs(8, None, start + Duration::from_secs(60)));
    assert!(alerts.try_recv().is_err());
    assert!(resolved.try_recv().is_err(), "nothing paged, so nothing resolves");
    assert!(!gate.hold_for_inputs(9, None, start + Duration::from_secs(61)), "no hold, nothing held");
}
