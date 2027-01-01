use engine_core::command::{Command, Sequenced};

use super::*;
use crate::log::{CommandEntry, Manifest};
use crate::test_support::{TestSequencer, dev_config, log_entries, scratch_dir};

const OURS: AccountId = AccountId([0x11; 20]);
const OUTGOING: AccountId = AccountId([0x22; 20]);
const UNREADABLE: AccountId = AccountId([0x33; 20]);

/// A takeover start finishes a cut its marker names before it reads the log, even when what the crash
/// left opens, and removes the marker: none is left to cut the log again once it grows.
#[tokio::test]
async fn a_takeover_start_finishes_a_marked_cut_before_it_reads_the_log() {
    let dir = scratch_dir("takeover-start-marker");
    let node = TestSequencer::start(&dir, 1024);
    for _ in 0..6 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    let first = log_entries(&dir)
        .into_iter()
        .find_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
            _ => None,
        })
        .expect("the log holds a checkpoint");
    let key = Arc::new(EnclaveKey::test_key());
    let marker =
        crate::checkpoints::Takeover { seq: first.seq, root: first.root.clone(), signer: AccountId(key.address()) };
    std::fs::write(dir.join("takeover.json"), serde_json::to_vec(&marker).unwrap()).unwrap();
    let mut cfg = dev_config();
    (cfg.node.log_dir, cfg.tee.sealing) = (dir.clone(), None);
    // Whatever the chain answers, the cut is finished first.
    let _ = cut_to_finalized_anchor(&cfg, &key).await;
    assert!(!dir.join("takeover.json").exists(), "the marker outlived its cut");
    assert!(
        matches!(log_entries(&dir).last(), Some(LogEntry::Checkpoint(checkpoint)) if checkpoint.seq == first.seq),
        "the cut was not finished"
    );
}

/// The rollback an earlier cut kept beside the log is what a start's cut returns when it cuts nothing itself, so
/// the start records it.
#[tokio::test]
async fn a_start_that_cuts_nothing_returns_the_rollback_an_earlier_cut_kept() {
    let dir = log("takeover-kept", &[(1, OUTGOING, 1)]);
    let checkpoint_root = engine_core::eip712::B256::repeat_byte(1);
    let kept = engine_core::pre_open::Rollback { checkpoint_seq: 1, checkpoint_root, from_ms: 1, to_ms: 9 };
    crate::standby::mark_rollback(&dir, kept.clone()).unwrap();
    let mut cfg = dev_config();
    (cfg.node.log_dir, cfg.tee.sealing) = (dir.clone(), None);
    let key = Arc::new(EnclaveKey::test_key());
    assert_eq!(cut_to_finalized_anchor(&cfg, &key).await.unwrap(), Some(kept));
}

/// A vault that names `signer` and the checkpoint `anchor` as its finalized one.
struct Vault {
    signer: AccountId,
    anchor: (u64, String),
}

impl crate::checkpoints::CheckpointChain for Vault {
    async fn state(&self, _view: crate::checkpoints::View) -> anyhow::Result<crate::checkpoints::VaultState> {
        let zero = engine_core::Fixed::ZERO;
        Ok(crate::checkpoints::VaultState {
            height: 1,
            signer: self.signer,
            checkpoint: Some(self.anchor.clone()),
            balance: zero,
            deposits: 0,
            deposited: zero,
            distributions_paid: zero,
        })
    }

    async fn post(&self, _checkpoint: &Checkpoint) -> anyhow::Result<()> {
        anyhow::bail!("this vault takes no checkpoints")
    }
}

/// A takeover start whose vault names this key and an earlier checkpoint keeps the rollback beside the log before
/// it cuts, and returns it: the record names the checkpoint and the span the cut drops, and the log ends there.
#[tokio::test]
async fn a_cut_to_the_vaults_checkpoint_keeps_its_rollback_before_the_cut_and_returns_it() {
    let dir = log("takeover-wired", &[(1, OUTGOING, 1), (3, OUTGOING, 3)]);
    let vault = Vault { signer: OURS, anchor: (1, root(1)) };
    let returned = cut_against(&dir, OURS, &vault).await.unwrap();
    let expected = Rollback {
        checkpoint_seq: 1,
        checkpoint_root: engine_core::eip712::B256::repeat_byte(1),
        from_ms: 1,
        to_ms: 3,
    };
    assert_eq!(returned, Some(expected.clone()));
    assert_eq!(crate::standby::pending_rollback(&dir).unwrap(), Some(expected), "kept beside the log");
    assert!(!dir.join("takeover.json").exists(), "the cut ran to its end");
    assert!(
        matches!(log_entries(&dir).last(), Some(LogEntry::Checkpoint(checkpoint)) if checkpoint.seq == 1),
        "the log ends at the vault's checkpoint"
    );
    // A vault that names another signer cuts nothing and returns what was kept.
    let other = Vault { signer: OUTGOING, anchor: (1, root(1)) };
    assert_eq!(cut_against(&dir, OURS, &other).await.unwrap(), returned);
}

