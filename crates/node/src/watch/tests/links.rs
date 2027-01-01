//! Postings at a rebuilt interval link's seq, judged against a real follower's copy: the replica told the store's cap
//! takes the state where a link would stand as it passes the seq, and a posting at a link the replica passed with no
//! state there is judged against a replay of the copy to its seq.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use alloy::primitives::B256;

use super::copy::{DOMAIN, checkpoints, open};
use super::poll::ticks;
use crate::checkpoints::Work;
use crate::dispute::claims::{CommandClaim, LogClaims};
use crate::log::{
    Assignment, Checkpoint, CheckpointParent, CheckpointV3, LinkEntry, LogEntry, Offset, offset_of,
    truncate_to_checkpoint,
};
use crate::tee::EnclaveKey;
use crate::test_support::{log_entries, scratch_dir};
use crate::watch::check::{Checks, Held, Judged, Shown, Verdict};
use crate::watch::links::LinkRoots;

/// The operator's log after `count` ticks, a copy of it cut after its first checkpoint entry, and that entry's seq and
/// root.
pub(super) async fn operator_and_copy(label: &str, count: usize) -> (PathBuf, PathBuf, (u64, B256)) {
    let operator = scratch_dir(&format!("{label}-operator"));
    ticks(&operator, count).await;
    let first = checkpoints(&operator)[0];
    let copy = scratch_dir(&format!("{label}-copy"));
    std::fs::create_dir_all(&copy).unwrap();
    for file in std::fs::read_dir(&operator).unwrap().map(Result::unwrap).filter(|file| file.path().is_file()) {
        std::fs::copy(file.path(), copy.join(file.file_name())).unwrap();
    }
    truncate_to_checkpoint(&copy, first.0, &format!("{:#x}", first.1)).unwrap();
    (operator, copy, first)
}

/// The JSON lines of the operator's entries after the command at `after`, with `inserted`'s entry after every entry at
/// or before its seq.
pub(super) fn tail(operator: &Path, after: u64, inserted: Option<(u64, &LogEntry)>) -> Vec<u8> {
    let (mut previous, mut bytes, mut placed) = (None, Vec::new(), inserted.is_none());
    let mut line = |entry: &LogEntry| {
        bytes.extend(serde_json::to_vec(entry).unwrap());
        bytes.push(b'\n');
    };
    for entry in log_entries(operator) {
        let offset = offset_of(previous, &entry).unwrap();
        previous = Some(offset);
        if let Some((at, link)) = inserted.filter(|(at, _)| offset.seq > *at && !placed) {
            assert!(at > after, "the link comes after the copy's tip");
            line(link);
            placed = true;
        }
        if offset > Offset::start_of(after) {
            line(&entry);
        }
    }
    assert!(placed, "the operator's log goes on past the link's seq");
    bytes
}

/// A rebuilt link at `seq` over the checkpoint `parent`, signed by the test key at the root, logged prefix, stamp and
/// inputs digest the operator's commands give there, and that claim.
fn link_at(operator: &Path, seq: u64, parent: (u64, B256)) -> (LogEntry, CommandClaim) {
    link_signing(operator, seq, parent, Forged::default())
}

/// What a link signs other than what the operator's commands give at its seq. The replica refuses a link that signs
/// another prefix, so the prefix is not among them.
#[derive(Clone, Copy, Default)]
pub(super) struct Forged {
    pub stamp: Option<u64>,
    pub inputs: Option<B256>,
}

/// `link_at`, signing the fields `forged` names instead of the operator's.
pub(super) fn link_signing(operator: &Path, seq: u64, parent: (u64, B256), forged: Forged) -> (LogEntry, CommandClaim) {
    let (claim, inputs, _) = LogClaims::new(operator).command_states(&[seq + 1]).unwrap()[0];
    let stamp = u64::try_from(crate::replay_audit::links::stamp_at(operator, seq).unwrap()).unwrap();
    let domain = log_entries(operator)
        .into_iter()
        .find_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => checkpoint.domain,
            _ => None,
        })
        .unwrap_or(DOMAIN);
    let key = EnclaveKey::test_key();
    let parent = CheckpointParent { has_checkpoint: true, seq: parent.0, root: parent.1 };
    let v3 = CheckpointV3 {
        prefix: claim.logged,
        stamp: forged.stamp.unwrap_or(stamp),
        inputs: forged.inputs.unwrap_or(inputs),
        epoch: 1,
        assignment: Assignment::default(),
        seal_link: B256::ZERO,
        points: B256::ZERO,
    };
    let (signature, pq_signature) = key.sign_checkpoint_v3(domain, seq, &claim.root.0, parent, &v3).unwrap().fields();
    let checkpoint = Checkpoint {
        parent: Some(parent),
        seq,
        root: format!("{:#x}", claim.root),
        signature,
        pq_signature,
        signer: key.address_hex(),
        domain: Some(domain),
        deferred_withdrawals: true,
        v3: Some(v3),
    };
    let work = Work::capture(checkpoint, Default::default(), &engine_core::Engine::new());
    (LogEntry::Link(LinkEntry::sign(work, &key).unwrap()), claim)
}

