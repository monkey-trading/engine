//! A member's alert episodes while it follows: each pages once, and its resolution repeats the fields
//! it paged with, so the router ends the episode it opened.

use super::*;
use crate::test_support::{Alert, capture_alerts_and_resolutions};

/// The grace windows that hold `standby_follow_failed` and `release_superseded` back from a turn's
/// boundary end within half the turn, whatever its length: five and fifteen minutes with day-long
/// turns, and half of a short-turns build's five minutes, so its turns still page.
#[test]
fn the_handover_grace_windows_end_within_half_a_turn() {
    let half = engine_core::turns::TURN_MS / 2;
    assert_eq!(COMING_UP, half.min(5 * 60_000));
    assert_eq!(crate::node::keys::TURN_HANDOVER_GRACE_MS, half.min(15 * 60_000));
}

/// A failing stint pages `standby_follow_failed` once, naming the operator; once the member follows
/// another operator, the resolution names the one the page did.
#[tokio::test]
async fn a_follow_failure_pages_once_and_resolves_under_the_operator_it_named() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let fixture = Fixture::start("member-follow-resolves", true).await;
    let operator = fixture.operator(true).await;
    fixture.registry.name("127.0.0.1:9");
    fixture.time.set(SECOND + COMING_UP + 1);
    let mut member = fixture.member();
    let drive = async {
        let paged = next(&mut alerts, "standby_follow_failed").await;
        assert_eq!(paged["operator"], "https://127.0.0.1:9");
        fixture.registry.name(&operator.host);
        let ended = next(&mut resolved, "standby_follow_failed").await;
        assert_eq!(ended["operator"], paged["operator"], "the resolution names another episode");
        let pages = std::iter::from_fn(|| alerts.try_recv().ok());
        assert_eq!(pages.filter(|alert| alert["alert"] == "standby_follow_failed").count(), 0, "paged twice");
    };
    tokio::select! {
        _ = member.until_turn() => panic!("the member stopped following"),
        () = drive => {}
    }
}

/// A copy that does not open is retried each poll and pages `member_follow_blocked` once it has
/// failed `PERSISTS` polls in a row, once; the episode ends once the copy opens.
#[tokio::test]
async fn a_copy_that_does_not_open_pages_once_it_persists_and_resolves_once_it_opens() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let fixture = Fixture::start("member-open-blocked", true).await;
    let operator = fixture.operator(true).await;
    fixture.registry.name(&operator.host);
    fixture.time.set(FIRST + 1);
    let manifest = fixture.cfg.node.log_dir.join(MANIFEST);
    std::fs::write(&manifest, "not a manifest").unwrap();
    let mut member = fixture.member();
    let drive = async {
        let paged = next(&mut alerts, "member_follow_blocked").await;
        assert_eq!((paged["step"].as_str(), paged["level"].as_str()), ("open_copy", "ERROR"));
        std::fs::copy(fixture.log.join(MANIFEST), &manifest).unwrap();
        let ended = next(&mut resolved, "member_follow_blocked").await;
        assert_eq!(ended["step"], "open_copy");
        let pages = std::iter::from_fn(|| alerts.try_recv().ok());
        assert_eq!(pages.filter(|alert| alert["alert"] == "member_follow_blocked").count(), 0, "paged twice");
    };
    tokio::select! {
        _ = member.until_turn() => panic!("the member stopped following"),
        () = drive => {}
    }
}

