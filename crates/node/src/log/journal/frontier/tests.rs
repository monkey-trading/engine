use std::io::Write as _;

use engine_core::command::Command;

use super::*;
use crate::log::{Checkpoint, SignerKey};
use crate::tee::EnclaveKey;
use crate::test_support::{TestSequencer, forge_command, log_entries, scratch_dir};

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
    let anchors = Anchors { named: Some(forged), ..Anchors::default() };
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

#[tokio::test(flavor = "multi_thread")]
async fn a_log_from_before_the_journal_fails_closed_unless_an_anchored_checkpoint_stands_in_it() {
    let dir = scratch_dir("frontier-legacy");
    let node = TestSequencer::start_before_journal(&dir, 64);
    node.submit(Command::Tick).await;
    let (reply, stopped) = tokio::sync::oneshot::channel();
    node.tx.send(crate::sequencer::Request::FinalCheckpoint(reply)).await.unwrap();
    stopped.await.unwrap().unwrap();
    node.stop().await;
    let entries = log_entries(&dir);
    assert!(!entries.iter().any(|entry| matches!(entry, LogEntry::Mac(_) | LogEntry::Pq(_))), "no journal");
    let Some(LogEntry::Checkpoint(checkpoint)) = entries.last().cloned() else { panic!("a final checkpoint") };
    forge_command(&dir);
    let refused = with_own(|own| recover_tail(&dir, own, &Anchors::default())).unwrap_err();
    assert!(refused.downcast::<TailUnauthenticated>().is_ok(), "a legacy log with no anchor");
    let checkpoints = vec![(checkpoint.seq, checkpoint.root.parse().unwrap())];
    let anchors = Anchors { checkpoints, named: Some(checkpoint.seq), ..Anchors::default() };
    let cut = with_own(|own| recover_tail(&dir, own, &anchors)).expect("the anchored checkpoint is a place to start");
    assert_eq!(cut.map(|cut| cut.entries), Some(1), "the forged command after it");
    assert!(
        matches!(log_entries(&dir).last(), Some(LogEntry::Checkpoint(last)) if *last == checkpoint),
        "what follows the anchored checkpoint, which no MAC covers, is cut"
    );
}

