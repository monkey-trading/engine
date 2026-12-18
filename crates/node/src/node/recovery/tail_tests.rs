//! A start's hold on its log's tail, as the start wires it (`recover_tail`, `authenticate_read`): a tail the enclave did
//! not write is cut while no anchor names it, and refused, changing nothing, once one does; a tail the host writes
//! after the cut is refused by the replay that reads it, as is a line the host put among the enclave's writes before
//! the segments the walk reads; and commands forged ahead of a genuine seal are refused.

use std::path::Path;
use std::sync::Arc;

use engine_core::command::Command;
use engine_core::eip712::B256;

use crate::config::NodeConfig;
use crate::log::journal::frontier::{EndUnauthenticated, TailUnauthenticated};
use crate::log::{CheckpointParent, LogEntry};
use crate::node::tests::read_log_and_history_observe;
use crate::tee::EnclaveKey;
use crate::tee::keys::{Head, KeySet};
use crate::tee::sealing::{KeyStore, MockSealer};
use crate::test_support::{
    TestSequencer, capture_alerts, dev_config, final_checkpoint, forge_command, log_entries, scratch_dir,
};

/// A node config whose log and history index are under a scratch directory named `name`.
fn config(name: &str) -> NodeConfig {
    let root = scratch_dir(name);
    let mut cfg = dev_config();
    cfg.node.log_dir = root.join("log");
    cfg.history.dir = root.join("history");
    cfg
}

/// The last command's seq the log in `dir` holds.
fn last_command(dir: &Path) -> u64 {
    let entries = log_entries(dir);
    let last = entries.iter().rev().find_map(|entry| match entry {
        LogEntry::Command(command) => Some(command.sequenced.seq),
        _ => None,
    });
    last.expect("a command")
}

/// Every byte of the log's files in `dir`, by name.
fn bytes(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|file| file.unwrap())
        .map(|file| (file.file_name().to_string_lossy().into_owned(), std::fs::read(file.path()).unwrap()))
        .collect();
    files.sort();
    files
}

