//! How the watcher takes the end of its own challenges: an answer while open across a restart, an answer once the copy
//! holds the range, an answer a reorganisation undid, and a checkpoint another dispute struck.

use super::challenges::{answered_at_1199, challenger_watch, challenges_sent, postings};
use super::*;

/// Whether the fake was sent a call `C`.
fn sent<C: SolCall>(fake: &Fake) -> bool {
    fake.sent.lock().unwrap().iter().any(|(_, input)| C::abi_decode(input).is_ok())
}

/// A restart that finds its uncertain challenge still open counts the copy again once it is answered, and challenges
/// the range before it, as it would have without the restart.
#[tokio::test]
async fn a_restart_with_its_uncertain_challenge_open_follows_the_answer_with_the_range_before_it() {
    let own = OwnLog::write("watch-answer-restart-open");
    let fake = Fake::holding(&own);
    let postings = postings(&fake, &[(1199, 1_000)]);
    let mut open = answered_at_1199(1);
    (open.status, open.bounded, open.firstSeq, open.endSeq, open.postedAt) = (OPEN, false, 0, 0, 1_000);
    fake.challenges.lock().unwrap().push(open);
    fake.calls.lock().unwrap().push(Vec::new());
    let mut watch = challenger_watch("watch-answer-restart-open");
    let lacking = copy(&own, Some(500));
    watch.step(&fake, (AT, 1_000), &postings, Some(&lacking)).await;
    assert_eq!(watch.own.as_ref().and_then(|own| own.id), Some(1), "its own again");
    {
        let mut challenges = fake.challenges.lock().unwrap();
        let answered = &mut challenges[0];
        (answered.status, answered.bounded, answered.firstSeq, answered.endSeq) = (PUBLISHED, true, 1000, 1199);
    }
    watch.step(&fake, (AT, 1_300), &postings, Some(&lacking)).await;
    assert_eq!(challenges_sent(&fake), [(1199, 0)], "the range before the answered one, which holds 501 on");
}

/// An answer that comes once the copy already holds the answered range stops nothing: a later posting the copy lacks
/// is challenged though the copy does not move again.
#[tokio::test]
async fn an_answer_once_the_copy_holds_the_range_stops_nothing() {
    let own = OwnLog::write("watch-answer-held");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-answer-held");
    let postings = postings(&fake, &[(1199, 1_000), (2499, 1_000)]);
    let lacking = copy(&own, Some(999));
    watch.step(&fake, (AT, 1_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_300), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_301), &postings, Some(&lacking)).await;
    assert_eq!(challenges_sent(&fake), [(1199, 1)]);
    {
        let mut challenges = fake.challenges.lock().unwrap();
        let answered = &mut challenges[0];
        (answered.status, answered.bounded, answered.firstSeq, answered.endSeq) = (PUBLISHED, true, 1000, 1199);
    }
    let holding = copy(&own, Some(1199));
    watch.step(&fake, (AT, 1_302), &postings, Some(&holding)).await;
    assert_eq!(watch.answered_at, None, "the copy holds the answered range");
    assert_eq!(challenges_sent(&fake), [(1199, 1), (2499, 0)], "the later posting is challenged at once");
}

/// A reorganisation that undoes the publication answering the watcher's challenge, leaving it open at the same id with
/// the count unchanged, is seen: the challenge is its own again, the undone answer stops nothing, and it is struck at
/// its deadline.
#[tokio::test]
async fn a_reorganisation_that_reopens_its_answered_challenge_makes_it_its_own_again() {
    let own = OwnLog::write("watch-answer-reopened");
    let fake = Fake::holding(&own);
    let postings = postings(&fake, &[(1199, 4_000), (2499, 4_000)]);
    let mut answered = answered_at_1199(1);
    answered.postedAt = 4_000;
    fake.challenges.lock().unwrap().push(answered);
    fake.calls.lock().unwrap().push(Vec::new());
    let mut watch = challenger_watch("watch-answer-reopened");
    let lacking = copy(&own, Some(1100));
    watch.step(&fake, (AT, 5_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 5_300), &postings, Some(&lacking)).await;
    assert_eq!(watch.answered_at, Some(Some(1100)), "stopped by the answer");
    fake.challenges.lock().unwrap()[0].status = OPEN;
    watch.step(&fake, (AT, 5_301), &postings, Some(&lacking)).await;
    assert_eq!(watch.own.as_ref().and_then(|own| own.id), Some(1), "its own again");
    assert_eq!(watch.answered_at, None, "the undone answer stops nothing");
    assert!(watch.unread.is_empty(), "nor is it read back");
    watch.step(&fake, (AT, 1_007_200), &postings, Some(&lacking)).await;
    assert!(sent::<strikeCall>(&fake), "struck at its deadline");
}

