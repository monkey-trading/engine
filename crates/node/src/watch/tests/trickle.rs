//! A poll's judgment of a checkpoint that a real follower's copy has not reached, while the test feeds the copy the
//! operator's log a few commands at a time, as a stream would. The copy must hold the checkpoint's seq early enough
//! for a challenge inside the challenge window, which the watcher reads from the vault's checkpoint store.
//!
//! A false checkpoint over a stream that gives one command a poll pages `watch_log_missing` once the grace has
//! passed, naming the copy as too slow, though the copy moves at every poll. An honest checkpoint over a copy that
//! catches up in time raises nothing.

use std::collections::BTreeSet;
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
use crate::watch::judge::{lead, reach_by};

/// When the checkpoint was posted, in seconds of chain time.
const POSTED: u64 = 1_000;
/// The time between polls, in seconds.
const POLL: u64 = 10;
/// How long after its posting the copy must hold the checkpoint's seq, in seconds: the window is the watcher's lead
/// and this much more.
const TO_HOLD: u64 = 120;

/// A vault whose checkpoint store keeps `record` at the posted seq and has the challenge window `window`, in seconds.
struct Vault {
    observed: Observed,
    events: Vec<PostedCheckpoint>,
    record: StoredCheckpoint,
    window: u64,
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
        Ok(self.window.abi_encode().into())
    }
}

/// The JSON lines of the log in `dir` after the command at `after`, through every entry at `through`.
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

/// What the polls found: the seconds after the posting of the first poll that paged, with the page's alert and
/// message, and whether the last poll found the checkpoint matched.
struct Polled {
    paged: Option<(u64, String, String)>,
    matched: bool,
}

/// Writes an operator's log, copies it cut back to its first checkpoint, and posts its last checkpoint's seq with
/// `root` and a record that holds the copy's prefix and stamp there. Every `POLL` seconds, a poll reads the chain and
/// judges, and then the copy is fed `pace` commands of the operator's log, `pace` given the commands the copy starts
/// short of the seq. The polls end once the copy holds the seq or the window has passed. Returns what they found.
async fn poll_feeding(name: &str, pace: impl Fn(u64) -> u64, root: impl Fn(B256) -> B256) -> Polled {
    let (operator, copy, dir) =
        (scratch_dir(&format!("{name}-operator")), scratch_dir(&format!("{name}-copy")), scratch_dir(name));
    ticks(&operator, 60).await;
    let entries = checkpoints(&operator);
    let (first, (seq, honest)) = (entries[0], *entries.last().unwrap());
    let (short, pace) = (seq - first.0, pace(seq - first.0));
    assert!(
        short > 40,
        "the copy starts {short} commands short of the checkpoint, more than the trickle takes in time"
    );
    std::fs::create_dir_all(&copy).unwrap();
    for file in std::fs::read_dir(&operator).unwrap().map(Result::unwrap).filter(|file| file.path().is_file()) {
        std::fs::copy(file.path(), copy.join(file.file_name())).unwrap();
    }
    crate::log::truncate_to_checkpoint(&copy, first.0, &format!("{:#x}", first.1)).unwrap();
    let posted_root = root(honest);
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
    // The log holds no v3 checkpoint entry, so an ended epoch's record that holds the copy's prefix and stamp matches.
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
    let window = lead(cfg.log_grace, None).as_secs() + TO_HOLD;
    let chain = Vault { observed, events: vec![posted(seq, posted_root, 5)], record, window };
    let mut watcher = watcher(&cfg, &copy, chain, 0);
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    let (_guard, mut alerts) = capture_alerts();
    let start = Instant::now();
    let mut polled = Polled { paged: None, matched: false };
    for elapsed in (0..window).step_by(POLL as usize) {
        observed.time = POSTED + elapsed;
        watcher.read_stored(&observed).await;
        watcher.judge_at(&observed, start + Duration::from_secs(elapsed)).unwrap();
        if let (None, Ok(alert)) = (&polled.paged, alerts.try_recv()) {
            polled.paged = Some((elapsed, alert["alert"].clone(), alert["message"].clone()));
        }
        polled.matched = watcher.matched.contains(&(seq, posted_root));
        let follower = watcher.following.follower().expect("following");
        let tip = follower.replica().last_seq().unwrap();
        if tip >= seq {
            break;
        }
        let next = (tip + pace).min(seq);
        follower.take_tail(Offset::start_of(tip), &lines_between(&operator, tip, next)).unwrap();
    }
    polled
}

/// A false checkpoint the stream gives the copy one command of a poll toward is paged once the grace has passed, as a
/// copy taking commands too slowly to hold the seq in time, well before that time.
#[tokio::test]
async fn a_false_checkpoint_over_a_trickled_stream_pages_once_the_grace_has_passed() {
    let polled = poll_feeding("watch-trickle-false", |_| 1, |_| FALSE_ROOT).await;
    let (at, alert, message) = polled.paged.expect("a page");
    let grace = config(&scratch_dir("watch-trickle-false-cfg")).log_grace.as_secs();
    assert_eq!((at, alert.as_str()), (grace, "watch_log_missing"), "paged at the first poll past the grace");
    assert!(message.contains("too slowly"), "the page names the copy as too slow: {message}");
    assert!(at < TO_HOLD, "paged before the time the copy must hold the seq");
}

/// An honest checkpoint over a copy that catches up in eight polls, 40 seconds before it must, raises nothing, and
/// matches once the copy holds it.
#[tokio::test]
async fn an_honest_checkpoint_over_a_copy_catching_up_in_time_raises_nothing() {
    let polled = poll_feeding("watch-trickle-honest", |short| short.div_ceil(8), |honest| honest).await;
    assert_eq!(polled.paged.map(|(_, alert, message)| (alert, message)), None);
    assert!(polled.matched, "the checkpoint matches once the copy holds it");
}

/// A posting has a time by which the copy must hold its seq only once both the store's record and the window are read,
/// and only while the record is the posting's: a record with no signer, as after a strike, or with another root, as
/// for a posting made again at the seq, gives none.
#[test]
fn a_posting_has_a_time_to_hold_only_while_the_store_keeps_its_record() {
    let (now, lead) = (Instant::now(), Duration::from_secs(450));
    let record = StoredCheckpoint {
        root: alloy::primitives::B256::from(FALSE_ROOT.0),
        signer: Address::from(signer().0),
        postedAt: POSTED,
        ..StoredCheckpoint::absent()
    };
    let at = (now, POSTED + 30);
    assert_eq!(reach_by(Some(&record), FALSE_ROOT, Some(570), lead, at), Some(now + Duration::from_secs(90)));
    assert_eq!(reach_by(None, FALSE_ROOT, Some(570), lead, at), None, "no record read");
    assert_eq!(reach_by(Some(&record), FALSE_ROOT, None, lead, at), None, "no window read");
    let struck = StoredCheckpoint { signer: Address::ZERO, ..record.clone() };
    assert_eq!(reach_by(Some(&struck), FALSE_ROOT, Some(570), lead, at), None, "a struck posting");
    assert_eq!(reach_by(Some(&record), B256::repeat_byte(0x01), Some(570), lead, at), None, "another root");
}
