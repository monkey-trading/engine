//! The checkpoints a suspect is covered and challenged in: only those the judge agreed at the root and prefix the store
//! keeps, kept across a restart from the poll the judge agrees them until the store shows them past their window or a
//! day has passed, and let go once the judge finds them to differ; and any the store holds over a suspect, agreed or
//! not, letting it go once past its window.

use super::*;
use crate::test_support::capture_alerts_and_resolutions;

/// The covering checkpoint each suspect of `checker` holds, by seq.
fn covered(checker: &Checker) -> Vec<Option<u64>> {
    checker.suspects.iter().map(|suspect| suspect.progress.covered.map(|id| id.seq)).collect()
}

#[tokio::test]
async fn a_checkpoint_the_judge_agreed_before_its_suspect_was_found_covers_it_after_a_restart() {
    let dir = data_dir("watch-quotes-agreed-early");
    let fake = Fake::holding(&[5]);
    let mut first = checker(&dir, false);
    poll(&mut first, &fake, &[5]).await;
    drop(first);
    // The posting settled in the judge's walk before the record found the quote at 3 outside, after a restart.
    let mut again = checker(&dir, true);
    again.suspects.push(judged(3, true));
    poll(&mut again, &fake, &[]).await;
    assert_eq!(covered(&again), [Some(5)]);
    let call = challengeCall::abi_decode(&fake.sent.lock().unwrap().last().expect("a challenge").2).unwrap();
    assert_eq!((call.checkpointSeq, call.quote.seq), (5, 3), "challenged in the checkpoint the judge agreed");
}

#[tokio::test]
async fn a_checkpoint_the_judge_found_to_differ_never_covers_a_suspect() {
    let dir = data_dir("watch-quotes-agreed-differs");
    let fake = Fake::holding(&[5]);
    let differs = [((5, root(5)), Judgment::Differs)];
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll_judged(&mut checker, &fake, NOW, &differs).await;
    assert_eq!(covered(&checker), [None], "the store holds it, but its root or fields differ from the copy's");
    assert!(fake.sent.lock().unwrap().is_empty(), "nothing challenged");
    // One the judge agreed and then, its posting replaced at the same seq and root, found to differ is let go.
    let dir = data_dir("watch-quotes-agreed-then-differs");
    let mut checker = super::checker(&dir, false);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(covered(&checker), [Some(5)]);
    poll_judged(&mut checker, &fake, NOW, &differs).await;
    assert_eq!(covered(&checker), [None]);
    let kept = found(&dir);
    assert!(kept.agreed.is_empty() && kept.differing.len() == 1, "kept as differing: {kept:?}");
}

#[tokio::test]
async fn a_root_or_prefix_the_store_keeps_other_than_the_agreed_one_does_not_cover() {
    for (name, other) in [("root", true), ("prefix", false)] {
        let dir = data_dir(&format!("watch-quotes-agreed-{name}"));
        let fake = Fake::holding(&[5]);
        let replaced = if other { &fake.roots } else { &fake.prefixes };
        replaced.lock().unwrap().insert(5, B256::repeat_byte(0x66));
        let mut checker = checker(&dir, true);
        checker.suspects.push(judged(3, true));
        poll(&mut checker, &fake, &[5]).await;
        assert_eq!(covered(&checker), [None], "the store's checkpoint at 5 has another {name} than the judge agreed");
        assert!(fake.sent.lock().unwrap().is_empty(), "{name}: nothing challenged");
    }
}

#[tokio::test]
async fn a_checkpoint_the_judge_found_is_kept_until_the_store_shows_it_past_its_window_or_a_day_has_passed() {
    let dir = data_dir("watch-quotes-agreed-pruned");
    let fake = Fake::holding(&[5, 9, 13]);
    fake.checkpoints.lock().unwrap().insert(5, (1, NOW - 1));
    let mut checker = checker(&dir, false);
    checker.suspects.push(judged(3, true));
    let agrees = |seq: u64| ((seq, root(seq)), Judgment::Agrees { prefix: prefix(seq) });
    poll_judged(&mut checker, &fake, NOW, &[agrees(5), agrees(9), ((13, root(13)), Judgment::Differs)]).await;
    assert!(checker.suspects.is_empty(), "its checkpoint is past its window");
    let kept = found(&dir);
    let agreed: Vec<CheckpointId> = kept.agreed.iter().map(|agreed| agreed.id).collect();
    assert_eq!(agreed, [id(9)], "the store showed 5 past its window");
    assert_eq!(kept.differing.iter().map(|differing| differing.seq).collect::<Vec<_>>(), [13]);
    poll_at(&mut checker, &fake, NOW + 86_399, &[]).await;
    assert_eq!((found(&dir).agreed.len(), found(&dir).differing.len()), (1, 1), "kept for a day");
    poll_at(&mut checker, &fake, NOW + 86_400, &[]).await;
    assert_eq!(found(&dir), crate::watch::quotes::judged::Kept::default(), "and no longer");
}

#[tokio::test]
async fn a_suspect_only_a_differing_checkpoint_holds_is_let_go_once_that_one_is_past_its_window() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-differing-settles");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, false));
    poll_judged(&mut checker, &fake, NOW, &[((5, root(5)), Judgment::Differs)]).await;
    assert_eq!((covered(&checker), raised(&mut alerts, "alert")), (vec![None], vec!["watch_quote_false".to_owned()]));
    // The differing checkpoint passes its window: no checkpoint can take the quote's challenge now.
    fake.checkpoints.lock().unwrap().insert(5, (1, NOW - 1));
    poll(&mut checker, &fake, &[]).await;
    assert!(checker.suspects.is_empty() && fake.sent.lock().unwrap().is_empty(), "let go unchallenged");
    assert_eq!(resolved(&mut resolutions, "watch_quote_false").len(), 1, "its page ends");
}
