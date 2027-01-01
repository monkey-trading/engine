//! Tests of a poll's judgment of a checkpoint that a real follower's copy has not reached.
//!
//! The test feeds the copy the operator's log a few commands at a time, as a stream would. The copy must hold the
//! checkpoint's seq early enough for a challenge inside the challenge window. The watcher reads that window from the
//! vault's checkpoint store, once.
//!
//! A false checkpoint over a stream that gives one command a poll pages `watch_log_missing` once the grace has passed,
//! though the copy moves at every poll. The page names the copy as too slow, and the watcher holds the posting missing
//! for its challenger. An honest checkpoint over a copy that catches up in time raises nothing. A window that does not
//! read is read again at each poll, and a window no longer than the watcher's lead leaves the stall rule alone.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use alloy::primitives::{Address, Bytes};
use alloy::sol_types::{SolCall, SolValue};
use engine_core::eip712::B256;
use engine_core::types::AccountId;

use super::copy::{checkpoints, open, signer};
use super::poll::{FALSE_ROOT, block, config, posted, ticks, watcher};
use crate::checkpoints::store::{StoredCheckpoint, challengeWindowCall};
use crate::custody::{BlockRef, Observed, PostedCheckpoint};
use crate::log::{Offset, offset_of};
use crate::test_support::{capture_alerts, log_entries, scratch_dir};
use crate::watch::chain::{HeadVerdict, WatchChain};
use crate::watch::check::Judged;
use crate::watch::judge::{Open, lead, reach_by};

/// When the checkpoint was posted, in seconds of chain time.
const POSTED: u64 = 1_000;
/// The time between polls, in seconds.
const POLL: u64 = 10;
/// How long after its posting the copy must hold the checkpoint's seq, in seconds. The window is the watcher's lead and
/// this much more.
const TO_HOLD: u64 = 120;

/// A vault whose checkpoint store holds `record` at the posted seq and has the challenge window `window`, in seconds.
/// Its first `failing` reads of the window fail, and `reads` counts every read of it.
struct Vault {
    observed: Observed,
    events: Vec<PostedCheckpoint>,
    record: StoredCheckpoint,
    window: u64,
    failing: AtomicU32,
    reads: AtomicU32,
}

impl WatchChain for Vault {
    async fn observe(&self) -> anyhow::Result<Observed> {
        Ok(self.observed)
    }

    async fn checkpoints(&self, from: u64, to: u64, _: BlockRef) -> anyhow::Result<(Vec<PostedCheckpoint>, BlockRef)> {
        Ok((self.events.iter().filter(|event| (from..=to).contains(&event.block)).copied().collect(), block(to)))
    }

    async fn header(&self, number: u64) -> anyhow::Result<BlockRef> {
        Ok(block(number))
    }

    async fn signers(&self, _: BlockRef, _: u64) -> anyhow::Result<BTreeSet<AccountId>> {
        Ok([signer()].into())
    }

    async fn stored(&self, _: BlockRef, _: u64) -> anyhow::Result<StoredCheckpoint> {
        Ok(self.record.clone())
    }

    async fn head_verdict(
        &self,
        _: BlockRef,
        _: (u64, (u64, B256)),
        _: Option<&engine_wire::PqPublicKey>,
    ) -> anyhow::Result<HeadVerdict> {
        anyhow::bail!("no head is posted")
    }

    async fn view(&self, _: BlockRef, _: &'static str, _: Address, data: Bytes) -> anyhow::Result<Bytes> {
        anyhow::ensure!(challengeWindowCall::abi_decode(&data).is_ok(), "an unexpected view");
        self.reads.fetch_add(1, Ordering::Relaxed);
        // The test reads the chain from one task, so a load and a store do not race.
        let left = self.failing.load(Ordering::Relaxed);
        if left > 0 {
            self.failing.store(left - 1, Ordering::Relaxed);
            anyhow::bail!("no quorum on the window");
        }
        Ok(self.window.abi_encode().into())
    }
}

