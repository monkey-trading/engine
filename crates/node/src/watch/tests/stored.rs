//! What the vault's checkpoint store keeps of a posted checkpoint, judged against the copy: a record that differs from
//! the copy, or that no checkpoint of the log stands for, pages Critical `watch_checkpoint_mismatch` naming the seq and
//! the field, every poll it stays, and resolves once it no longer shows.
//!
//! The tests also check the order in which polls read the store's records. Each posting is read within a bounded number
//! of polls, however many other postings wait to be read again.

use std::collections::BTreeSet;
use std::sync::Mutex;

use alloy::primitives::{Address, B256};
use engine_core::types::AccountId;

use super::copy::{checkpoints, open, signer};
use super::poll::{Scripted, block, config, posted, ticks, watcher};
use crate::checkpoints::store::StoredCheckpoint;
use crate::custody::{BlockRef, Observed, PostedCheckpoint};
use crate::test_support::{capture_alerts_and_resolutions, scratch_dir};
use crate::watch::chain::{HeadVerdict, MAX_WINDOWS_PER_POLL, WatchChain};

/// A record whose prefix the copy does not hold pages, naming the field; one in the vault's current epoch that holds
/// the copy's prefix, stamp and a zero inputs digest pages too, as the log the copy has read past holds no v3
/// checkpoint at the seq to stand for its other fields; and one an ended epoch's key posted matches, as a promotion
/// leaves the outgoing key's last checkpoint with no entry, which resolves the episode.
#[tokio::test]
async fn a_stored_record_the_copy_does_not_hold_pages_unless_an_ended_epoch_posted_it() {
    let (operator, dir) = (scratch_dir("watch-stored-operator"), scratch_dir("watch-stored-data"));
    ticks(&operator, 12).await;
    let (seq, root) = checkpoints(&operator)[0];
    let held = open(&operator).replica().link_at(seq).expect("the link at the checkpoint's seq");
    let observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((seq, root)),
        head: None,
        finalized: Some(block(20)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let chain = Scripted { observed, verdict: None, asked: Default::default(), events: vec![posted(seq, root, 5)] };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    // The copy holds no v3 entry at the seq, so the store's record is held to the command the replica holds there.
    let record = |prefix: B256| StoredCheckpoint {
        root: alloy::primitives::B256::from(root.0),
        prefix,
        stamp: u64::try_from(held.ts).unwrap(),
        signer: Address::from(signer().0),
        epoch: observed.epoch,
        ..StoredCheckpoint::absent()
    };
    for (prefix, field) in
        [(B256::repeat_byte(0x77), "prefix"), (B256::repeat_byte(0x77), "prefix"), (held.link.0.into(), "entry")]
    {
        watcher.stored.insert((seq, root), record(prefix));
        watcher.judge(&observed).unwrap();
        let paged = alerts.try_recv().expect("a page for the stored record");
        assert_eq!(paged["alert"], "watch_checkpoint_mismatch");
        assert_eq!((paged["seq"].as_str(), paged["field"].as_str()), (seq.to_string().as_str(), field));
    }
    // Each field is an episode of its own: the prefix's ends as the entry's opens.
    let ended = resolved.try_recv().expect("the prefix's episode resolves");
    assert_eq!((ended["alert_resolved"].as_str(), ended["field"].as_str()), ("watch_checkpoint_mismatch", "prefix"));
    assert!(resolved.try_recv().is_err(), "nothing else resolves while the record differs");

    watcher.stored.insert((seq, root), StoredCheckpoint { epoch: observed.epoch - 1, ..record(held.link.0.into()) });
    watcher.judge(&observed).unwrap();
    assert!(alerts.try_recv().is_err(), "an ended epoch's unlogged checkpoint pages nothing");
    let ended = resolved.try_recv().expect("the entry's episode resolves");
    assert_eq!((ended["alert_resolved"].as_str(), ended["field"].as_str()), ("watch_checkpoint_mismatch", "entry"));
    assert!(watcher.matched.contains(&(seq, root)));
}

/// A posting paged for a record that differs has its record read again at the next poll. A store that then keeps
/// nothing there, as after a strike, leaves nothing to differ, so the page resolves. A record read once would keep the
/// page up for good.
#[tokio::test]
async fn a_page_for_a_differing_record_resolves_once_a_read_shows_the_record_gone() {
    let (operator, dir) = (scratch_dir("watch-stored-struck-operator"), scratch_dir("watch-stored-struck-data"));
    ticks(&operator, 12).await;
    let (seq, root) = checkpoints(&operator)[0];
    let observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((seq, root)),
        head: None,
        finalized: Some(block(20)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let chain = Scripted { observed, verdict: None, asked: Default::default(), events: vec![posted(seq, root, 5)] };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    let record = StoredCheckpoint {
        root: alloy::primitives::B256::from(root.0),
        prefix: B256::repeat_byte(0x77),
        signer: Address::from(signer().0),
        epoch: observed.epoch,
        ..StoredCheckpoint::absent()
    };
    watcher.stored.insert((seq, root), record);
    watcher.judge(&observed).unwrap();
    assert_eq!(alerts.try_recv().expect("a page for the record")["field"].as_str(), "prefix");
    // The chain now keeps nothing at the seq, and the next poll reads it.
    watcher.read_stored(&observed).await;
    watcher.judge(&observed).unwrap();
    assert!(alerts.try_recv().is_err(), "no page once the record is gone");
    let ended = resolved.try_recv().expect("the episode resolves");
    assert_eq!(ended["alert_resolved"].as_str(), "watch_checkpoint_mismatch");
}

/// A mismatch found on the copy's link stays the same field while its episode is open, however far the replica goes
/// past the link's window: the link is kept, so the episode neither resolves as a match nor opens as another field.
#[tokio::test]
async fn a_link_path_mismatch_stays_open_as_the_replica_passes_the_links_window() {
    let (operator, dir) = (scratch_dir("watch-link-operator"), scratch_dir("watch-link-data"));
    ticks(&operator, 12).await;
    let (seq, root) = checkpoints(&operator)[0];
    let held = open(&operator).replica().link_at(seq).expect("the link at the checkpoint's seq");
    // The vault's signer epoch has moved past the record's, which would read as an ended epoch's checkpoint.
    let observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 2,
        latest: Some((seq, root)),
        head: None,
        finalized: Some(block(20)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let chain = Scripted { observed, verdict: None, asked: Default::default(), events: vec![posted(seq, root, 5)] };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    let record = StoredCheckpoint {
        root: alloy::primitives::B256::from(root.0),
        prefix: B256::repeat_byte(0x77),
        stamp: u64::try_from(held.ts).unwrap(),
        signer: Address::from(signer().0),
        epoch: 1,
        ..StoredCheckpoint::absent()
    };
    // The stamp and the inputs digest differ too: the store's order names the inputs first, after the prefix.
    let record = StoredCheckpoint { inputs: B256::repeat_byte(0x55), stamp: record.stamp + 1, ..record };
    watcher.stored.insert((seq, root), record.clone());
    watcher.judge(&observed).unwrap();
    let paged = alerts.try_recv().expect("a page for the prefix");
    assert_eq!(paged["field"].as_str(), "prefix");
    // The replica goes on past the link window, as 65,536 more commands would take it.
    watcher.following.follower().expect("following").replica_mut().forget_retained();
    watcher.judge(&observed).unwrap();
    let paged = alerts.try_recv().expect("the page repeats");
    assert_eq!(paged["field"].as_str(), "prefix");
    assert!(resolved.try_recv().is_err(), "the episode does not resolve while the record differs");
    assert!(!watcher.matched.contains(&(seq, root)));
    // With the prefix right, the first field of the store's order that differs is the inputs digest, not the stamp.
    watcher.stored.insert((seq, root), StoredCheckpoint { prefix: held.link.0.into(), ..record });
    watcher.judge(&observed).unwrap();
    assert_eq!(alerts.try_recv().expect("a page for the inputs")["field"].as_str(), "inputs");
}

/// A stored record that matches the copy is a provisional match while its posting's block is not final: a replacement
/// posting with the same seq and root and another field, in the block that takes its place, is read and paged, and the
/// match is kept only once the block is final.
#[tokio::test]
async fn a_match_stays_provisional_until_its_postings_block_is_final() {
    let (operator, dir) = (scratch_dir("watch-provisional-operator"), scratch_dir("watch-provisional-data"));
    ticks(&operator, 12).await;
    let (seq, root) = checkpoints(&operator)[0];
    let held = open(&operator).replica().link_at(seq).expect("the link at the checkpoint's seq");
    let observed = |finalized: u64| Observed {
        at: block(30),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((seq, root)),
        head: None,
        finalized: Some(block(finalized)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let chain = Scripted {
        observed: observed(20),
        verdict: None,
        asked: Default::default(),
        events: vec![posted(seq, root, 25)],
    };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    watcher.scan.read(&watcher.chain, block(30), 1_000).await.unwrap();
    // An ended epoch's key posted it, so the copy's link stands for it.
    let record = |prefix: B256| StoredCheckpoint {
        root: alloy::primitives::B256::from(root.0),
        prefix,
        stamp: u64::try_from(held.ts).unwrap(),
        signer: Address::from(signer().0),
        epoch: 0,
        ..StoredCheckpoint::absent()
    };
    watcher.stored.insert((seq, root), record(held.link.0.into()));
    watcher.judge(&observed(20)).unwrap();
    assert!(alerts.try_recv().is_err());
    assert!(!watcher.matched.contains(&(seq, root)), "block 25 is not final at 20");
    assert!(!watcher.stored.contains_key(&(seq, root)), "so the record is read again");
    // The block is replaced by one whose posting has another prefix.
    watcher.stored.insert((seq, root), record(B256::repeat_byte(0x77)));
    watcher.judge(&observed(20)).unwrap();
    let paged = alerts.try_recv().expect("a page for the replacement");
    assert_eq!((paged["alert"].as_str(), paged["field"].as_str()), ("watch_checkpoint_mismatch", "prefix"));
    // Once the block is final, a record that matches is kept.
    watcher.stored.insert((seq, root), record(held.link.0.into()));
    watcher.judge(&observed(30)).unwrap();
    assert!(watcher.matched.contains(&(seq, root)));
}

/// The postings whose records a poll reads again take turns: a poll reads the queue's front up to its budget, and the
/// judge puts each it asks for again at the back, so a posting past one poll's budget is read at the next, and one no
/// longer judged leaves the queue.
#[test]
fn every_posting_read_again_gets_its_turn() {
    use std::collections::{BTreeSet, VecDeque};

    use crate::watch::reads::rereads;
    let postings: BTreeSet<(u64, engine_core::eip712::B256)> =
        (0..20).map(|seq| (seq, engine_core::eip712::B256::ZERO)).collect();
    let seqs = |read: &[(u64, engine_core::eip712::B256)]| read.iter().map(|posting| posting.0).collect::<Vec<_>>();
    let mut queue: VecDeque<_> = postings.iter().copied().collect();
    let first = rereads(&mut queue, &postings, 16);
    assert_eq!(seqs(&first), (0..16).collect::<Vec<_>>());
    queue.extend(first);
    let second = rereads(&mut queue, &postings, 16);
    assert_eq!(seqs(&second[..4]), [16, 17, 18, 19], "those past the first poll's budget come first");
    queue.extend(second);
    let judged: BTreeSet<_> = postings.iter().copied().filter(|posting| posting.0 != 5).collect();
    assert!(!seqs(&rereads(&mut queue, &judged, 20)).contains(&5), "a posting no longer judged leaves the queue");
}

/// First reads leave the postings read again up to half of a poll's reads: with more postings unread than one poll
/// reads, the record of a posting the Warning asked for again is still read.
#[tokio::test]
async fn first_reads_leave_the_postings_read_again_their_share() {
    let (operator, dir) = (scratch_dir("watch-stored-share-operator"), scratch_dir("watch-stored-share-data"));
    ticks(&operator, 3).await;
    let root = |seq: u64| engine_core::eip712::B256::from([seq as u8 + 1; 32]);
    let events = (1..=crate::watch::chain::MAX_WINDOWS_PER_POLL as u64 + 4).map(|seq| posted(seq, root(seq), 5));
    let observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: None,
        head: None,
        finalized: Some(block(20)),
    };
    let cfg = config(&dir);
    let chain = Scripted { observed, verdict: None, asked: Default::default(), events: events.collect() };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    let warned = (1, root(1));
    let held = StoredCheckpoint { signer: Address::repeat_byte(9), ..StoredCheckpoint::absent() };
    watcher.stored.insert(warned, held);
    watcher.reread.push_back(warned);
    watcher.read_stored(&observed).await;
    assert!(watcher.stored[&warned].signer.is_zero(), "the warned posting's record is read again");
}

/// Seventeen matches that stay provisional, one more than a poll reads, do not hold back the first read of a newer
/// posting. The first poll reads the sixteen lowest. The second poll reads the seventeenth and the newer posting beside
/// the provisional postings' turns, and pages the newer posting's record. Each provisional posting is read again in
/// turn.
#[tokio::test]
async fn provisional_matches_do_not_hold_back_the_first_read_of_a_newer_posting() {
    let turns = turns("provisional", false).await;
    turns.assert_newer_judged_at_the_second_poll();
    turns.assert_each_older_read_again();
    assert!(turns.older_matched.is_empty(), "no block is final, so no match is kept: {:?}", turns.older_matched);
}

/// Seventeen postings whose reads keep failing, one more than a poll reads, do not hold back the first read of a newer
/// posting. Each failed posting waits its turn to be read again, and the newer posting is read and paged at the second
/// poll.
#[tokio::test]
async fn failing_reads_do_not_hold_back_the_first_read_of_a_newer_posting() {
    let turns = turns("failing", true).await;
    turns.assert_newer_judged_at_the_second_poll();
    turns.assert_each_older_read_again();
}

// ── Helpers ──

/// A chain whose store answers as a test sets, noting each seq that it reads. A read at a seq in `failing` fails. A
/// read at `differs` gives a record whose prefix the copy does not hold. A read at any other seq gives the empty
/// record, which matches the copy.
struct Answering {
    inner: Scripted,
    differs: u64,
    failing: BTreeSet<u64>,
    read: Mutex<Vec<u64>>,
}

impl WatchChain for Answering {
    async fn observe(&self) -> anyhow::Result<Observed> {
        self.inner.observe().await
    }

    async fn checkpoints(&self, from: u64, to: u64, at: BlockRef) -> anyhow::Result<(Vec<PostedCheckpoint>, BlockRef)> {
        self.inner.checkpoints(from, to, at).await
    }

    async fn header(&self, number: u64) -> anyhow::Result<BlockRef> {
        self.inner.header(number).await
    }

    async fn signers(&self, at: BlockRef, epoch: u64) -> anyhow::Result<BTreeSet<AccountId>> {
        self.inner.signers(at, epoch).await
    }

    async fn stored(&self, _: BlockRef, seq: u64) -> anyhow::Result<StoredCheckpoint> {
        self.read.lock().unwrap().push(seq);
        anyhow::ensure!(!self.failing.contains(&seq), "the read at seq {seq} fails");
        if seq == self.differs {
            return Ok(StoredCheckpoint { signer: Address::from(signer().0), epoch: 1, ..StoredCheckpoint::absent() });
        }
        Ok(StoredCheckpoint::absent())
    }

    async fn head_verdict(
        &self,
        at: BlockRef,
        head: (u64, (u64, B256)),
        key: Option<&engine_wire::PqPublicKey>,
    ) -> anyhow::Result<HeadVerdict> {
        self.inner.head_verdict(at, head, key).await
    }
}

/// What four polls did with seventeen older postings and a newer one.
struct Turns {
    /// The seqs of the older postings.
    older: Vec<u64>,
    /// The seq of the newer posting.
    newer: u64,
    /// For each poll, the seqs it read, in order, and whether it paged the newer posting's record.
    polls: Vec<(Vec<u64>, bool)>,
    /// The older postings that the watcher holds as matched after the last poll.
    older_matched: Vec<u64>,
}

impl Turns {
    /// Asserts that the first poll reads the sixteen lowest older postings, and that the second poll reads the newer
    /// posting and pages its record.
    fn assert_newer_judged_at_the_second_poll(&self) {
        assert_eq!(self.polls[0].0, self.older[..MAX_WINDOWS_PER_POLL], "the first poll reads the lowest seqs");
        assert!(!self.polls[0].1, "the first poll does not read the newer posting");
        assert!(
            self.polls[1].0.contains(&self.newer),
            "the second poll reads the newer posting: {:?}",
            self.polls[1].0
        );
        assert!(self.polls[1].1, "the second poll judges the newer posting's record and pages it");
        assert!(self.polls.iter().all(|(read, _)| read.len() <= MAX_WINDOWS_PER_POLL), "no poll reads past its budget");
    }

    /// Asserts that every older posting is read at least twice over the four polls: once first, and again in turn.
    fn assert_each_older_read_again(&self) {
        for seq in &self.older {
            let reads: usize = self.polls.iter().map(|(read, _)| read.iter().filter(|each| *each == seq).count()).sum();
            assert!(reads >= 2, "seq {seq} is read {reads} times: {:?}", self.polls);
        }
    }
}

/// Runs four polls of a watcher over seventeen older postings, one more than a poll reads, below a newer posting. Each
/// posting is a checkpoint entry of the copy, posted in block 25, which is not final at the finalized block 20. The
/// store gives each older posting the empty record, which matches the copy and so stays provisional. With `failing`,
/// each read of an older posting's record fails instead. The newer posting's record differs from the copy.
async fn turns(name: &str, failing: bool) -> Turns {
    let operator = scratch_dir(&format!("watch-turns-{name}-operator"));
    let dir = scratch_dir(&format!("watch-turns-{name}-data"));
    let waiting = MAX_WINDOWS_PER_POLL + 1;
    // A checkpoint follows every third command, so this gives more checkpoint entries than the postings need.
    ticks(&operator, 3 * (waiting + 2)).await;
    let held = checkpoints(&operator);
    assert!(held.len() > waiting, "the copy holds {} checkpoint entries", held.len());
    let (older, newer) = (&held[..waiting], held[waiting]);
    let observed = Observed {
        at: block(30),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some(newer),
        head: None,
        finalized: Some(block(20)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let events = older.iter().chain([&newer]).map(|(seq, root)| posted(*seq, *root, 25)).collect();
    let chain = Answering {
        inner: Scripted { observed, verdict: None, asked: Default::default(), events },
        differs: newer.0,
        failing: if failing { older.iter().map(|(seq, _)| *seq).collect() } else { BTreeSet::new() },
        read: Mutex::default(),
    };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    watcher.scan.read(&watcher.chain, block(30), 1_000).await.unwrap();
    let mut polls = Vec::new();
    for _ in 0..4 {
        let before = watcher.chain.read.lock().unwrap().len();
        watcher.read_stored(&observed).await;
        watcher.judge(&observed).unwrap();
        let read = watcher.chain.read.lock().unwrap()[before..].to_vec();
        let raised: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
        let paged = raised
            .iter()
            .any(|alert| alert["alert"] == "watch_checkpoint_mismatch" && alert["seq"] == newer.0.to_string().as_str());
        polls.push((read, paged));
    }
    let older_matched =
        older.iter().filter(|posting| watcher.matched.contains(*posting)).map(|(seq, _)| *seq).collect();
    Turns { older: older.iter().map(|(seq, _)| *seq).collect(), newer: newer.0, polls, older_matched }
}