/// Writes `ticks` ticks after the genesis into `cfg`'s log.
async fn written(cfg: &NodeConfig, ticks: usize) {
    let node = TestSequencer::start(&cfg.node.log_dir, 1024);
    for _ in 0..ticks {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
}

#[tokio::test]
async fn a_start_refuses_a_forged_tail_an_anchor_names_and_cuts_one_none_does() {
    let cfg = config("recovery-tail-anchored");
    written(&cfg, 4).await;
    let last = last_command(&cfg.node.log_dir);
    let forged = forge_command(&cfg.node.log_dir);
    // The vault's checkpoint at the forged seq names it: the start changes nothing and pages.
    let before = bytes(&cfg.node.log_dir);
    let (_guard, mut alerts) = capture_alerts();
    let parent = CheckpointParent { has_checkpoint: true, seq: forged, root: B256::repeat_byte(1) };
    let refused = read_log_and_history_observe(&cfg, Some(parent), |_| {}).await.err().expect("a named tail refused");
    assert!(refused.downcast_ref::<TailUnauthenticated>().is_some(), "{refused:#}");
    let page = alerts.try_recv().expect("the refusal pages");
    assert_eq!(page.get("alert").map(String::as_str), Some("log_tail_unauthenticated"));
    assert_eq!(bytes(&cfg.node.log_dir), before, "the refused start changed the log");
    // With no anchor naming it, the start cuts it and replays to the last command the enclave wrote.
    let (log, _) = read_log_and_history_observe(&cfg, None, |_| {}).await.expect("the start cuts the forged tail");
    assert_eq!(log.replayed.engine.last_seq(), Some(last));
    assert_eq!(last_command(&cfg.node.log_dir), last, "the forged command was not cut");
}

#[tokio::test]
async fn a_tail_the_host_writes_after_the_cut_is_refused_by_the_replay_that_reads_it() {
    // More entries than the replay's read runs ahead of it, so a line appended at its first entry is one it reads.
    let cfg = config("recovery-tail-raced");
    written(&cfg, 800).await;
    let last = last_command(&cfg.node.log_dir);
    let (_guard, mut alerts) = capture_alerts();
    let mut forged = None;
    let dir = cfg.node.log_dir.clone();
    let observe = |_: &LogEntry| {
        if forged.is_none() {
            forged = Some(forge_command(&dir));
        }
    };
    let refused = read_log_and_history_observe(&cfg, None, observe).await.err().expect("a raced tail refused");
    assert!(refused.downcast_ref::<EndUnauthenticated>().is_some(), "{refused:#}");
    let page = alerts.try_recv().expect("the refusal pages");
    assert_eq!(page.get("alert").map(String::as_str), Some("log_tail_unauthenticated"));
    // The next start cuts what the host wrote.
    let (log, _) = read_log_and_history_observe(&cfg, None, |_| {}).await.expect("the next start cuts it");
    assert_eq!(log.replayed.engine.last_seq(), Some(last));
}

#[tokio::test]
async fn commands_forged_ahead_of_a_genuine_seal_are_refused() {
    let cfg = config("recovery-tail-ahead-of-seal");
    let node = TestSequencer::start_sealing_every_batch(&cfg.node.log_dir, 1024);
    for _ in 0..6 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    let entries = log_entries(&cfg.node.log_dir);
    // The last seal that follows the command it names with no command between.
    let (at, seq) = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| match entry {
            LogEntry::Pq(seal) => Some((index, seal.seq)),
            _ => None,
        })
        .rfind(|(index, seq)| {
            let before = entries[..*index].iter().rev().find_map(|entry| match entry {
                LogEntry::Command(command) => Some(command.sequenced.seq),
                _ => None,
            });
            before == Some(*seq)
        })
        .expect("a clean seal");
    let command = entries[..at].iter().rposition(|entry| matches!(entry, LogEntry::Command(_))).unwrap();
    let link = crate::sequencer::replay(&entries[..command]).unwrap().origin.link;
    // The host rewrites the command the genuine seal names, forging its ECDSA seal over the link it now chains to,
    // and drops everything after the seal's seq.
    let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: engine_core::types::AccountId([0; 20]) };
    crate::test_support::rewrite_command(&cfg.node.log_dir, seq, |command| {
        command.sequenced.ts += 1;
        let forged = crate::log::command_seal::command_link(link, command).unwrap();
        command.seal = Some(EnclaveKey::test_key().seal_command(domain, forged));
    });
    crate::log::truncate::truncate_after_command(&cfg.node.log_dir, seq).unwrap();
    // A forger that could make the journal's MACs, as only the enclave can: the MACs would cut the rewritten command
    // before the replay reads it, which binds the command's bytes as the seal does not.
    crate::test_support::end_with_mac(&cfg.node.log_dir);
    let refused = read_log_and_history_observe(&cfg, None, |_| {}).await.err().expect("the forged command refused");
    assert!(format!("{refused:#}").contains(&format!("the pq seal of seq {seq}")), "{refused:#}");
}

/// A `signer` line the host put among the enclave's writes in a segment before those the start's walk reads, which a
/// replay would take as the key of a signer it holds no identity for, is refused by the replay that reads it: the MAC
/// after it, in a run of the enclave's writes, does not verify over the lines before it.
#[tokio::test]
async fn a_line_planted_before_the_walks_segments_is_refused_by_the_replay() {
    let cfg = config("recovery-tail-planted");
    written(&cfg, 40).await;
    let segments = crate::log::list_segments(&cfg.node.log_dir).unwrap();
    let planted =
        crate::log::SignerKey::of(engine_core::types::AccountId([0x5d; 20]), EnclaveKey::generate().pq_public_key());
    let segment = crate::test_support::plant_signer_entry(&cfg.node.log_dir, &planted);
    let newest = segments.iter().rev().take(crate::log::journal::frontier::SEGMENTS).map(|(seq, _)| *seq).min();
    assert!(newest.is_some_and(|newest| segment < newest), "planted before the walk's segments");
    let (_guard, mut alerts) = capture_alerts();
    let refused = read_log_and_history_observe(&cfg, None, |_| {}).await.err().expect("the planted line refused");
    let ended = refused.downcast_ref::<EndUnauthenticated>().unwrap_or_else(|| panic!("{refused:#}"));
    assert!(ended.to_string().contains("does not verify"), "{ended}");
    let page = alerts.try_recv().expect("the refusal pages");
    assert_eq!(page.get("alert").map(String::as_str), Some("log_tail_unauthenticated"));
}