/// Returns the JSON lines of the log in `dir` after the command at `after`, through every entry at `through`.
fn lines_between(dir: &std::path::Path, after: u64, through: u64) -> Vec<u8> {
    let mut previous = None;
    let mut bytes = Vec::new();
    for entry in log_entries(dir) {
        let offset = offset_of(previous, &entry).unwrap();
        previous = Some(offset);
        if offset > Offset::start_of(after) && offset < Offset::start_of(through + 1) {
            bytes.extend(serde_json::to_vec(&entry).unwrap());
            bytes.push(b'\n');
        }
    }
    bytes
}

/// How a test runs its polls.
struct Run {
    /// The number of commands the copy receives after each poll, given the number it starts short of the seq.
    pace: fn(u64) -> u64,
    /// Whether the posting names the false root, rather than the operator's own root at the seq.
    false_root: bool,
    /// The challenge window's length beyond the watcher's lead, in seconds.
    room: u64,
    /// How many of the window's reads fail first.
    failing: u32,
    /// How long after each poll's chain read the poll judges, in seconds.
    late: u64,
    /// Whether the store's record loses its signer, as after a strike, at the poll after the first page.
    strike: bool,
}

/// What the polls found.
struct Polled {
    /// The seconds after the posting of the first poll that paged, with the page's alert and message.
    paged: Option<(u64, String, String)>,
    /// Whether the watcher held the posting missing for its challenger when it paged.
    held_missing: bool,
    /// Whether the last poll found the checkpoint matched.
    matched: bool,
    /// How many pages the polls after the strike raised.
    paged_after_strike: u32,
    /// How many times the window was read, and the window the watcher holds at the end.
    reads: u32,
    window: Option<u64>,
}

/// Writes an operator's log and copies it, cut back to its first checkpoint. It posts the seq of the log's last
/// checkpoint before its last command, with a record that holds the copy's prefix and timestamp there. Each poll reads
/// the store and judges every `POLL` seconds. The copy then receives `run.pace` commands of the operator's log. The
/// polls end once the copy holds the log's last command, or once the window has passed. Returns what the polls found.
async fn poll_feeding(name: &str, run: Run) -> Polled {
    let (operator, copy, dir) =
        (scratch_dir(&format!("{name}-operator")), scratch_dir(&format!("{name}-copy")), scratch_dir(name));
    ticks(&operator, 60).await;
    let entries = checkpoints(&operator);
    let last = open(&operator).replica().last_seq().unwrap();
    // The store's record matches only once the copy has read past the checkpoint's seq.
    let (seq, honest) =
        *entries.iter().rev().find(|(seq, _)| *seq < last).expect("a checkpoint before the last command");
    let first = entries[0];
    let short = seq - first.0;
    assert!(short > 40, "the copy starts {short} commands short of the checkpoint, more than a trickle takes in time");
    let pace = (run.pace)(short);
    std::fs::create_dir_all(&copy).unwrap();
    for file in std::fs::read_dir(&operator).unwrap().map(Result::unwrap).filter(|file| file.path().is_file()) {
        std::fs::copy(file.path(), copy.join(file.file_name())).unwrap();
    }
    crate::log::truncate_to_checkpoint(&copy, first.0, &format!("{:#x}", first.1)).unwrap();
    let posted_root = if run.false_root { FALSE_ROOT } else { honest };
    let held = open(&operator).replica().link_at(seq).expect("the link at the checkpoint's seq");
    let mut observed = Observed {
        at: block(20),
        time: POSTED,
        signer: signer(),
        epoch: 1,
        latest: Some((seq, posted_root)),
        head: None,
        finalized: Some(block(20)),
    };
    // The log holds no v3 checkpoint entry, so an ended epoch's record that holds the copy's prefix and timestamp
    // matches.
    let record = StoredCheckpoint {
        root: alloy::primitives::B256::from(posted_root.0),
        prefix: held.link.0.into(),
        stamp: u64::try_from(held.ts).unwrap(),
        signer: Address::from(signer().0),
        epoch: 0,
        postedAt: POSTED,
        ..StoredCheckpoint::absent()
    };
    let mut cfg = config(&dir);
    cfg.availability = None;
    let window = lead(cfg.poll_interval, None).as_secs() + run.room;
    let events = vec![posted(seq, posted_root, 5)];
    let (failing, reads) = (AtomicU32::new(run.failing), AtomicU32::new(0));
    let mut watcher = watcher(&cfg, &copy, Vault { observed, events, record, window, failing, reads }, 0);
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    let (_guard, mut alerts) = capture_alerts();
    let start = Instant::now();
    let mut polled =
        Polled { paged: None, held_missing: false, matched: false, paged_after_strike: 0, reads: 0, window: None };
    let mut struck = false;
    for elapsed in (0..window).step_by(POLL as usize) {
        let at = start + Duration::from_secs(elapsed);
        observed.time = POSTED + elapsed;
        if polled.paged.is_some() && run.strike {
            watcher.chain.record.signer = Address::ZERO;
            struck = true;
        }
        watcher.read_stored(&observed).await;
        watcher.judge_at(&observed, (at, at + Duration::from_secs(run.late))).unwrap();
        if struck {
            while alerts.try_recv().is_ok() {
                polled.paged_after_strike += 1;
            }
        }
        if let (None, Ok(alert)) = (&polled.paged, alerts.try_recv()) {
            polled.paged = Some((elapsed, alert["alert"].clone(), alert["message"].clone()));
            polled.held_missing = watcher.open.contains(&Open::Missing(Judged::Checkpoint(seq, posted_root)));
        }
        polled.matched = watcher.matched.contains(&(seq, posted_root));
        let follower = watcher.following.follower().expect("following");
        let tip = follower.replica().last_seq().unwrap();
        if tip >= last {
            break;
        }
        let next = (tip + pace).min(last);
        follower.take_tail(Offset::start_of(tip), &lines_between(&operator, tip, next)).unwrap();
    }
    (polled.reads, polled.window) = (watcher.chain.reads.load(Ordering::Relaxed), watcher.window);
    polled
}