/// A cut back to a checkpoint keeps the journal MACs right after it and drops a line a crash cut short past them, as
/// the cut drops everything after it, rather than refusing the copy.
#[tokio::test]
async fn a_cut_to_a_checkpoint_drops_a_torn_line_after_it() {
    let dir = written("truncate-torn", 2).await;
    let entries = log_entries(&dir);
    let checkpoint = crate::test_support::final_checkpoint(&entries).cloned().expect("the stop ends at a checkpoint");
    let mut file = std::fs::OpenOptions::new().append(true).open(newest(&dir)).unwrap();
    file.write_all(br#"{"entry":"mac","tag":"5fc2"#).unwrap();
    drop(file);
    crate::log::truncate_to_checkpoint(&dir, checkpoint.seq, &checkpoint.root).unwrap();
    assert_eq!(crate::test_support::final_checkpoint(&log_entries(&dir)), Some(&checkpoint));
}

/// A `signer` line the host put in the log right before a command, which moves no later offset or seal link, is no line
/// the enclave wrote: the MAC after it binds every line since the MAC before it, so the walk cuts back past it.
#[tokio::test]
async fn a_signer_line_put_before_a_command_is_cut() {
    let dir = written("frontier-planted-signer", 6).await;
    let planted = LogEntry::Signer(SignerKey::of(AccountId([0x5a; 20]), EnclaveKey::generate().pq_public_key()));
    let line = serde_json::to_vec(&planted).unwrap();
    // Before the last command of the newest segment that holds one after its first line: the inserted line ends the
    // seq group before it.
    let edited = list_segments(&dir).unwrap().iter().rev().any(|(_, path)| {
        let mut lines = lines_of(path);
        let at = lines.iter().rposition(|line| matches!(entry_of(line), Some(LogEntry::Command(_))));
        let Some(at) = at.filter(|at| *at > 0) else { return false };
        lines.insert(at, [line.as_slice(), b"\n"].concat());
        std::fs::write(path, lines.concat()).unwrap();
        true
    });
    assert!(edited, "a segment with a command after its first line");
    let cut = with_own(|own| recover_tail(&dir, own, &Anchors::default())).unwrap();
    assert!(cut.is_some(), "the walk cuts back past the planted line");
    assert!(!raw_entries(&dir).contains(&planted), "the planted line is gone");
}

/// A `mac` line the host replaced with a later MAC's line, which leaves that later MAC verifying at its own offset over
/// its seal link, is no line the enclave wrote there: the later MAC binds the lines since the MAC before it, that
/// MAC's line included, so the walk cuts back past the replaced line.
#[tokio::test]
async fn a_mac_line_swapped_for_a_later_one_is_cut() {
    let dir = written("frontier-swapped-mac", 6).await;
    let mut swapped = None;
    edit_newest(&dir, |lines| {
        let macs: Vec<usize> =
            (0..lines.len()).filter(|n| matches!(entry_of(&lines[*n]), Some(LogEntry::Mac(_)))).collect();
        let [.., earlier, later] = macs[..] else { panic!("two MACs in the newest segment") };
        swapped = entry_of(&lines[later]);
        lines[earlier] = lines[later].clone();
    });
    let swapped = swapped.expect("the later MAC");
    let cut = with_own(|own| recover_tail(&dir, own, &Anchors::default())).unwrap();
    assert!(cut.is_some(), "the walk cuts back past the replaced line");
    let copies = raw_entries(&dir).into_iter().filter(|entry| *entry == swapped).count();
    assert!(copies <= 1, "the replaced line is gone");
}

/// A line the host put after one of the enclave's MACs, followed by a copy of that MAC's line, leaves the next MAC
/// binding the lines from the copy on, which hold the same bytes as from the MAC it copies: the copy, in a run of the
/// enclave's writes and no MAC of its own at its offset, ends the walk, which cuts back past both.
#[tokio::test]
async fn a_line_planted_behind_a_copy_of_the_mac_before_it_is_cut() {
    let dir = written("frontier-copied-mac", 6).await;
    let planted = LogEntry::Signer(SignerKey::of(AccountId([0x5b; 20]), EnclaveKey::generate().pq_public_key()));
    let line = [serde_json::to_vec(&planted).unwrap(), b"\n".to_vec()].concat();
    // After a MAC that a command follows, so the next MAC's offset and seal link stay as they were.
    let edited = list_segments(&dir).unwrap().iter().rev().any(|(_, path)| {
        let mut lines = lines_of(path);
        let at = (0..lines.len().saturating_sub(1)).rev().find(|at| {
            matches!(entry_of(&lines[*at]), Some(LogEntry::Mac(_)))
                && matches!(entry_of(&lines[at + 1]), Some(LogEntry::Command(_)))
        });
        let Some(at) = at else { return false };
        let copy = lines[at].clone();
        lines.splice(at + 1..at + 1, [line.clone(), copy]);
        std::fs::write(path, lines.concat()).unwrap();
        true
    });
    assert!(edited, "a MAC a command follows");
    let cut = with_own(|own| recover_tail(&dir, own, &Anchors::default())).unwrap();
    assert!(cut.is_some(), "the walk cuts back past the copied MAC");
    assert!(!raw_entries(&dir).contains(&planted), "the planted line is gone");
}

/// A line the host put before one of the enclave's seals, every MAC after it taken away, is bound by no MAC: the seal
/// binds the commands before it, not the lines since the MAC before it, so the walk stands at no seal and cuts back to
/// that MAC, as it cuts a batch a crash left without its MAC.
#[tokio::test]
async fn a_line_planted_before_a_seal_whose_macs_the_host_took_away_is_cut() {
    let dir = scratch_dir("frontier-unmacced-seal");
    let node = TestSequencer::start_sealing_every_batch(&dir, 64);
    for _ in 0..6 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    let planted = LogEntry::Signer(SignerKey::of(AccountId([0x5c; 20]), EnclaveKey::generate().pq_public_key()));
    let line = [serde_json::to_vec(&planted).unwrap(), b"\n".to_vec()].concat();
    // Before the last command of the newest segment that holds one after its first line, every MAC after it gone.
    let segments = list_segments(&dir).unwrap();
    let planted_in = segments.iter().rposition(|(_, path)| {
        let lines = lines_of(path);
        lines.iter().rposition(|line| matches!(entry_of(line), Some(LogEntry::Command(_)))).is_some_and(|at| at > 0)
    });
    let planted_in = planted_in.expect("a segment with a command after its first line");
    for (index, (_, path)) in segments.iter().enumerate().skip(planted_in) {
        let mut lines = lines_of(path);
        let from = match index == planted_in {
            true => {
                let at = lines.iter().rposition(|line| matches!(entry_of(line), Some(LogEntry::Command(_)))).unwrap();
                lines.insert(at, line.clone());
                at
            }
            false => 0,
        };
        let kept: Vec<Vec<u8>> =
            lines.drain(from..).filter(|line| !matches!(entry_of(line), Some(LogEntry::Mac(_)))).collect();
        lines.extend(kept);
        std::fs::write(path, lines.concat()).unwrap();
    }
    let entries = raw_entries(&dir);
    let after = entries.iter().position(|entry| *entry == planted).unwrap();
    assert!(entries[after..].iter().any(|entry| matches!(entry, LogEntry::Pq(_))), "a seal after the planted line");
    let cut = with_own(|own| recover_tail(&dir, own, &Anchors::default())).unwrap();
    assert!(cut.is_some(), "the walk cuts back to the MAC before the planted line");
    assert!(!raw_entries(&dir).contains(&planted), "the planted line is gone");
    assert!(matches!(log_entries(&dir).last(), Some(LogEntry::Mac(_))), "the log ends on the enclave's MAC");
}

/// A checkpoint an anchor names that no MAC of the enclave's follows, the MACs after it taken away, is no tail to cut:
/// the start changes nothing and fails closed.
#[tokio::test]
async fn an_anchored_checkpoint_whose_mac_the_host_took_away_fails_closed() {
    let dir = written("frontier-anchored-unmacced", 3).await;
    let checkpoint = crate::test_support::final_checkpoint(&log_entries(&dir)).cloned().expect("a final checkpoint");
    let edited = list_segments(&dir).unwrap().iter().rev().any(|(_, path)| {
        let mut lines = lines_of(path);
        let anchored =
            |line: &Vec<u8>| matches!(entry_of(line), Some(LogEntry::Checkpoint(held)) if held == checkpoint);
        let Some(at) = lines.iter().position(anchored) else { return false };
        let kept: Vec<Vec<u8>> =
            lines.drain(at..).filter(|line| !matches!(entry_of(line), Some(LogEntry::Mac(_)))).collect();
        lines.extend(kept);
        std::fs::write(path, lines.concat()).unwrap();
        true
    });
    assert!(edited, "the checkpoint in a segment");
    let before = std::fs::read(newest(&dir)).unwrap();
    let checkpoints = vec![(checkpoint.seq, checkpoint.root.parse().unwrap())];
    let anchors = Anchors { checkpoints, named: Some(checkpoint.seq), ..Anchors::default() };
    let refused = with_own(|own| recover_tail(&dir, own, &anchors)).unwrap_err();
    assert!(refused.downcast::<TailUnauthenticated>().is_ok(), "an anchored checkpoint past the frontier");
    assert_eq!(std::fs::read(newest(&dir)).unwrap(), before, "nothing changed");
}

/// A checkpoint the enclave wrote that the host put another key's name on, its signature made again under that key,
/// ends no run of the enclave's writes: the MAC after it, which binds the renamed line, does not verify, so the walk
/// stops there and cuts back past it, though the enclave's next MAC, over the lines from that MAC's line, verifies.
#[tokio::test]
async fn a_checkpoint_the_host_put_another_signers_name_on_is_cut() {
    let dir = written("frontier-renamed-checkpoint", 9).await;
    let entries = log_entries(&dir);
    // The last checkpoint a command of the enclave's follows, so a MAC of its own verifies after the renamed line.
    let renamed = (0..entries.len()).rev().find_map(|at| match &entries[at] {
        LogEntry::Checkpoint(checkpoint) if entries[at..].iter().any(|entry| matches!(entry, LogEntry::Command(_))) => {
            Some(checkpoint.clone())
        }
        _ => None,
    });
    let renamed = renamed.expect("a checkpoint a command follows");
    let other = EnclaveKey::generate();
    let forged = crate::test_support::resign_checkpoint(&dir, renamed.seq, &other, None);
    assert_ne!(forged.signer, renamed.signer, "the checkpoint names another signer");
    let cut = with_own(|own| recover_tail(&dir, own, &Anchors::default())).unwrap();
    assert!(cut.is_some(), "the walk cuts back past the renamed checkpoint");
    assert!(!raw_entries(&dir).contains(&LogEntry::Checkpoint(forged)), "the renamed checkpoint is gone");
}

/// A new key's first start on a takeover's copy, which holds no MAC or seal of its own, keeps the outgoing key's MAC
/// right after the vault's checkpoint: the takeover cut the copy back to that checkpoint and kept it, as every follower's
/// copy of the outgoing operator's log holds it. What follows that MAC, which the vault never accepted, is still cut.
#[tokio::test]
async fn a_new_keys_first_start_keeps_the_outgoing_keys_mac_after_the_vaults_checkpoint() {
    let dir = written("frontier-takeover", 9).await;
    let checkpoints: Vec<Checkpoint> = log_entries(&dir)
        .into_iter()
        .filter_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
            _ => None,
        })
        .collect();
    let [.., vault, last] = &checkpoints[..] else { panic!("two checkpoints") };
    assert!(matches!(log_entries(&dir).last(), Some(LogEntry::Mac(_))), "the outgoing key's MAC ends the copy");
    let new = EnclaveKey::generate();
    let journal = new.journal_mac_key();
    let own = Own { key: &journal, signer: AccountId(new.address()), pq: new.pq_public_key(), domain: domain() };
    let anchored = |checkpoint: &Checkpoint| Anchors {
        checkpoints: vec![(checkpoint.seq, checkpoint.root.parse().unwrap())],
        named: Some(checkpoint.seq),
        ..Anchors::default()
    };
    // The vault holds the outgoing key's last checkpoint: the MAC after it stays.
    let before = std::fs::read(newest(&dir)).unwrap();
    assert_eq!(recover_tail(&dir, &own, &anchored(last)).unwrap(), None, "the MAC after the vault's checkpoint stands");
    assert_eq!(std::fs::read(newest(&dir)).unwrap(), before, "nothing was cut");
    // The vault holds an earlier one: the cut keeps the MAC after it and drops what follows.
    let cut = recover_tail(&dir, &own, &anchored(vault)).unwrap().expect("a cut");
    assert!(cut.through.seq >= last.seq, "the checkpoint the vault never accepted is cut");
    let entries = log_entries(&dir);
    let at = entries.iter().position(|entry| *entry == LogEntry::Checkpoint(vault.clone())).expect("the vault's");
    assert!(matches!(entries.last(), Some(LogEntry::Mac(_))), "the log ends on the outgoing key's MAC");
    assert_eq!(entries.len(), at + 2, "the MAC right after the vault's checkpoint ends the log");
}