/// A posted head the copy contradicts pages `operator_log_rollback` once however often it is read,
/// and a later posted head the copy holds ends the episode, naming the head it paged.
#[tokio::test]
async fn a_contradicting_posted_head_pages_once_and_resolves_on_a_held_one() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let fixture = Fixture::start("member-posted-resolves", true).await;
    let operator = fixture.operator(true).await;
    fixture.registry.name(&operator.host);
    fixture.time.set(FIRST + 1);
    let held = crate::sequencer::replay_path(&fixture.log).unwrap().prefix_ring;
    let (seq, later) = (3, 5);
    *fixture.heads.0.lock().unwrap() = Some(Head { seq, link: B256::repeat_byte(0x99) });
    let mut member = fixture.member();
    let drive = async {
        let paged = next(&mut alerts, "operator_log_rollback").await;
        assert_eq!(paged["seq"], seq.to_string());
        operator.wait_for_connections(operator.connections() + 2).await;
        *fixture.heads.0.lock().unwrap() = Some(Head { seq: later, link: held.prefix_at(later).unwrap() });
        let ended = next(&mut resolved, "operator_log_rollback").await;
        assert_eq!((&ended["seq"], &ended["posted_link"]), (&paged["seq"], &paged["posted_link"]));
        let pages = std::iter::from_fn(|| alerts.try_recv().ok());
        assert_eq!(pages.filter(|alert| alert["alert"] == "operator_log_rollback").count(), 0, "paged twice");
    };
    tokio::select! {
        _ = member.until_turn() => panic!("the member stopped following"),
        () = drive => {}
    }
}

/// A posted head the copy contradicts whose ML-DSA half fails pages `log_head_pq_invalid` once, and never
/// `operator_log_rollback`, and a later posted head the copy holds ends the episode.
#[tokio::test]
async fn a_forged_posted_head_pages_its_ml_dsa_half_once_and_no_rollback() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let fixture = Fixture::start("member-posted-forged", true).await;
    let operator = fixture.operator(true).await;
    fixture.registry.name(&operator.host);
    fixture.time.set(FIRST + 1);
    let held = crate::sequencer::replay_path(&fixture.log).unwrap().prefix_ring;
    let (seq, later) = (3, 5);
    let forged = Head { seq, link: B256::repeat_byte(0x99) };
    fixture.heads.1.lock().unwrap().push(forged);
    *fixture.heads.0.lock().unwrap() = Some(forged);
    let mut member = fixture.member();
    let drive = async {
        let paged = next(&mut alerts, "log_head_pq_invalid").await;
        assert!(paged["message"].contains(&format!("at seq {seq} ")), "{paged:?}");
        operator.wait_for_connections(operator.connections() + 2).await;
        *fixture.heads.0.lock().unwrap() = Some(Head { seq: later, link: held.prefix_at(later).unwrap() });
        let ended = next(&mut resolved, "log_head_pq_invalid").await;
        assert!(ended["message"].contains(&format!("at seq {seq} ")), "the forged head's episode ends: {ended:?}");
        let pages: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
        let named = |name: &str| pages.iter().filter(|alert| alert["alert"] == name).count();
        assert_eq!((named("log_head_pq_invalid"), named("operator_log_rollback")), (0, 0), "{pages:?}");
    };
    tokio::select! {
        _ = member.until_turn() => panic!("the member stopped following"),
        () = drive => {}
    }
}

/// The next line on `lines` naming `alert`, as a page's `alert` or a resolution's `alert_resolved`.
pub(super) async fn next(lines: &mut tokio::sync::mpsc::UnboundedReceiver<Alert>, alert: &str) -> Alert {
    crate::test_support::wait_for(alert, async {
        loop {
            match lines.recv().await {
                Some(line) if line.get("alert").or(line.get("alert_resolved")).is_some_and(|name| name == alert) => {
                    break line;
                }
                Some(_) => {}
                None => panic!("the alert channel closed"),
            }
        }
    })
    .await
}

/// A started member does not know whether an earlier process left a `log_head_pq_invalid` episode open: the first
/// posted head it stands on ends the epoch's, once, and a forged head still posted ends nothing.
#[test]
fn a_started_member_ends_an_earlier_invalid_head_episode_once() {
    let (_guard, mut router) = crate::alerts::capture_until_dropped();
    let resolved = |lines: &[crate::alerts::AlertLine]| {
        lines.iter().filter(|line| line.name == "log_head_pq_invalid" && line.severity.is_none()).count()
    };
    let mut episodes = Episodes::default();
    episodes.stands(1);
    episodes.stands(1);
    assert_eq!(resolved(&router.take()), 1);
    let mut episodes = Episodes::default();
    episodes.head_checked((1, Head { seq: 3, link: B256::repeat_byte(0x99) }), Some("a junk half"));
    episodes.stands(1);
    assert_eq!(resolved(&router.take()), 0, "the forged head is still the posted one");
}