/// The stream gives the copy one command a poll toward a false checkpoint. The watcher pages once the grace has passed,
/// well before the time by which the copy must hold the checkpoint's seq. The page names the copy as too slow. The
/// watcher also holds the posting missing, which hands it to the challenger.
#[tokio::test]
async fn a_false_checkpoint_over_a_trickled_stream_pages_once_the_grace_has_passed() {
    let run = Run { pace: |_| 1, false_root: true, room: TO_HOLD, failing: 0, late: 0, strike: false };
    let polled = poll_feeding("watch-trickle-false", run).await;
    let (at, alert, message) = polled.paged.expect("a page");
    let grace = config(&scratch_dir("watch-trickle-false-cfg")).log_grace.as_secs();
    assert_eq!((at, alert.as_str()), (grace, "watch_log_missing"), "paged at the first poll past the grace");
    assert!(message.contains("too slowly"), "the page names the copy as too slow: {message}");
    assert!(polled.held_missing, "the watcher holds the posting missing for its challenger");
    assert!(at < TO_HOLD, "paged before the time the copy must hold the seq");
}

/// A posting the watcher holds missing has its store record read again at each poll. A strike that leaves the record
/// no signer then takes its set time away, and the trickled copy, which keeps moving, pages no more as too slow. Read
/// once, the record would keep its signer, and the page would repeat at every poll.
#[tokio::test]
async fn a_struck_posting_held_missing_pages_no_more_as_too_slow() {
    let run = Run { pace: |_| 1, false_root: true, room: TO_HOLD, failing: 0, late: 0, strike: true };
    let polled = poll_feeding("watch-trickle-struck", run).await;
    assert!(polled.held_missing, "the posting was held missing");
    assert_eq!(polled.paged_after_strike, 0, "no page once the record lost its signer");
}

/// An honest checkpoint over a copy that catches up in eight polls, 40 seconds before it must, raises nothing. It
/// matches once the copy holds it.
#[tokio::test]
async fn an_honest_checkpoint_over_a_copy_catching_up_in_time_raises_nothing() {
    let run =
        Run { pace: |short| short.div_ceil(8), false_root: false, room: TO_HOLD, failing: 0, late: 0, strike: false };
    let polled = poll_feeding("watch-trickle-honest", run).await;
    assert_eq!(polled.paged.map(|(_, alert, message)| (alert, message)), None);
    assert!(polled.matched, "the checkpoint matches once the copy holds it");
}