/// A tail the host puts back after the cut, ending on one of the enclave's seals that no MAC of its own follows, with a
/// line of the host's before that seal, is refused by the replay that reads it: a seal binds the commands before it,
/// not the lines since the MAC before it, so a read that ends on one does not stand; and the next start cuts it.
#[tokio::test]
async fn a_tail_put_back_after_the_cut_ending_on_a_seal_is_refused() {
    let cfg = config("recovery-tail-seal-end");
    let node = TestSequencer::start_sealing_every_batch(&cfg.node.log_dir, 1024);
    for _ in 0..800 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    // The newest segment through its last seal, as a crash before the MAC after it leaves it, with a line of the host's
    // before that seal.
    let newest = crate::log::list_segments(&cfg.node.log_dir).unwrap().pop().expect("a segment").1;
    let bytes = std::fs::read(&newest).unwrap();
    let mut lines: Vec<&[u8]> = bytes.split_inclusive(|byte| *byte == b'\n').collect();
    let entry = |line: &[u8]| serde_json::from_slice::<LogEntry>(line).ok();
    assert!(matches!(lines.pop().and_then(entry), Some(LogEntry::Mac(_))), "the log ends on the batch's MAC");
    let seal = lines.iter().rposition(|line| matches!(entry(line), Some(LogEntry::Pq(_)))).expect("the batch's seal");
    let command = lines.iter().rposition(|line| matches!(entry(line), Some(LogEntry::Command(_)))).unwrap();
    assert!(command < seal, "the seal follows the batch's last command");
    let last = match entry(lines[command]) {
        Some(LogEntry::Command(command)) => command.sequenced.seq,
        _ => unreachable!("a command"),
    };
    let planted =
        crate::log::SignerKey::of(engine_core::types::AccountId([0x5f; 20]), EnclaveKey::generate().pq_public_key());
    let planted = [serde_json::to_vec(&LogEntry::Signer(planted)).unwrap(), b"\n".to_vec()].concat();
    lines.truncate(seal + 1);
    lines.insert(seal, &planted);
    let put_back = lines.concat();
    let (_guard, mut alerts) = capture_alerts();
    // After the start's walk, as the replay reads its first entry.
    let mut written = false;
    let observe = |_: &LogEntry| {
        if !written {
            std::fs::write(&newest, &put_back).unwrap();
            written = true;
        }
    };
    let refused = read_log_and_history_observe(&cfg, None, observe).await.err().expect("a tail ending on a seal");
    let ended = refused.downcast_ref::<EndUnauthenticated>().unwrap_or_else(|| panic!("{refused:#}"));
    assert!(ended.to_string().contains(&format!("a pq seal of seq {last}")), "{ended}");
    let page = alerts.try_recv().expect("the refusal pages");
    assert_eq!(page.get("alert").map(String::as_str), Some("log_tail_unauthenticated"));
    // The next start cuts the batch the MAC before it does not bind.
    let (log, _) = read_log_and_history_observe(&cfg, None, |_| {}).await.expect("the next start cuts it");
    assert!(log.replayed.engine.last_seq() < Some(last), "the batch ending on the seal is cut");
}