/// The entry `line` holds, if it holds one.
fn entry_of(line: &[u8]) -> Option<LogEntry> {
    serde_json::from_slice(line).ok()
}

/// Rewrites the newest segment of the log in `dir`, its lines, breaks included, edited by `edit`, as a host does to a
/// segment no listing names yet.
fn edit_newest(dir: &Path, edit: impl FnOnce(&mut Vec<Vec<u8>>)) {
    let path = newest(dir);
    let mut lines = lines_of(&path);
    edit(&mut lines);
    std::fs::write(&path, lines.concat()).unwrap();
}

/// The lines of the segment at `path`, breaks included.
fn lines_of(path: &Path) -> Vec<Vec<u8>> {
    std::fs::read(path).unwrap().split_inclusive(|byte| *byte == b'\n').map(<[u8]>::to_vec).collect()
}

/// Every entry in the segments of the log in `dir`, read from their bytes with no listing checked.
fn raw_entries(dir: &Path) -> Vec<LogEntry> {
    let lines: Vec<Vec<u8>> = list_segments(dir)
        .unwrap()
        .iter()
        .flat_map(|(_, path)| std::fs::read(path).unwrap())
        .collect::<Vec<u8>>()
        .split_inclusive(|byte| *byte == b'\n')
        .map(<[u8]>::to_vec)
        .collect();
    lines.iter().filter_map(|line| entry_of(line)).collect()
}