/// The watcher closes its own challenge as soon as another dispute has struck its checkpoint, which ends its hold and
/// returns its bond, so it can challenge again.
#[tokio::test]
async fn the_watcher_closes_its_own_challenge_once_another_dispute_struck_its_checkpoint() {
    let own = OwnLog::write("watch-answer-closed");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-answer-closed");
    let postings = postings(&fake, &[(2499, 1_000)]);
    let lacking = copy(&own, Some(2350));
    watch.step(&fake, (AT, 1_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_300), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_301), &postings, Some(&lacking)).await;
    assert!(!sent::<closeCall>(&fake), "not while the vault holds the checkpoint");
    fake.records.lock().unwrap().remove(&2499);
    watch.step(&fake, (AT, 1_302), &postings, Some(&lacking)).await;
    assert!(sent::<closeCall>(&fake) && !sent::<strikeCall>(&fake), "closed, long before its deadline");
    watch.step(&fake, (AT, 1_303), &postings, Some(&lacking)).await;
    assert!(watch.own.is_none(), "closed, the challenge is over");
}

/// An answer whose challenge a reorganisation removed stops nothing: a posting the copy lacks is challenged though the
/// copy has not moved.
#[tokio::test]
async fn an_answer_a_reorganisation_removed_stops_nothing() {
    let own = OwnLog::write("watch-answer-removed");
    let fake = Fake::holding(&own);
    let postings = postings(&fake, &[(1199, 4_000), (2499, 4_000)]);
    fake.challenges.lock().unwrap().push(answered_at_1199(1));
    fake.calls.lock().unwrap().push(Vec::new());
    let mut watch = challenger_watch("watch-answer-removed");
    let lacking = copy(&own, Some(1100));
    watch.step(&fake, (AT, 5_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 5_300), &postings, Some(&lacking)).await;
    assert_eq!(watch.answered_at, Some(Some(1100)), "stopped by the answer");
    fake.challenges.lock().unwrap().clear();
    fake.calls.lock().unwrap().clear();
    watch.step(&fake, (AT, 5_301), &postings, Some(&lacking)).await;
    let seqs: Vec<u64> = challenges_sent(&fake).iter().map(|(seq, _)| *seq).collect();
    assert_eq!(seqs, [1199], "challenged again, the answer gone");
}

/// A reorganisation that puts another account's challenge at the watcher's id, its own landing at a later one, is not
/// followed as its own: the watcher follows its own at the new id and strikes that one at its deadline.
#[tokio::test]
async fn a_challenge_another_put_at_its_id_is_not_followed_as_its_own() {
    let own = OwnLog::write("watch-answer-moved");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-answer-moved");
    let postings = postings(&fake, &[(2499, 1_000)]);
    let lacking = copy(&own, Some(2350));
    watch.step(&fake, (AT, 1_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_300), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_301), &postings, Some(&lacking)).await;
    assert_eq!(watch.own.as_ref().and_then(|own| own.id), Some(1));
    {
        let mut challenges = fake.challenges.lock().unwrap();
        let ours = challenges[0].clone();
        challenges[0] = Challenge { status: OPEN, ..challenge_of(77) };
        challenges.push(ours);
        fake.calls.lock().unwrap().push(Vec::new());
    }
    watch.step(&fake, (AT, 1_302), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_303), &postings, Some(&lacking)).await;
    assert_eq!(watch.own.as_ref().and_then(|own| own.id), Some(2), "its own, at the id it landed at");
    watch.step(&fake, (AT, 1_007_200), &postings, Some(&lacking)).await;
    let statuses: Vec<u8> = fake.challenges.lock().unwrap().iter().map(|c| c.status).collect();
    assert_eq!(statuses, [OPEN, 4], "the other's is left alone; its own is struck");
}

