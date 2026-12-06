//! The PQ-covered log's dev scenario (#1597). A node writes flow for a few seconds: its log, sealed a second or more
//! apart and before every checkpoint, replays PQ-covered to its last command under the signer's key, whether each
//! run's last seal or every seal is checked. A copy with one run's seal removed, or with every signer and `pq` entry
//! stripped, is refused given the signer's identity, the stripped one standing for the vault's epoch pair by its key
//! id. A tail appended with valid ECDSA seals and no MAC, as a quantum forger would append it, is cut at recovery while
//! no anchor names it, and the start fails closed, changing nothing, once a posted head names it. Then a member
//! follows a release from before the seals, takes the log by its tail, starts on it, seals, restarts, and the whole
//! log replays PQ-covered: the first seal covers the earlier release's commands through the cumulative prefix.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::time::{Duration, Instant};

use engine_core::command::{Command, Sequenced};
use engine_core::types::AccountId;

use super::frontier::{Anchors, Own, TailUnauthenticated, recover_tail};
use crate::log::command_seal::command_link;
use crate::log::{CheckpointDomain, CommandEntry, LogEntry, SealChecks};
use crate::sequencer::{Expected, Identities, replay_path_expecting};
use crate::tee::EnclaveKey;
use crate::test_support::{TestSequencer, deposit, log_entries, scratch_dir};

const DOMAIN: CheckpointDomain = CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };

/// How long the node writes flow: long enough for seals a second apart.
const FLOW: Duration = Duration::from_millis(2_500);

fn signer() -> AccountId {
    AccountId(EnclaveKey::test_key().address())
}

/// The test key's identity, as an attestation names it.
fn keyed() -> Identities {
    BTreeMap::from([(signer(), Expected::Key(EnclaveKey::test_key().pq_public_key().clone()))])
}

/// The last command's seq among `entries`.
fn last_command(entries: &[LogEntry]) -> u64 {
    entries
        .iter()
        .rev()
        .find_map(|entry| match entry {
            LogEntry::Command(command) => Some(command.sequenced.seq),
            _ => None,
        })
        .expect("a command")
}