/// A rollback record that cannot be read or does not parse stops the start under Critical
/// `rollback_record_unreadable` rather than resuming with no window, whether the start cuts nothing or is about
/// to keep a new rollback over it.
#[tokio::test]
async fn an_unreadable_rollback_record_stops_the_start_under_a_critical_alert() {
    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    let dir = log("takeover-unreadable", &[(1, OURS, 1)]);
    std::fs::write(dir.join("rollback.json"), b"not json").unwrap();
    let vault = Vault { signer: OUTGOING, anchor: (1, root(1)) };
    let error = cut_against(&dir, OURS, &vault).await.unwrap_err();
    assert!(format!("{error:#}").contains("parsing the rollback record"), "{error:#}");
    assert_eq!(alerts.try_recv().expect("an alert")["alert"], "rollback_record_unreadable");

    let dir = log("takeover-unreadable-cut", &[(1, OUTGOING, 1), (3, OUTGOING, 3)]);
    std::fs::write(dir.join("rollback.json"), b"not json").unwrap();
    let vault = Vault { signer: OURS, anchor: (1, root(1)) };
    cut_against(&dir, OURS, &vault).await.unwrap_err();
    assert_eq!(alerts.try_recv().expect("an alert")["alert"], "rollback_record_unreadable");
    assert!(dir.join("rollback.json").exists(), "the damaged record is left for the operator");
}

/// A vault that names `signer` and holds no checkpoint, after a strike that retired signer epoch `struck`'s key if
/// it names one.
struct Bare {
    signer: AccountId,
    struck: Option<u64>,
}

impl crate::checkpoints::CheckpointChain for Bare {
    async fn state(&self, _view: crate::checkpoints::View) -> anyhow::Result<crate::checkpoints::VaultState> {
        let zero = engine_core::Fixed::ZERO;
        Ok(crate::checkpoints::VaultState {
            height: 1,
            signer: self.signer,
            checkpoint: None,
            balance: zero,
            deposits: 0,
            deposited: zero,
            distributions_paid: zero,
        })
    }

    async fn post(&self, _checkpoint: &Checkpoint) -> anyhow::Result<()> {
        anyhow::bail!("this vault takes no checkpoints")
    }

    async fn retired(&self) -> anyhow::Result<Option<crate::checkpoints::strikes::Retired>> {
        Ok(self.struck.map(|epoch| crate::checkpoints::strikes::Retired { epoch, signer: OUTGOING, current: OURS }))
    }
}

/// A vault deployed before strikes, holding no checkpoint: its read of the struck epoch reverts.
struct BeforeStrikes;

impl crate::checkpoints::CheckpointChain for BeforeStrikes {
    async fn state(&self, view: crate::checkpoints::View) -> anyhow::Result<crate::checkpoints::VaultState> {
        Bare { signer: OURS, struck: None }.state(view).await
    }

    async fn post(&self, _checkpoint: &Checkpoint) -> anyhow::Result<()> {
        anyhow::bail!("this vault takes no checkpoints")
    }

    async fn retired(&self) -> anyhow::Result<Option<crate::checkpoints::strikes::Retired>> {
        anyhow::bail!("server returned an error response: error code 3: execution reverted")
    }
}

