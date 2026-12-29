//! The checkpoints a suspect is covered and challenged in: only those the judge agreed at the root the store keeps,
//! kept across a restart from the poll the judge agrees them until the store shows them past their window or a day has
//! passed, and let go once the judge finds them to differ.

use super::*;

/// The covering checkpoint each suspect of `checker` holds, by seq.
fn covered(checker: &Checker) -> Vec<Option<u64>> {
    checker.suspects.iter().map(|suspect| suspect.progress.covered.map(|(seq, _)| seq)).collect()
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
    let differs = BTreeMap::from([((5, root(5)), Judgment::Differs)]);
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
    assert!(KeptFile::in_dir(&dir).load().unwrap().agreed.is_empty(), "nor kept");
}

#[tokio::test]
async fn a_root_the_store_keeps_other_than_the_agreed_one_does_not_cover() {
    let dir = data_dir("watch-quotes-agreed-root");
    let fake = Fake::holding(&[5]);
    fake.roots.lock().unwrap().insert(5, B256::repeat_byte(0x66));
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(covered(&checker), [None], "the store's checkpoint at 5 is not the one the judge agreed");
    assert!(fake.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_agreed_checkpoint_is_kept_until_the_store_shows_it_past_its_window_or_a_day_has_passed() {
    let dir = data_dir("watch-quotes-agreed-pruned");
    let fake = Fake::holding(&[5, 9]);
    fake.checkpoints.lock().unwrap().insert(5, (1, NOW - 1));
    let mut checker = checker(&dir, false);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5, 9]).await;
    assert!(checker.suspects.is_empty(), "its checkpoint is past its window");
    let kept = |dir: &Path| KeptFile::in_dir(dir).load().unwrap().agreed;
    assert_eq!(kept(&dir), [Agreed { seq: 9, root: root(9), agreed_at: NOW }], "the store showed 5 past its window");
    poll_at(&mut checker, &fake, NOW + 86_399, &[]).await;
    assert_eq!(kept(&dir).len(), 1, "kept for a day");
    poll_at(&mut checker, &fake, NOW + 86_400, &[]).await;
    assert!(kept(&dir).is_empty(), "and no longer");
}