/// An answer the watcher took while its copy was not short is not taken again once the copy moves and falls short: the
/// stop it set lifts as the copy moves, as it would have without the start that rebuilt the challenge.
#[tokio::test]
async fn an_answer_taken_before_the_copy_fell_short_is_not_taken_again() {
    let own = OwnLog::write("watch-answer-once");
    let fake = Fake::holding(&own);
    let missing = postings(&fake, &[(1199, 1_000), (2499, 1_000)]);
    let quiet: Vec<Posting> = missing.iter().map(|posting| Posting { missing: false, ..*posting }).collect();
    let mut open = answered_at_1199(1);
    (open.status, open.bounded, open.firstSeq, open.endSeq, open.postedAt) = (OPEN, false, 0, 0, 1_000);
    fake.challenges.lock().unwrap().push(open);
    fake.calls.lock().unwrap().push(Vec::new());
    let mut watch = challenger_watch("watch-answer-once");
    watch.step(&fake, (AT, 1_000), &quiet, Some(&copy(&own, Some(1050)))).await;
    {
        let mut challenges = fake.challenges.lock().unwrap();
        let answered = &mut challenges[0];
        (answered.status, answered.bounded, answered.firstSeq, answered.endSeq) = (PUBLISHED, true, 1000, 1199);
    }
    watch.step(&fake, (AT, 1_001), &quiet, Some(&copy(&own, Some(1050)))).await;
    assert_eq!(watch.answered_at, Some(Some(1050)), "the answer stops new challenges");
    let moved = copy(&own, Some(1100));
    watch.step(&fake, (AT, 1_400), &missing, Some(&moved)).await;
    watch.step(&fake, (AT, 1_700), &missing, Some(&moved)).await;
    assert_eq!(challenges_sent(&fake), [(2499, 0)], "the copy moved, so the later posting is challenged");
}

/// A change to an older outcome of the watcher's own leaves the stop the latest one set as the copy's movement left it:
/// lifted, it is not set again.
#[tokio::test]
async fn a_change_to_an_older_outcome_sets_no_stop_again() {
    let own = OwnLog::write("watch-answer-older");
    let fake = Fake::holding(&own);
    let postings = postings(&fake, &[(1199, 4_000)]);
    let mut older = answered_at_1199(0);
    (older.firstSeq, older.endSeq) = (0, 999);
    fake.challenges.lock().unwrap().extend([older, answered_at_1199(1)]);
    fake.calls.lock().unwrap().extend([Vec::new(), Vec::new()]);
    let mut watch = challenger_watch("watch-answer-older");
    watch.step(&fake, (AT, 5_000), &postings, Some(&copy(&own, Some(1100)))).await;
    watch.step(&fake, (AT, 5_300), &postings, Some(&copy(&own, Some(1100)))).await;
    assert_eq!(watch.answered_at, Some(Some(1100)), "the latest answer stops new challenges");
    watch.step(&fake, (AT, 5_301), &postings, Some(&copy(&own, Some(1150)))).await;
    assert_eq!(watch.answered_at, None, "lifted as the copy moved");
    fake.challenges.lock().unwrap()[0] = Challenge { epoch: 0, bond: U256::ZERO, ..challenge_of(0) };
    watch.step(&fake, (AT, 5_302), &postings, Some(&copy(&own, Some(1150)))).await;
    assert_eq!(watch.answered_at, None, "the older outcome's change sets no stop");
}

/// A transaction a provider took uses its nonce even when it reverts, so the poll's next call signs at the nonce after
/// it, never at one already used.
#[tokio::test]
async fn a_reverted_call_counts_against_the_polls_nonce() {
    let fake = Fake::default();
    *fake.reverts.lock().unwrap() = true;
    let account = Account::from_key(k256::ecdsa::SigningKey::from_slice(&CHALLENGER_KEY).unwrap(), 31_337);
    let called =
        crate::watch::availability::call_counted(&account, &fake, (AT, 0), CONTRACT, vec![1].into(), Duration::ZERO);
    let Err(crate::watch::availability::Failed::Sent(e)) = called.await else { panic!("a revert after the send") };
    assert!(crate::dispute::chain::refused(&e), "the revert is a refusal, after the send that used its nonce");
}