/// A strike that retired a signer and left the vault no checkpoint refuses a log whose tip another key signed under
/// Critical `takeover_without_checkpoint`, cutting nothing; a vault with no checkpoint and no strike, as before its
/// first, keeps the log, an empty log starts, and so does a restart of a log this key signed the tip of.
#[tokio::test]
async fn a_strike_that_left_no_checkpoint_refuses_a_log_with_commands() {
    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    let dir = log("takeover-no-anchor", &[(1, OUTGOING, 1), (3, OUTGOING, 3)]);
    let before = log_entries(&dir).len();
    let struck = Bare { signer: OURS, struck: Some(1) };
    let error = cut_against(&dir, OURS, &struck).await.unwrap_err();
    assert!(format!("{error:#}").contains("holds no checkpoint after a strike of epoch 1"), "{error:#}");
    let alert = alerts.try_recv().expect("an alert");
    assert_eq!((alert["alert"].as_str(), alert["epoch"].as_str()), ("takeover_without_checkpoint", "1"));
    assert_eq!(log_entries(&dir).len(), before, "nothing is cut");
    assert_eq!(cut_against(&dir, OURS, &Bare { signer: OURS, struck: None }).await.unwrap(), None);
    let empty = scratch_dir("takeover-no-anchor-empty");
    assert_eq!(cut_against(&empty, OURS, &struck).await.unwrap(), None, "a fresh log starts");
    let restarted = log("takeover-no-anchor-ours", &[(1, OURS, 1)]);
    assert_eq!(cut_against(&restarted, OURS, &struck).await.unwrap(), None, "a restart of this key's fresh log");
    assert!(alerts.try_recv().is_err(), "none of them pages");
}

/// After a strike that left the vault no checkpoint, a start on an empty log drops the custody cursors the set-aside
/// log left, which name its commands; a start on a log that holds commands, or with no strike, keeps them.
#[tokio::test]
async fn a_fresh_log_after_such_a_strike_drops_the_set_aside_logs_cursors() {
    let host = scratch_dir("takeover-fresh-cursors");
    std::fs::create_dir_all(&host).unwrap();
    let (cursor, empty) = (host.join("custody.json"), host.join("log"));
    let write = || std::fs::write(&cursor, br#"{"log_seq": 12}"#).unwrap();
    write();
    fresh_after_strike(&empty, [cursor.as_path()], &Bare { signer: OURS, struck: None }).await.unwrap();
    assert!(cursor.exists(), "no strike, no drop");
    let struck = Bare { signer: OURS, struck: Some(1) };
    let held = log("takeover-fresh-held", &[(1, OURS, 1)]);
    fresh_after_strike(&held, [cursor.as_path()], &struck).await.unwrap();
    assert!(cursor.exists(), "a log that holds commands keeps its cursors");
    fresh_after_strike(&empty, [cursor.as_path()], &struck).await.unwrap();
    assert!(!cursor.exists(), "the set-aside log's cursor goes");
    write();
    fresh_after_strike(&empty, [cursor.as_path()], &BeforeStrikes).await.unwrap();
    assert!(cursor.exists(), "a vault deployed before strikes reads as no strike");
}

/// A log whose writer a crash stopped after it published its first segment and before it wrote a command there holds
/// no command: after such a strike it is not refused.
#[tokio::test]
async fn a_log_with_only_an_empty_segment_reads_as_empty() {
    let dir = scratch_dir("takeover-empty-segment");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(crate::log::segment_name(0)), b"").unwrap();
    assert_eq!(last_command(&dir).unwrap(), None);
    let struck = Bare { signer: OURS, struck: Some(1) };
    assert_eq!(cut_against(&dir, OURS, &struck).await.unwrap(), None, "nothing to refuse");
}

/// An ordinary restart, whose last checkpoint is its own key's, reads the log's newest segments
/// alone: a segment before them that no longer reads, which a whole read refuses, cuts nothing.
#[test]
fn an_ordinary_restart_is_decided_from_the_newest_segments() {
    let dir = log("takeover-ours", &[(1, OUTGOING, 1), (3, OURS, 3)]);
    damage_first_segment(&dir);
    assert!(SegmentedLog::open(&dir, |_| Ok(())).is_err(), "a whole read refuses the first segment");
    assert_eq!(cut_due(&dir, OURS, (1, root(1))).unwrap(), None);
}

/// A tail another key signed past the vault's checkpoint is cut back to it, a log that holds the
/// vault's checkpoint last is not, and a cut is decided on a read of every segment it could cut, which
/// refuses a log a segment of which no longer reads before anything is cut.
#[test]
fn a_cut_is_due_only_for_another_keys_tail_and_decided_on_a_read_of_what_it_cuts() {
    let dir = log("takeover-due", &[(1, OUTGOING, 1), (3, OUTGOING, 3)]);
    let due = cut_due(&dir, OURS, (1, root(1))).unwrap();
    assert_eq!(due.map(|to| (to.seq, to.root, to.signer)), Some((1, root(1), OURS)));
    assert_eq!(cut_due(&dir, OURS, (3, root(3))).unwrap(), None, "the log ends at the vault's checkpoint");
    damage_first_segment(&dir);
    cut_due(&dir, OURS, (1, root(1))).expect_err("a log that does not open is refused, so nothing is cut");
}