/// A member that takes the turn's keys and restarts on its own copy, which its follower's writer wrote entry by entry
/// as the stream gave them and cut into segments of its own, verifies the previous holder's MACs, made under the same
/// journal key, over the copy's bytes: the start passes on a copy that holds the holder's lines byte for byte, and
/// refuses one that spells a line of the holder's otherwise, one byte apart.
#[tokio::test]
async fn a_member_restarted_on_its_copy_verifies_the_previous_holders_macs_over_its_bytes() {
    let holder = config("recovery-tail-holder");
    let node = TestSequencer::start_sealing_every_batch(&holder.node.log_dir, 1024);
    for _ in 0..40 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    let member = config("recovery-tail-member");
    let (manifest, _) = tokio::sync::watch::channel(crate::log::Manifest::default());
    let read = crate::log::SegmentedLog::open(&member.node.log_dir, |_| Ok(())).unwrap();
    let mut copy = read.into_writer(3, manifest).unwrap();
    for entry in log_entries(&holder.node.log_dir) {
        copy.append(&entry).unwrap();
    }
    copy.sync().unwrap();
    drop(copy);
    let (log, _) = read_log_and_history_observe(&member, None, |_| {}).await.expect("the byte-for-byte copy starts");
    assert_eq!(log.replayed.engine.last_seq(), Some(last_command(&holder.node.log_dir)));
    crate::test_support::respell_first_seal(&member.node.log_dir);
    let (_guard, mut alerts) = capture_alerts();
    let refused = read_log_and_history_observe(&member, None, |_| {}).await.err().expect("a copy one byte apart");
    let ended = refused.downcast_ref::<EndUnauthenticated>().unwrap_or_else(|| panic!("{refused:#}"));
    assert!(ended.to_string().contains("does not verify"), "{ended}");
    let page = alerts.try_recv().expect("the refusal pages");
    assert_eq!(page.get("alert").map(String::as_str), Some("log_tail_unauthenticated"));
}

/// A new key's first start on a takeover's copy, which holds no MAC or seal of its own, keeps the outgoing key's MAC
/// right after the vault's checkpoint, which the takeover's cut to that checkpoint keeps (`cut_to_finalized_anchor`) and
/// every follower's copy holds: the start's walk keeps it and its replay's read ends on it; the new key's first entry
/// after it is a command, as every start's is.
#[tokio::test]
async fn a_new_keys_first_start_keeps_the_outgoing_keys_mac_after_the_vaults_checkpoint() {
    let cfg = config("recovery-tail-takeover");
    written(&cfg, 9).await;
    let dir = &cfg.node.log_dir;
    let checkpoints: Vec<crate::log::Checkpoint> = log_entries(dir)
        .into_iter()
        .filter_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
            _ => None,
        })
        .collect();
    let [.., vault, _] = &checkpoints[..] else { panic!("two checkpoints") };
    // The takeover's cut to the vault's checkpoint, which keeps the MAC right after it.
    crate::log::truncate_to_checkpoint(dir, vault.seq, &vault.root).unwrap();
    let before = log_entries(dir);
    assert!(matches!(before.last(), Some(LogEntry::Mac(_))), "the outgoing key's MAC ends the copy");
    let outgoing = engine_core::types::AccountId(EnclaveKey::test_key().address());
    let new = std::sync::Arc::new(EnclaveKey::generate());
    let accepted = checkpoints.iter().take_while(|checkpoint| checkpoint.seq <= vault.seq);
    let accepted = accepted.map(|checkpoint| crate::checkpoints::AcceptedCheckpoint {
        seq: checkpoint.seq,
        root: checkpoint.root.clone(),
        signer: outgoing,
        signer_epoch: 1,
    });
    let history = crate::checkpoints::SignerHistory {
        checkpoints: accepted.collect(),
        epochs: [(1, outgoing), (2, engine_core::types::AccountId(new.address()))].into(),
        own_pq: Some(new.pq_public_key().clone()),
        own_journal: None,
    };
    let parent = CheckpointParent { has_checkpoint: true, seq: vault.seq, root: vault.root.parse().unwrap() };
    let log = crate::node::tests::read_log_under(&cfg, &new, Some(parent), history)
        .await
        .unwrap_or_else(|e| panic!("the takeover's copy stands: {e:#}"));
    assert_eq!(log_entries(dir), before, "the start kept the outgoing key's MAC");
    let node = TestSequencer::promoted(dir, log, new.clone(), parent);
    for _ in 0..4 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    let after = log_entries(dir);
    assert_eq!(after[..before.len()], before[..], "the new key wrote after the copy");
    assert!(matches!(after[before.len()], LogEntry::Command(_)), "the new key's first entry is a command");
    crate::test_support::assert_checkpoints_follow_their_signers_commands(&after);
}