/// `entries` written to one log file at `path`.
fn write_file(path: &std::path::Path, entries: &[LogEntry]) {
    let mut file = std::fs::File::create(path).unwrap();
    for entry in entries {
        writeln!(file, "{}", serde_json::to_string(entry).unwrap()).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_pq_covered_log() {
    let dir = scratch_dir("pq-covered-log");
    let node = TestSequencer::start(&dir, 4096);
    let began = Instant::now();
    let mut n = 0;
    while began.elapsed() < FLOW {
        node.submit(if n % 3 == 0 { deposit(1_000, &format!("pq-log-{n}")) } else { Command::Tick }).await;
        n += 1;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    node.stop().await;
    let entries = log_entries(&dir);

    // Seals a second or more apart, each segment's key before its first, and one before every checkpoint entry.
    let seals = entries.iter().filter(|entry| matches!(entry, LogEntry::Pq(_))).count();
    assert!(seals >= 3, "{seals} seals in {FLOW:?} of flow and its checkpoints");
    assert!(entries.iter().any(|entry| matches!(entry, LogEntry::Signer(_))), "no signer entry");
    for (index, entry) in entries.iter().enumerate() {
        if let LogEntry::Checkpoint(checkpoint) = entry {
            assert!(
                matches!(&entries[index - 1], LogEntry::Pq(seal) if seal.seq == checkpoint.seq),
                "the checkpoint at seq {} follows no seal of it",
                checkpoint.seq
            );
        }
    }

    // The whole log replays PQ-covered to its last command, at run ends and seal by seal.
    let last = last_command(&entries);
    for seals in [SealChecks::RunEnds, SealChecks::Every(crate::log::ReplayWorkers::available())] {
        let replayed = replay_path_expecting(&dir, Some(DOMAIN), Some(signer()), seals, &keyed()).unwrap();
        assert_eq!(
            replayed.origin.coverage().to_string(),
            format!("PQ-covered through seq {last}; 0 commands after it")
        );
    }

    // One run's seal removed: the one before a checkpoint in the middle of the log.
    let removed = entries
        .iter()
        .enumerate()
        .filter(|(index, entry)| {
            matches!(entry, LogEntry::Pq(_)) && matches!(entries.get(index + 1), Some(LogEntry::Checkpoint(_)))
        })
        .map(|(index, _)| index)
        .nth(1)
        .expect("a second checkpoint's seal");
    let mut stripped = entries.clone();
    stripped.remove(removed);
    let one = scratch_dir("pq-covered-log-removed").join("log.jsonl");
    write_file(&one, &stripped);
    let refused = replay_path_expecting(&one, Some(DOMAIN), Some(signer()), SealChecks::RunEnds, &keyed());
    let refused = refused.err().expect("a copy with a run's seal removed replayed");
    assert!(format!("{refused:#}").contains("pq seal"), "{refused:#}");

    // Every signer and pq entry stripped, given the key id the vault's epoch pair names: refused. Given no identity,
    // the replay passes and says its cover is unchecked.
    let bare: Vec<_> =
        entries.iter().filter(|entry| !matches!(entry, LogEntry::Pq(_) | LogEntry::Signer(_))).cloned().collect();
    let all = scratch_dir("pq-covered-log-stripped").join("log.jsonl");
    write_file(&all, &bare);
    let id = EnclaveKey::test_key().pq_public_key().key_id();
    let pair = BTreeMap::from([(signer(), Expected::KeyId(id))]);
    let refused = replay_path_expecting(&all, Some(DOMAIN), Some(signer()), SealChecks::RunEnds, &pair);
    let refused = refused.err().expect("a copy stripped of its seals replayed under the key id");
    assert!(format!("{refused:#}").contains("no pq seal of"), "{refused:#}");
    let unchecked = replay_path_expecting(&all, Some(DOMAIN), None, SealChecks::RunEnds, &Identities::new()).unwrap();
    assert!(unchecked.origin.coverage().to_string().starts_with("PQ cover unchecked"));

    // A tail with a valid ECDSA seal and no MAC: cut while no anchor names it, refused once a posted head does.
    let key = EnclaveKey::test_key();
    let journal = key.journal_mac_key();
    let own = Own { key: &journal, signer: signer(), pq: key.pq_public_key(), domain: DOMAIN };
    let forged = forge(&dir);
    let cut = recover_tail(&dir, &own, &Anchors::default()).unwrap().expect("the forged tail is cut");
    assert_eq!((cut.through.seq, last_command(&log_entries(&dir))), (forged, last));
    let forged = forge(&dir);
    let newest = crate::log::list_segments(&dir).unwrap().pop().unwrap().1;
    let before = std::fs::read(&newest).unwrap();
    let posted = Anchors { checkpoints: Vec::new(), named: Some(forged) };
    let refused = recover_tail(&dir, &own, &posted).unwrap_err();
    assert!(refused.is::<TailUnauthenticated>(), "{refused:#}");
    assert_eq!(std::fs::read(&newest).unwrap(), before, "the refused start changed the log");
}

/// Appends the next command, sealed by the test key over the link the log's chain gives it, with no MAC; returns
/// its seq.
fn forge(dir: &std::path::Path) -> u64 {
    let entries = log_entries(dir);
    let replayed = crate::sequencer::replay(&entries).unwrap();
    let last = entries.iter().rev().find_map(|entry| match entry {
        LogEntry::Command(command) => Some(command.sequenced.clone()),
        _ => None,
    });
    let last = last.unwrap();
    let mut forged = CommandEntry {
        sequenced: Sequenced { seq: last.seq + 1, ts: last.ts + 1, cmd: Command::Tick },
        events: Some(Vec::new()),
        seal: None,
    };
    forged.seal =
        Some(EnclaveKey::test_key().seal_command(DOMAIN, command_link(replayed.origin.link, &forged).unwrap()));
    let newest = crate::log::list_segments(dir).unwrap().pop().unwrap().1;
    let mut file = std::fs::OpenOptions::new().append(true).open(newest).unwrap();
    writeln!(file, "{}", serde_json::to_string(&LogEntry::Command(forged)).unwrap()).unwrap();
    last.seq + 1
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_a_member_takes_the_log_of_a_release_from_before_the_seals() {
    // The incumbent, on a release from before the seals, hands over at its final checkpoint.
    let (full, copy) = (scratch_dir("pq-before-seals-full"), scratch_dir("pq-before-seals-copy"));
    let node = TestSequencer::start_before_journal(&full, 1024);
    for _ in 0..6 {
        node.submit(Command::Tick).await;
    }
    let (reply, stopped) = tokio::sync::oneshot::channel();
    node.tx.send(crate::sequencer::Request::FinalCheckpoint(reply)).await.unwrap();
    stopped.await.unwrap().unwrap();
    node.stop().await;
    let entries = log_entries(&full);
    assert!(!entries.iter().any(|entry| matches!(entry, LogEntry::Pq(_) | LogEntry::Mac(_) | LogEntry::Signer(_))));

    // The member follows it: with no seal of its signer, its tip is final, as from a release before them.
    let mut follower = crate::standby::Follower::open(
        &copy,
        crate::test_support::SEGMENT_COMMANDS,
        DOMAIN,
        signer(),
        [signer()].into(),
        None,
        |_| {},
    )
    .unwrap();
    let mut bytes = Vec::new();
    for entry in &entries {
        bytes.extend(serde_json::to_vec(entry).unwrap());
        bytes.push(b'\n');
    }
    follower.take_entries(None, &bytes).unwrap();
    assert!(!follower.replica().seals(&signer()), "the incumbent wrote no seal");
    let LogEntry::Checkpoint(head) = entries.last().unwrap() else { panic!("the log ends at its final checkpoint") };
    let parent = crate::log::CheckpointParent { has_checkpoint: true, seq: head.seq, root: head.root.parse().unwrap() };
    let log = follower.into_log(Some(parent), signer(), None).unwrap();

    // It starts on the copy, which ends with its MAC, then sequences and seals, stops, and restarts.
    let (stream, _) = tokio::sync::broadcast::channel(16);
    let (withdrawals, _) = tokio::sync::mpsc::unbounded_channel();
    let (manifest, _) = tokio::sync::watch::channel(Default::default());
    let cfg = crate::test_support::sequencer_config(&copy, manifest);
    let key = std::sync::Arc::new(EnclaveKey::test_key());
    drop(crate::sequencer::Sequencer::recover_from(log, cfg, key, stream, withdrawals).unwrap());
    assert!(matches!(log_entries(&copy).last(), Some(LogEntry::Mac(_))), "the start's MAC ends the copy");
    for _ in 0..2 {
        let node = TestSequencer::start(&copy, 1024);
        node.submit(Command::Tick).await;
        node.stop().await;
    }
    let key = EnclaveKey::test_key();
    let journal = key.journal_mac_key();
    let own = Own { key: &journal, signer: signer(), pq: key.pq_public_key(), domain: DOMAIN };
    assert_eq!(recover_tail(&copy, &own, &Anchors::default()).unwrap(), None, "its own MACs end the log");

    // The whole log replays PQ-covered, the earlier release's commands through the member's first seal.
    let last = last_command(&log_entries(&copy));
    let replayed = replay_path_expecting(&copy, Some(DOMAIN), Some(signer()), SealChecks::RunEnds, &keyed()).unwrap();
    assert_eq!(replayed.origin.coverage().to_string(), format!("PQ-covered through seq {last}; 0 commands after it"));
}