/// A cut is refused when any checkpoint the read it is decided on finds names a signer that is not an
/// address, not only the last.
#[test]
fn a_cut_is_refused_over_any_checkpoint_whose_signer_is_not_an_address() {
    let dir = log("takeover-signer", &[(1, OUTGOING, 1), (2, UNREADABLE, 2), (3, OUTGOING, 3)]);
    let newest = dir.join("00000000000000000002.jsonl");
    let text = std::fs::read_to_string(&newest).unwrap();
    assert!(!Manifest::load(&dir).unwrap().segments.iter().any(|listed| dir.join(&listed.file) == newest));
    std::fs::write(&newest, text.replace(&UNREADABLE.to_string(), "0xnot-an-address")).unwrap();
    cut_due(&dir, OURS, (1, root(1))).expect_err("an unreadable signer is refused, so nothing is cut");
}

/// A cut reads the log only from the segment holding the vault's checkpoint's command on: the segments
/// before it may be gone from this host, as when only the archive holds them, and one there that no longer
/// reads decides nothing.
#[test]
fn a_cut_reads_no_segment_before_the_vaults_checkpoint() {
    let dir = log("takeover-archived", &[(1, OUTGOING, 1), (3, OUTGOING, 3), (5, OUTGOING, 5)]);
    damage_first_segment(&dir);
    let due = cut_due(&dir, OURS, (3, root(3))).unwrap();
    assert_eq!(due.map(|to| (to.seq, to.root)), Some((3, root(3))));
    std::fs::remove_file(dir.join("00000000000000000000.jsonl")).unwrap();
    let due = cut_due(&dir, OURS, (3, root(3))).unwrap();
    assert_eq!(due.map(|to| (to.seq, to.root)), Some((3, root(3))), "the first segment is only in the archive");
}

/// A vault whose checkpoint the log holds as a rebuilt link, logged after later commands, is due a cut, which ends the
/// log at the link's command with the link after it, though that command ended a listed segment. The cut log is due no
/// cut, nor is it once this key's commands follow the link. Another key's commands after those are due a cut again.
#[tokio::test]
async fn a_cut_to_a_link_leaves_the_link_after_its_command_and_is_due_no_more() {
    let dir = log("takeover-link", &[(1, OUTGOING, 1), (5, OUTGOING, 5)]);
    let mut writer = open_writer(&dir);
    writer.append(&link(3, OUTGOING, 3)).unwrap();
    writer.flush().unwrap();
    drop(writer);
    let listed = |seq: u64| Manifest::load(&dir).unwrap().segments.iter().any(|listed| listed.first_seq == seq);
    assert!(listed(2), "the segment holding the link's command is listed");
    let vault = Vault { signer: OURS, anchor: (3, root(3)) };
    assert_eq!(cut_due(&dir, OURS, vault.anchor.clone()).unwrap().map(|to| to.seq), Some(3));
    let rollback = cut_against(&dir, OURS, &vault).await.unwrap().expect("the cut drops commands");
    assert_eq!((rollback.checkpoint_seq, rollback.from_ms, rollback.to_ms), (3, 3, 5));
    let entries = log_entries(&dir);
    assert!(matches!(&entries[..], [.., LogEntry::Command(command), LogEntry::Link(link)]
        if command.sequenced.seq == 3 && link.work.checkpoint.seq == 3));
    assert!(!listed(2), "the segment the link was appended to stands open");
    assert_eq!(cut_due(&dir, OURS, vault.anchor.clone()).unwrap(), None, "the cut log is the vault's");
    let append = |seqs: std::ops::Range<u64>, sealer: AccountId| {
        let mut writer = open_writer(&dir);
        for seq in seqs {
            writer.append(&sealed(seq, sealer)).unwrap();
        }
        writer.flush().unwrap();
    };
    append(4..8, OURS);
    assert_eq!(cut_due(&dir, OURS, vault.anchor.clone()).unwrap(), None, "this key's commands after the link stay");
    append(8..10, OUTGOING);
    assert_eq!(cut_due(&dir, OURS, vault.anchor).unwrap().map(|to| to.seq), Some(3), "another key's are cut");
}