/// A successor that took a log from a release before the journal, and restarts once its first start has checked the log
/// against the predecessor's final checkpoint but before a MAC of its own covers its first command, recovers that log as
/// a start does (`recover`): the handed checkpoint still anchors the tail, so the command no MAC covers is cut back to
/// it, until a checkpoint of the successor's own follows it.
#[tokio::test(flavor = "multi_thread")]
async fn a_successor_restarted_before_its_first_mac_recovers_the_log_it_took() {
    let cfg = config("recovery-tail-handed");
    let node = TestSequencer::start_before_journal(&cfg.node.log_dir, 1024);
    for _ in 0..3 {
        node.submit(Command::Tick).await;
    }
    let (reply, stopped) = tokio::sync::oneshot::channel();
    node.tx.send(crate::sequencer::Request::FinalCheckpoint(reply)).await.unwrap();
    stopped.await.unwrap().unwrap();
    node.stop().await;
    let handed =
        final_checkpoint(&log_entries(&cfg.node.log_dir)).cloned().expect("the predecessor's final checkpoint");
    let mut keys = KeySet::for_key(&EnclaveKey::test_key()).unwrap();
    keys.predecessor_head = Some(Head { seq: handed.seq, root: handed.root.clone() });
    let sealer = MockSealer { launch_digest: [0x11; 48] };
    let store = KeyStore::create(&scratch_dir("recovery-tail-handed-keys"), &sealer, [0xc1; 32], 1, keys).unwrap();
    let (key, operator) = (Arc::new(EnclaveKey::test_key()), engine_core::types::AccountId([0; 20]));
    let marks = crate::node::marks::startup(&cfg, key.marks_key(), false, &Default::default()).unwrap();
    let metrics = crate::metrics::Metrics::new();

    // The first start reads the log the keys came with and checks it against their checkpoint.
    let first = super::recover(&cfg, (&key, Some(&store)), None, &marks, None, &metrics).await;
    let first = first.unwrap_or_else(|e| panic!("the first start reads the log: {e:#}"));
    crate::node::log_check::after_handover(Some(&store), operator, &first.log, None).unwrap();
    assert_eq!(store.keys().predecessor_head, None, "the first start checked the log against the checkpoint");
    // Its first command is written, and the enclave restarts before the MAC that ends its batch.
    let unmacced = forge_command(&cfg.node.log_dir);
    assert!(unmacced > handed.seq, "the command follows the handed checkpoint");
    let again = super::recover(&cfg, (&key, Some(&store)), None, &marks, None, &metrics).await;
    let again = again.unwrap_or_else(|e| panic!("the restart reads the log: {e:#}"));
    assert_eq!(again.log.replayed.engine.last_seq(), Some(handed.seq), "the command no MAC covers was not cut");
    assert_eq!(last_command(&cfg.node.log_dir), handed.seq, "the log does not end at the handed checkpoint");
    crate::node::log_check::after_handover(Some(&store), operator, &again.log, None).unwrap();
    let kept = store.keys().handed_checkpoint.map(|head| head.seq);
    assert_eq!(
        kept,
        Some(handed.seq),
        "the handed checkpoint was forgotten before a checkpoint of the successor's own"
    );
}
