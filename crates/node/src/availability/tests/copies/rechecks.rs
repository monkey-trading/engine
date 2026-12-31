//! What a copy reads again before each call, and what its responder does while it holds no log.
//!
//! Before each call, a copy reads the challenge again and checks the feed. Each test below changes one thing while that
//! read waits on the chain, and no call goes out. A responder with no log still reads the challenges while one of its
//! alerts is open, so it resolves the alert once the challenge ends.

use std::collections::BTreeSet;

use super::*;

/// A change that a hook makes to the contract or the feed during a block read.
type Change = fn(&mut Contract, &Feed);

/// The time a challenge opened, as `Shared::open` sets it.
fn opened(shared: &Shared) -> u64 {
    let contract = shared.0.lock().unwrap();
    contract.challenges[0].dueAt - DEADLINE
}

/// A copy that answers from `own`'s copy through a feed, with its challenge open a third of the deadline. Returns the
/// contract, the copy and the feed.
fn copy_due(own: &OwnLog) -> (Shared, Responder<Shared, Publisher>, Feed) {
    let shared = Shared::default();
    shared.open(own.challenge(1));
    shared.0.lock().unwrap().time += DEADLINE / 3;
    let (feed, fed) = tokio::sync::watch::channel(Some(own.copy()));
    let sends = shared.publisher(COPY);
    let copy = Responder::following(shared.clone(), sends, (CONTRACT, COPY), fed, Duration::from_secs(1));
    (shared, copy.with_call_bytes(2_000), feed)
}

#[tokio::test]
async fn a_copy_sends_nothing_when_its_challenge_time_or_log_changes_while_it_reads_the_chain_again() {
    let own = OwnLog::write("availability-copy-rechecks");
    // A poll reads one block, and the copy's recheck before its first call reads the second.
    let cases: [(&str, Change); 3] = [
        ("another challenge at the id", |contract, _| contract.challenges[0].dueAt -= 1),
        ("the time back below a third of the deadline", |contract, _| contract.time -= 1),
        ("the copy's log taken back", |_, feed| drop(feed.send_replace(None))),
    ];
    for (change, apply) in cases {
        let (shared, mut copy, feed) = copy_due(&own);
        let hooked = feed.clone();
        shared.0.lock().unwrap().on_read = Some((2, Box::new(move |contract: &mut Contract| apply(contract, &hooked))));
        copy.step().await.unwrap();
        let contract = shared.0.lock().unwrap();
        assert_eq!(contract.reads, 2, "{change}: the recheck read the chain");
        assert_eq!(contract.number, 0, "{change}: no call sent");
    }
    // With nothing changed, the same copy bounds the range at its first call.
    let (shared, mut copy, _feed) = copy_due(&own);
    copy.step().await.unwrap();
    assert!(shared.0.lock().unwrap().challenges[0].bounded, "the copy bounds the range");
}

#[tokio::test]
async fn a_responder_with_no_log_resolves_its_open_alerts_once_their_challenges_end() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let own = OwnLog::write("availability-no-log-resolves");
    let (shared, mut copy, feed) = copy_due(&own);
    // Past half the deadline, with every publish call refused, so the challenge stays open and unanswered.
    let half = opened(&shared) + DEADLINE / 2;
    {
        let mut contract = shared.0.lock().unwrap();
        contract.time = half;
        contract.fail_after = Some((COPY, 0));
    }
    copy.step().await.unwrap();
    let raised: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    let names: BTreeSet<_> = raised.iter().map(|alert| alert["alert"].as_str()).collect();
    assert_eq!(
        names,
        BTreeSet::from(["availability_challenged", "availability_unanswered", "availability_published_from_copy"])
    );
    // The copy's writer goes, and the challenge is struck.
    feed.send_replace(None);
    let sent = shared.0.lock().unwrap().attempts.clone();
    shared.0.lock().unwrap().challenges[0].status = 3;
    copy.step().await.unwrap();
    let ended: Vec<_> = std::iter::from_fn(|| resolutions.try_recv().ok()).collect();
    for alert in &raised {
        let ends = |resolved: &&_| crate::alerts::resolution::ends_episode(alert, resolved);
        assert!(ended.iter().any(|resolved| ends(&resolved)), "{alert:?} ends in {ended:?}");
    }
    let reads = {
        let contract = shared.0.lock().unwrap();
        assert_eq!(contract.attempts, sent, "nothing sent with no log");
        contract.reads
    };
    // With no alert open, the next poll reads nothing.
    copy.step().await.unwrap();
    assert_eq!(shared.0.lock().unwrap().reads, reads, "nothing read with no log and no alert open");
    assert!(alerts.try_recv().is_err(), "nothing raised with no log");
}