/// A checkpoint entry between a link and its command, at the link's seq with another root, keeps the link from standing
/// as the vault's checkpoint: the cut is due, and a new key's walk takes no anchor there. One at the link's seq and
/// root, as a cut to the link keeps another key's, leaves the link standing: no cut is due, and the walk ends at the
/// link. With no checkpoint in the log at all, another key's commands after the vault's checkpoint are due a cut too.
#[test]
fn a_checkpoint_between_a_link_and_its_command_keeps_it_from_anchoring() {
    let linked = |label: &str, byte: u8| {
        let dir = log(label, &[(1, OUTGOING, 1), (3, AccountId([0x44; 20]), byte)]);
        let mut writer = open_writer(&dir);
        writer.append(&link(3, OUTGOING, 3)).unwrap();
        writer.flush().unwrap();
        dir
    };
    let key = EnclaveKey::generate();
    let journal = key.journal_mac_key();
    let domain = crate::log::CheckpointDomain { chain_id: 1, vault: AccountId([0; 20]) };
    let own = crate::log::journal::frontier::Own { key: &journal, signer: OURS, pq: key.pq_public_key(), domain };
    let checkpoints = vec![(3, root(3).parse().unwrap())];
    let anchors = crate::log::journal::frontier::Anchors { checkpoints, named: Some(3), ..Default::default() };

    let dir = linked("takeover-link-between", 9);
    assert_eq!(cut_due(&dir, OURS, (3, root(3))).unwrap().map(|to| to.seq), Some(3), "the link does not stand");
    let refused = crate::log::journal::frontier::recover_tail(&dir, &own, &anchors).unwrap_err();
    assert!(refused.is::<crate::log::journal::frontier::TailUnauthenticated>(), "{refused:#}");

    let beside = linked("takeover-link-beside", 3);
    assert_eq!(cut_due(&beside, OURS, (3, root(3))).unwrap(), None, "the link stands");
    assert_eq!(crate::log::journal::frontier::recover_tail(&beside, &own, &anchors).unwrap(), None, "nothing to cut");
    // The link's own signer's walk takes it as the anchor too, where no MAC after another key's checkpoint does.
    let signer = crate::log::journal::frontier::Own { signer: OUTGOING, ..own };
    assert_eq!(crate::log::journal::frontier::recover_tail(&beside, &signer, &anchors).unwrap(), None, "its signer's");
    assert!(matches!(log_entries(&beside).last(), Some(LogEntry::Link(_))), "the link stays");

    let bare = scratch_dir("takeover-no-checkpoint");
    let manifest = tokio::sync::watch::channel(Manifest::default()).0;
    let mut writer = SegmentedLog::open(&bare, |_| Ok(())).unwrap().into_writer(2, manifest).unwrap();
    for seq in 0..4 {
        writer.append(&sealed(seq, OUTGOING)).unwrap();
    }
    writer.flush().unwrap();
    drop(writer);
    assert_eq!(cut_due(&bare, OURS, (1, root(1))).unwrap().map(|to| to.seq), Some(1), "no checkpoint at all");
}

/// Another key's commands after the vault's checkpoint are cut with a rollback, though no checkpoint follows them, as
/// after a new key that never posted one fails and a third takes over. This key's own commands there are not.
#[tokio::test]
async fn another_keys_commands_after_the_vaults_checkpoint_are_due_a_cut() {
    let sealed_log = |label: &str, sealer: AccountId| {
        let dir = log(label, &[(1, OUTGOING, 1)]);
        let mut writer = open_writer(&dir);
        for seq in 2..4 {
            writer.append(&sealed(seq, sealer)).unwrap();
        }
        writer.flush().unwrap();
        dir
    };
    let ours = sealed_log("takeover-ours-after", OURS);
    assert_eq!(cut_due(&ours, OURS, (1, root(1))).unwrap(), None, "this key's commands stay");
    let theirs = sealed_log("takeover-theirs-after", OUTGOING);
    assert_eq!(cut_due(&theirs, OURS, (1, root(1))).unwrap().map(|to| to.seq), Some(1));
    let vault = Vault { signer: OURS, anchor: (1, root(1)) };
    let rollback = cut_against(&theirs, OURS, &vault).await.unwrap().expect("the cut drops commands");
    assert_eq!((rollback.checkpoint_seq, rollback.from_ms, rollback.to_ms), (1, 1, 3));
    assert!(matches!(log_entries(&theirs).last(), Some(LogEntry::Checkpoint(checkpoint)) if checkpoint.seq == 1));
}

