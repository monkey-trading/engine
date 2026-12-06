use std::io::Write as _;

use engine_core::command::{Command, Sequenced};

use super::*;
use crate::log::CommandEntry;
use crate::tee::EnclaveKey;
use crate::test_support::{TestSequencer, log_entries, scratch_dir};

fn domain() -> CheckpointDomain {
    CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) }
}

/// Runs `test` with the test sequencer's own keys and deployment.
fn with_own<T>(test: impl FnOnce(&Own<'_>) -> T) -> T {
    let key = EnclaveKey::test_key();
    let journal = key.journal_mac_key();
    test(&Own { key: &journal, signer: AccountId(key.address()), pq: key.pq_public_key(), domain: domain() })
}

/// A log the test sequencer wrote: its genesis and `ticks` more commands, drained.
async fn written(name: &str, ticks: usize) -> PathBuf {
    let dir = scratch_dir(name);
    let seq = TestSequencer::start(&dir, 64);
    for _ in 0..ticks {
        seq.submit(Command::Tick).await;
    }
    seq.stop().await;
    dir
}

/// The newest segment of the log in `dir`.
fn newest(dir: &Path) -> PathBuf {
    list_segments(dir).unwrap().pop().expect("a segment").1
}

/// Appends to the log in `dir` the next command, sealed by the enclave's key over the link the log's chain gives
/// it, as a quantum forger of ECDSA would write it, with no MAC; returns its seq.
fn forge_command(dir: &Path) -> u64 {
    let entries = log_entries(dir);
    let replayed = crate::sequencer::replay(&entries).expect("the log replays");
    let last = entries.iter().rev().find_map(|entry| match entry {
        LogEntry::Command(command) => Some(command.sequenced.clone()),
        _ => None,
    });
    let last = last.expect("a command");
    let mut forged = CommandEntry {
        sequenced: Sequenced { seq: last.seq + 1, ts: last.ts + 1, cmd: Command::Tick },
        events: Some(Vec::new()),
        seal: None,
    };
    let link = command_link(replayed.origin.link, &forged).unwrap();
    forged.seal = Some(EnclaveKey::test_key().seal_command(domain(), link));
    let mut file = std::fs::OpenOptions::new().append(true).open(newest(dir)).unwrap();
    let line = serde_json::to_string(&LogEntry::Command(forged)).unwrap();
    writeln!(file, "{line}").unwrap();
    last.seq + 1
}

/// The last command's seq the log in `dir` holds.
fn last_seq(dir: &Path) -> u64 {
    log_entries(dir)
        .iter()
        .rev()
        .find_map(|entry| match entry {
            LogEntry::Command(command) => Some(command.sequenced.seq),
            _ => None,
        })
        .expect("a command")
}

#[tokio::test]
async fn a_log_the_enclave_wrote_ends_on_its_mac_and_keeps_every_entry() {
    let dir = written("frontier-own", 3).await;
    assert!(matches!(log_entries(&dir).last(), Some(LogEntry::Mac(_))), "the drained log ends on a MAC");
    let before = std::fs::read(newest(&dir)).unwrap();
    assert_eq!(with_own(|own| recover_tail(&dir, own, &Anchors::default())).unwrap(), None);
    assert_eq!(std::fs::read(newest(&dir)).unwrap(), before);
}

#[tokio::test]
async fn a_forged_tail_no_anchor_names_is_cut_back_to_the_last_mac() {
    let dir = written("frontier-forged", 3).await;
    let kept = last_seq(&dir);
    let forged = forge_command(&dir);
    let cut = with_own(|own| recover_tail(&dir, own, &Anchors::default())).unwrap().expect("a cut");
    assert_eq!((cut.through.seq, cut.entries), (forged, 1));
    assert_eq!(last_seq(&dir), kept, "the forged command is gone");
    assert!(matches!(log_entries(&dir).last(), Some(LogEntry::Mac(_))), "the log ends on the enclave's MAC");
    crate::sequencer::Sequencer::read_log(&dir, |_| {}).expect("the cut log replays");
}

#[tokio::test]
async fn a_forged_tail_an_anchor_names_fails_closed_and_changes_nothing() {
    let dir = written("frontier-anchored", 3).await;
    let forged = forge_command(&dir);
    let before = std::fs::read(newest(&dir)).unwrap();
    let anchors = Anchors { checkpoints: Vec::new(), named: Some(forged) };
    let refused = with_own(|own| recover_tail(&dir, own, &anchors)).unwrap_err();
    let refused = refused.downcast::<TailUnauthenticated>().expect("an unauthenticated tail");
    assert_eq!(refused.named, Some(forged));
    assert_eq!(std::fs::read(newest(&dir)).unwrap(), before, "nothing changed");
}

#[tokio::test]
async fn a_torn_last_line_alone_is_no_tail() {
    let dir = written("frontier-torn", 2).await;
    let mut file = std::fs::OpenOptions::new().append(true).open(newest(&dir)).unwrap();
    file.write_all(br#"{"entry":"command","seq":"#).unwrap();
    assert_eq!(with_own(|own| recover_tail(&dir, own, &Anchors::default())).unwrap(), None);
}

#[tokio::test]
async fn another_enclaves_log_fails_closed() {
    let dir = written("frontier-other", 2).await;
    let other = EnclaveKey::generate();
    let journal = other.journal_mac_key();
    let own = Own { key: &journal, signer: AccountId(other.address()), pq: other.pq_public_key(), domain: domain() };
    let refused = recover_tail(&dir, &own, &Anchors::default()).unwrap_err();
    assert!(refused.downcast::<TailUnauthenticated>().is_ok(), "a log this enclave wrote none of");
}

#[test]
fn a_log_from_before_the_journal_fails_closed_unless_an_anchored_checkpoint_stands_in_it() {
    let dir = scratch_dir("frontier-legacy");
    let (manifest, _) = tokio::sync::watch::channel(Default::default());
    let mut seq = crate::sequencer::Sequencer::recover(
        crate::test_support::sequencer_config(&dir, manifest),
        std::sync::Arc::new(EnclaveKey::test_key()),
        tokio::sync::broadcast::channel(16).0,
        tokio::sync::mpsc::unbounded_channel().0,
    )
    .unwrap();
    seq.write_no_journal();
    seq.genesis(&crate::test_support::dev_config().genesis).unwrap();
    seq.trust(crate::test_support::trusted_now()).unwrap();
    drop(seq);
    let entries = log_entries(&dir);
    assert!(!entries.iter().any(|entry| matches!(entry, LogEntry::Mac(_) | LogEntry::Pq(_))), "no journal");
    let refused = with_own(|own| recover_tail(&dir, own, &Anchors::default())).unwrap_err();
    assert!(refused.downcast::<TailUnauthenticated>().is_ok(), "a legacy log with no anchor");
    let checkpoint = entries
        .iter()
        .rev()
        .find_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some(checkpoint.clone()),
            _ => None,
        })
        .expect("genesis checkpoints");
    let anchors = Anchors { checkpoints: vec![(checkpoint.seq, checkpoint.root.clone())], named: Some(checkpoint.seq) };
    with_own(|own| recover_tail(&dir, own, &anchors)).expect("the anchored checkpoint is a place to start");
    assert!(
        matches!(log_entries(&dir).last(), Some(LogEntry::Checkpoint(last)) if *last == checkpoint),
        "what follows the anchored checkpoint, which no MAC covers, is cut"
    );
}