/// A window whose first four reads fail is read again at each poll until a read succeeds, and then never again. Until
/// then, the trickled copy has no time by which it must hold the seq. Only a stall could page it, and the grace passes
/// with no page. The copy is already too slow, so it pages at the poll that reads the window.
#[tokio::test]
async fn a_window_that_does_not_read_is_read_again_until_it_does_and_then_held() {
    let run = Run { pace: |_| 1, false_root: true, room: TO_HOLD, failing: 4, late: 0, strike: false };
    let polled = poll_feeding("watch-trickle-unread", run).await;
    let (at, alert, _) = polled.paged.expect("a page");
    let grace = config(&scratch_dir("watch-trickle-unread-cfg")).log_grace.as_secs();
    assert_eq!((at, alert.as_str()), (grace + POLL, "watch_log_missing"), "paged at the poll that reads the window");
    assert_eq!(polled.reads, 5, "four failed reads, then one that succeeds and is held");
    assert!(polled.window.is_some(), "the window is held");
}

/// A window no longer than the watcher's lead gives no time by which the copy must hold the seq. A copy that the stream
/// moves one command a poll is then left to the stall rule, and pages nothing while it moves.
#[tokio::test]
async fn a_window_no_longer_than_the_lead_leaves_a_trickled_copy_to_the_stall_rule() {
    let run = Run { pace: |_| 1, false_root: false, room: 0, failing: 0, late: 0, strike: false };
    let polled = poll_feeding("watch-trickle-short-window", run).await;
    assert_eq!(polled.paged.map(|(_, alert, message)| (alert, message)), None);
    assert_eq!(polled.reads, 1, "the window is read once");
}

/// The time by which the copy must hold the seq is reckoned from the poll's chain read, not from its later judgment.
/// Here the copy must hold the seq 5 seconds after the posting, and each poll judges 10 seconds after its read. The
/// first poll, at the posting, is already past that time when it judges, so it pages at once. Reckoned from the
/// judgment, the time would still be 5 seconds away.
#[tokio::test]
async fn a_set_time_is_reckoned_from_the_chain_read_not_the_later_judgment() {
    let run = Run { pace: |_| 1, false_root: true, room: 5, failing: 0, late: 10, strike: false };
    let polled = poll_feeding("watch-trickle-late", run).await;
    let (at, alert, _) = polled.paged.expect("a page");
    assert_eq!((at, alert.as_str()), (0, "watch_log_missing"), "paged at the first poll");
}

/// A posting has a time by which the copy must hold its seq only in these cases. The store's record and the window
/// must both be read. The record must be the posting's. The record has no signer after a strike, and another root after
/// a posting made again at the seq. Once the window has closed, the watcher must hold the posting open.
#[test]
fn a_posting_has_a_time_to_hold_only_while_the_store_holds_its_record() {
    let (now, lead) = (Instant::now(), Duration::from_secs(450));
    let record = StoredCheckpoint {
        root: alloy::primitives::B256::from(FALSE_ROOT.0),
        signer: Address::from(signer().0),
        postedAt: POSTED,
        ..StoredCheckpoint::absent()
    };
    let at = (now, POSTED + 30);
    let given = |record: Option<&StoredCheckpoint>, root: B256, window: Option<u64>, open: bool, at: (Instant, u64)| {
        reach_by((record, root, open), window, lead, at)
    };
    assert_eq!(given(Some(&record), FALSE_ROOT, Some(570), false, at), Some(now + Duration::from_secs(90)));
    assert_eq!(given(None, FALSE_ROOT, Some(570), false, at), None, "no record read");
    assert_eq!(given(Some(&record), FALSE_ROOT, None, false, at), None, "no window read");
    let struck = StoredCheckpoint { signer: Address::ZERO, ..record.clone() };
    assert_eq!(given(Some(&struck), FALSE_ROOT, Some(570), false, at), None, "a struck posting");
    assert_eq!(given(Some(&record), B256::repeat_byte(0x01), Some(570), false, at), None, "another root");
    let closed = (now, POSTED + 570);
    assert_eq!(given(Some(&record), FALSE_ROOT, Some(570), false, closed), None, "a closed window, not held open");
    assert_eq!(given(Some(&record), FALSE_ROOT, Some(570), true, closed), Some(now), "a closed window, held open");
}