/// The rollback a cut back to the vault's checkpoint makes names that checkpoint and the stamps from its command
/// to the last command the cut drops; a cut that drops no command makes none.
#[test]
fn a_cut_names_the_checkpoint_and_the_time_it_drops() {
    let dir = log("takeover-rollback", &[(1, OUTGOING, 1), (3, OUTGOING, 3)]);
    let to = Takeover { seq: 1, root: root(1), signer: OURS };
    let rollback = crate::standby::cut_rollback(&dir, &to).unwrap();
    let checkpoint_root = engine_core::eip712::B256::repeat_byte(1);
    assert_eq!(rollback, Some(Rollback { checkpoint_seq: 1, checkpoint_root, from_ms: 1, to_ms: 3 }));
    let to = Takeover { seq: 3, root: root(3), signer: OURS };
    assert_eq!(crate::standby::cut_rollback(&dir, &to).unwrap(), None, "nothing follows the checkpoint");
}

// ── Helpers ──

/// A log in a directory named for `label` of a command at each seq to the last checkpoint's, in
/// segments of two commands, with a checkpoint `(seq, signer, root)` after the command at each seq.
fn log(label: &str, checkpoints: &[(u64, AccountId, u8)]) -> std::path::PathBuf {
    let dir = scratch_dir(label);
    let manifest = tokio::sync::watch::channel(Manifest::default()).0;
    let mut writer = SegmentedLog::open(&dir, |_| Ok(())).unwrap().into_writer(2, manifest).unwrap();
    let last = checkpoints.last().map_or(0, |(seq, _, _)| *seq);
    for seq in 0..=last {
        let sequenced = Sequenced { seq, ts: i64::try_from(seq).unwrap(), cmd: Command::Tick };
        writer.append(&LogEntry::Command(CommandEntry { sequenced, events: Some(Vec::new()), seal: None })).unwrap();
        for (_, signer, byte) in checkpoints.iter().filter(|(at, _, _)| *at == seq) {
            writer.append(&LogEntry::Checkpoint(checkpoint(seq, *signer, *byte))).unwrap();
        }
    }
    writer.flush().unwrap();
    dir
}

/// The writer of the log in `dir`, in segments of two commands.
fn open_writer(dir: &Path) -> crate::log::LogWriter {
    let manifest = tokio::sync::watch::channel(Manifest::default()).0;
    SegmentedLog::open(dir, |_| Ok(())).unwrap().into_writer(2, manifest).unwrap()
}

/// A tick at `seq` whose seal names `signer`, signed by no key: the cut reads no signature.
fn sealed(seq: u64, signer: AccountId) -> LogEntry {
    let sequenced = Sequenced { seq, ts: i64::try_from(seq).unwrap(), cmd: Command::Tick };
    let domain = crate::log::CheckpointDomain { chain_id: 1, vault: AccountId([0; 20]) };
    let seal = crate::log::command_seal::CommandSeal { domain, signer, signature: String::new(), epoch: None };
    LogEntry::Command(CommandEntry { sequenced, events: Some(Vec::new()), seal: Some(seal) })
}

/// A rebuilt link at `seq` that `signer` names, with `root(byte)`, signed by no key: the cut reads no signature.
fn link(seq: u64, signer: AccountId, byte: u8) -> LogEntry {
    let engine = engine_core::Engine::new();
    let work = crate::checkpoints::Work::capture(checkpoint(seq, signer, byte), Default::default(), &engine);
    LogEntry::Link(crate::log::LinkEntry {
        work,
        signature: String::new(),
        pq_public_key: String::new(),
        pq_signature: String::new(),
    })
}

/// A checkpoint at `seq` that `signer` names, with `root(byte)`.
fn checkpoint(seq: u64, signer: AccountId, byte: u8) -> Checkpoint {
    Checkpoint {
        parent: None,
        seq,
        root: root(byte),
        signature: format!("0x{}", "00".repeat(65)),
        signer: signer.to_string(),
        domain: None,
        pq_signature: None,
        deferred_withdrawals: false,
        v3: None,
    }
}

/// The root every byte of which is `byte`.
fn root(byte: u8) -> String {
    format!("0x{}", hex::encode([byte; 32]))
}

/// Rewrites the log's first segment, which its listing then no longer matches.
fn damage_first_segment(dir: &Path) {
    let first = dir.join("00000000000000000000.jsonl");
    let mut bytes = std::fs::read(&first).unwrap();
    bytes.extend_from_slice(b"\n");
    std::fs::write(first, bytes).unwrap();
}
