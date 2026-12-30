//! What the judge tells the quote check: each posting that matches the copy, at the prefix the store keeps for it, in a
//! block final or not, each that does not, and each it cannot judge yet, the last finding standing; a posting the
//! progress file carried, which matches once and is read no more, so it holds back no other posting's read; and what it
//! told kept before its own progress.

use alloy::primitives::{Address, B256};

use super::copy::{checkpoints, open, signer};
use super::poll::{FALSE_ROOT, Scripted, block, config, posted, ticks, watcher};
use crate::checkpoints::store::StoredCheckpoint;
use crate::custody::Observed;
use crate::test_support::scratch_dir;
use crate::watch::check::Held;
use crate::watch::quotes::Part;
use crate::watch::state::{State, StateFile};

/// What `part` holds the judge found: the seqs agreed, each with its prefix, and those that differ.
fn found(part: &Part) -> (Vec<(u64, B256)>, Vec<u64>) {
    let kept = part.found();
    let agreed = kept.agreed.iter().map(|agreed| (agreed.id.seq, agreed.id.prefix)).collect();
    (agreed, kept.unagreed.iter().map(|unagreed| unagreed.seq).collect())
}

/// An agreed block over blocks final through `finalized`.
fn observed(finalized: u64) -> Observed {
    Observed {
        at: block(30),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: None,
        head: None,
        finalized: Some(block(finalized)),
    }
}

#[tokio::test]
async fn the_judge_tells_the_quote_check_which_postings_match_the_copy_and_which_do_not() {
    let (operator, dir) = (scratch_dir("watch-judged-operator"), scratch_dir("watch-judged-data"));
    ticks(&operator, 12).await;
    let held = checkpoints(&operator);
    let ((earlier, earlier_root), (later, later_root)) = (held[0], held[1]);
    let tip = open(&operator).last_seq().unwrap();
    let false_seq = (0..tip).find(|seq| !held.iter().any(|(entry, _)| entry == seq)).expect("a seq with no entry");
    // The earlier checkpoint's block is final and the later one's is not, a false root is posted between them, and one
    // past the copy's tip, which it cannot judge yet.
    let observed = observed(10);
    let ahead = tip + 10;
    let events = vec![
        posted(earlier, earlier_root, 5),
        posted(false_seq, FALSE_ROOT, 6),
        posted(ahead, B256::repeat_byte(0x44), 7),
        posted(later, later_root, 15),
    ];
    let cfg = config(&dir);
    let mut watcher =
        watcher(&cfg, &operator, Scripted { observed, verdict: None, asked: Default::default(), events }, 0);
    watcher.quotes = Part::keeping(&dir);
    watcher.scan.read(&watcher.chain, block(30), 1_000).await.unwrap();
    watcher.read_stored(&observed).await;
    watcher.judge(&observed).unwrap();
    // The scripted store keeps no record, so no command prefix: an agreement names the store's, as it reads.
    let agreed = vec![(earlier, B256::ZERO), (later, B256::ZERO)];
    assert_eq!(found(&watcher.quotes), (agreed, vec![false_seq, ahead]));
    assert_eq!(found(&Part::keeping(&dir)), found(&watcher.quotes), "kept as the judge's poll ends");
    // The later posting, its block not yet final, is replaced by one at its seq and root whose prefix the copy does not
    // hold.
    let replaced = StoredCheckpoint {
        root: later_root,
        prefix: B256::repeat_byte(0x77),
        signer: Address::from(signer().0),
        epoch: observed.epoch,
        ..StoredCheckpoint::absent()
    };
    watcher.stored.insert((later, later_root), replaced);
    watcher.judge(&observed).unwrap();
    assert_eq!(
        found(&watcher.quotes),
        (vec![(earlier, B256::ZERO)], vec![false_seq, later, ahead]),
        "the last finding stands"
    );
}

#[tokio::test]
async fn a_carried_posting_that_matches_the_copy_is_matched_for_good_and_read_no_more() {
    let (operator, dir) = (scratch_dir("watch-judged-carried-operator"), scratch_dir("watch-judged-carried-data"));
    ticks(&operator, 12).await;
    let posting = checkpoints(&operator)[0];
    let cfg = config(&dir);
    // An earlier run kept the posting open, its copy then short of its commands, from a block the walk has passed.
    let state = State {
        chain_id: cfg.custody.chain_id,
        vault: cfg.custody.vault.clone(),
        settled_through: 20,
        open: vec![posting],
    };
    StateFile::in_dir(&dir).save(&state).unwrap();
    let observed = observed(30);
    let chain = Scripted { observed, verdict: None, asked: Default::default(), events: Vec::new() };
    let mut watcher = watcher(&cfg, &operator, chain, 20);
    watcher.quotes = Part::keeping(&dir);
    watcher.read_stored(&observed).await;
    watcher.judge(&observed).unwrap();
    assert_eq!(found(&watcher.quotes), (vec![(posting.0, B256::ZERO)], Vec::new()));
    assert!(watcher.matched.contains(&posting), "its block was final when the progress file kept it");
    assert!(!watcher.open_postings.contains_key(&posting) && !watcher.stored.contains_key(&posting), "read no more");
}

#[tokio::test]
async fn what_the_judge_told_the_quote_check_is_kept_before_its_progress_passes_the_posting() {
    let (operator, dir) = (scratch_dir("watch-judged-first-operator"), scratch_dir("watch-judged-first-data"));
    ticks(&operator, 12).await;
    let (seq, root) = checkpoints(&operator)[0];
    let observed = observed(30);
    let cfg = config(&dir);
    let chain = Scripted { observed, verdict: None, asked: Default::default(), events: vec![posted(seq, root, 5)] };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    watcher.quotes = Part::keeping(&dir);
    watcher.scan.read(&watcher.chain, block(30), 1_000).await.unwrap();
    watcher.read_stored(&observed).await;
    // The process stops between the two writes: here the progress, which would pass the posting's final block, cannot
    // be written at all.
    std::fs::create_dir(dir.join("state.json")).unwrap();
    assert!(watcher.judge(&observed).is_err(), "the progress is not written");
    assert_eq!(found(&Part::keeping(&dir)), (vec![(seq, B256::ZERO)], Vec::new()), "the agreement is kept already");
}
