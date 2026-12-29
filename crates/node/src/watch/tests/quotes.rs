//! What the judge tells the quote check: each posting that matches the copy, at its root and in every field the store
//! keeps, in a block final or not, and each that does not, the last finding standing; and a posting the progress file
//! carried, which matches once and is read no more, so it holds back no other posting's read.

use std::collections::BTreeMap;

use alloy::primitives::{Address, B256};

use super::copy::{checkpoints, open, signer};
use super::poll::{FALSE_ROOT, Scripted, block, config, posted, ticks, watcher};
use crate::checkpoints::store::StoredCheckpoint;
use crate::custody::Observed;
use crate::test_support::scratch_dir;
use crate::watch::check::Held;
use crate::watch::quotes::Judgment;
use crate::watch::state::{State, StateFile};

#[tokio::test]
async fn the_judge_tells_the_quote_check_which_postings_match_the_copy_and_which_do_not() {
    let (operator, dir) = (scratch_dir("watch-judged-operator"), scratch_dir("watch-judged-data"));
    ticks(&operator, 12).await;
    let held = checkpoints(&operator);
    let ((earlier, earlier_root), (later, later_root)) = (held[0], held[1]);
    let tip = open(&operator).last_seq().unwrap();
    let false_seq = (0..tip).find(|seq| !held.iter().any(|(entry, _)| entry == seq)).expect("a seq with no entry");
    // The earlier checkpoint's block is final and the later one's is not, and a false root is posted between them.
    let observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: None,
        head: None,
        finalized: Some(block(10)),
    };
    let events =
        vec![posted(earlier, earlier_root, 5), posted(false_seq, FALSE_ROOT, 6), posted(later, later_root, 15)];
    let cfg = config(&dir);
    let mut watcher =
        watcher(&cfg, &operator, Scripted { observed, verdict: None, asked: Default::default(), events }, 0);
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    watcher.read_stored(&observed).await;
    watcher.judge(&observed).unwrap();
    let (agrees, differs) = (Judgment::Agrees, Judgment::Differs);
    let expected = BTreeMap::from([
        ((earlier, earlier_root), agrees),
        ((false_seq, FALSE_ROOT), differs),
        ((later, later_root), agrees),
    ]);
    assert_eq!(watcher.quotes.noted(), &expected);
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
    assert_eq!(watcher.quotes.noted()[&(later, later_root)], differs, "the last finding stands");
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
    let observed = Observed {
        at: block(30),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: None,
        head: None,
        finalized: Some(block(30)),
    };
    let chain = Scripted { observed, verdict: None, asked: Default::default(), events: Vec::new() };
    let mut watcher = watcher(&cfg, &operator, chain, 20);
    watcher.read_stored(&observed).await;
    watcher.judge(&observed).unwrap();
    assert_eq!(watcher.quotes.noted()[&posting], Judgment::Agrees);
    assert!(watcher.matched.contains(&posting), "its block was final when the progress file kept it");
    assert!(!watcher.open_postings.contains_key(&posting) && !watcher.stored.contains_key(&posting), "read no more");
}