/// A replica not told the store's cap holds any seq open for a link. Told that the store has no cap, it holds none.
/// Told the cap, it holds a seq a whole cap after the checkpoint entry it opened at.
#[tokio::test]
async fn a_replica_places_links_by_the_cap_it_was_told() {
    let (_operator, copy, first) = operator_and_copy("watch-links-places", 14).await;
    let mut follower = open(&copy);
    let seq = first.0 + 3;
    assert!(follower.replica().may_hold_link(seq), "any seq before the cap is told");
    follower.want_link_roots(None);
    assert!(!follower.replica().may_hold_link(seq), "no seq under a store with no cap");
    follower.want_link_roots(Some(3));
    assert!(follower.replica().may_hold_link(seq), "a whole cap after the checkpoint entry");
}

/// A replica told the store's cap after its open takes the state one cap past the checkpoint entry it opened at, as
/// it passes that seq, and a posting there is judged on it.
#[tokio::test]
async fn a_replica_told_the_cap_takes_the_state_where_a_link_would_stand() {
    let (operator, copy, first) = operator_and_copy("watch-links-cap", 14).await;
    let held: Vec<u64> = checkpoints(&operator).iter().map(|(seq, _)| *seq).collect();
    let cap = (1..).find(|cap| !held.contains(&(first.0 + cap))).unwrap();
    let boundary = first.0 + cap;
    let mut follower = open(&copy);
    let tip = follower.last_seq().unwrap();
    assert_eq!(tip, first.0, "the copy stops at its first checkpoint entry");
    follower.want_link_roots(Some(cap));
    follower.take_tail(Offset::start_of(tip), &tail(&operator, tip, None)).unwrap();

    let claim = LogClaims::new(&operator).command_claims(&[boundary + 1]).unwrap()[0];
    assert_eq!(follower.replica().taken_root(boundary), Some(claim.root), "the state where a link would stand");
    let mut checks = Checks::new(Duration::from_secs(60));
    let now = Instant::now();
    assert_eq!(checks.judge(Judged::Checkpoint(boundary, claim.root), &mut follower, now), Verdict::Matches);
    assert_eq!(
        checks.judge(Judged::Checkpoint(boundary, B256::repeat_byte(0x31)), &mut follower, now),
        Verdict::Differs { held: Some(claim.root) },
        "a false root at the boundary"
    );
}

/// A posting at a rebuilt link the replica passed with no state there is judged against a replay of the copy to the
/// link's seq: it waits while the replay runs, then matches the root the copy's commands give and differs from any
/// other. A seq with no link is left to the other checks.
#[tokio::test]
async fn a_posting_at_a_passed_link_is_judged_against_a_replay_of_the_copy() {
    let (operator, copy, first) = operator_and_copy("watch-links-replay", 14).await;
    let held: Vec<u64> = checkpoints(&operator).iter().map(|(seq, _)| *seq).collect();
    let seq = (first.0 + 1..).find(|seq| !held.contains(seq)).unwrap();
    let (link, claim) = link_at(&operator, seq, first);
    let mut follower = open(&copy);
    let tip = follower.last_seq().unwrap();
    // The link comes after the command past its seq, so the replica has passed its seq with no state there.
    follower.take_tail(Offset::start_of(tip), &tail(&operator, tip, Some((seq + 1, &link)))).unwrap();
    assert!(follower.replica().rebuilt_link(seq).is_some(), "the replica took the link");
    assert_eq!(follower.root_at(seq), Shown::Gone, "the replica holds no state at the link's seq");

    let mut links = LinkRoots::default();
    let verdict = loop {
        links.poll();
        match links.verdict(seq, claim.root, &follower) {
            Some(Verdict::Waiting) => {
                assert!(links.running(seq), "a wait is a replay running, which the judge pages");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            verdict => break verdict,
        }
    };
    assert_eq!(verdict, Some(Verdict::Matches), "the root the copy's commands give at the link's seq");
    assert!(!links.running(seq), "the replay has ended");
    let stamp = crate::replay_audit::links::stamp_at(&operator, seq).unwrap();
    let reached = links.reached(seq).expect("what the replay reached");
    let (_, inputs, _) = LogClaims::new(&operator).command_states(&[seq + 1]).unwrap()[0];
    assert_eq!((reached.claim.logged, reached.stamp, reached.inputs), (claim.logged, stamp, inputs));
    assert_eq!(
        links.verdict(seq, B256::repeat_byte(0x32), &follower),
        Some(Verdict::Differs { held: Some(claim.root) }),
        "any other root differs"
    );
    let without = (seq + 1..).find(|other| !held.contains(other)).unwrap();
    assert_eq!(links.verdict(without, claim.root, &follower), None, "no link at that seq");
}
