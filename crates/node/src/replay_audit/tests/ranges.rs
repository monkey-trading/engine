//! A replay in ranges of a log whose withdrawal entries, after the daily snapshot a range starts from, name
//! a checkpoint and a deferred approval from before it: under a pinned signer and under the vault's signer
//! history, the replay in ranges agrees with the whole replay, and refuses what the whole replay refuses.

use std::num::NonZeroUsize;
use std::path::PathBuf;

use engine_core::auth::{ClientAuth, Operator};
use engine_core::command::AdminCommand;
use engine_core::protocol::ProtocolVersion;
use engine_core::{Engine, Fixed};

use super::*;
use crate::daily_snapshots::{Job, Signing, publish_now};
use crate::log::{Offset, SegmentedLog};
use crate::sequencer::SignedWithdrawal;
use crate::sequencer::replay::Audited;
use crate::sequencer::replay::ranges::{Trust, replay_ranges};
use crate::snapshot::sealing::Encoding;
use crate::tee::EnclaveKey;
use crate::test_support::{deposit, withdraw};
use crate::withdrawals::{Authorization, LIFETIME_SECONDS};

/// A range whose withdrawal entries release an approval a checkpoint before the range deferred, and pay it
/// through that checkpoint, replays to what the whole log replays to, under a pinned signer and under the
/// vault's signer history, which lists the snapshot the range went on from for the audit's signature check.
#[test]
fn withdrawals_that_name_what_came_before_their_range_replay_as_the_whole_log_does() {
    let ranged = Ranged::new("ranges-withdrawals", false);
    let signer = AccountId(ranged.key.address());
    let pinned = Trust::Pinned { domain: Some(ranged.domain), signer: Some(signer) };
    let whole = crate::sequencer::replay_path_with_trust(&ranged.dir, Some(ranged.domain), Some(signer), seals())
        .expect("the whole log replays under its signer");
    agree(
        Audited::from(whole),
        replay_ranges(&ranged.dir, &ranged.snapshots, pinned, unkeyed(), jobs()).expect("in ranges"),
    );

    let (parent, authorities) = ranged.history();
    let whole = crate::sequencer::replay_path_with_authorities(
        &ranged.dir,
        ranged.domain,
        (signer, &Default::default()),
        parent,
        authorities.clone(),
        seals(),
    )
    .expect("the whole log replays under the vault's history");
    let custody = Trust::Custody { domain: ranged.domain, signer, parent, authorities };
    let in_ranges = replay_ranges(&ranged.dir, &ranged.snapshots, custody, unkeyed(), jobs()).expect("in ranges");
    let files: Vec<PathBuf> =
        crate::daily_snapshots::list(&ranged.snapshots).unwrap().into_iter().map(|(_, file)| file).collect();
    assert_eq!(in_ranges.snapshots, files, "the snapshot the range went on from");
    agree(Audited::from(whole), in_ranges);
}

/// A typed payout after the snapshot that names a seq no checkpoint before it holds is refused by the
/// pass over the ranges, as the whole replay refuses it.
#[test]
fn a_payout_naming_a_checkpoint_no_earlier_range_holds_is_refused() {
    let ranged = Ranged::new("ranges-withdrawals-absent", true);
    let signer = AccountId(ranged.key.address());
    let whole = crate::sequencer::replay_path_with_trust(&ranged.dir, Some(ranged.domain), Some(signer), seals())
        .err()
        .expect("the whole replay refuses it");
    let trust = Trust::Pinned { domain: Some(ranged.domain), signer: Some(signer) };
    let in_ranges =
        replay_ranges(&ranged.dir, &ranged.snapshots, trust, unkeyed(), jobs()).err().expect("refused in ranges");
    for error in [whole, in_ranges] {
        assert!(format!("{error:#}").contains("typed payout checkpoint is absent from the preceding log"), "{error:#}");
    }
}

/// A snapshot whose checkpoint the log holds but whose state its root does not vouch for fails the range
/// that starts from it naming the snapshot file, not as a fault of the log, which a whole replay verifies.
#[test]
fn a_snapshot_whose_state_fails_its_checkpoints_root_is_named() {
    let ranged = Ranged::new("ranges-damaged-snapshot", false);
    let signer = AccountId(ranged.key.address());
    let trust = || Trust::Pinned { domain: Some(ranged.domain), signer: Some(signer) };
    crate::sequencer::replay_path_with_trust(&ranged.dir, Some(ranged.domain), Some(signer), seals())
        .expect("the whole log replays under its signer");
    let (offset, file) = crate::daily_snapshots::list(&ranged.snapshots).unwrap().remove(0);
    let mut snapshot: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let account = snapshot["engine"]["accounts"].as_object_mut().unwrap().values_mut().next().unwrap();
    account["balance"] = serde_json::json!("1");
    std::fs::write(&file, serde_json::to_vec(&snapshot).unwrap()).unwrap();
    let error = format!(
        "{:#}",
        replay_ranges(&ranged.dir, &ranged.snapshots, trust(), unkeyed(), jobs()).err().expect("refused")
    );
    assert!(error.contains(&format!("daily snapshot {}'s state does not match the root", file.display())), "{error}");
    assert!(error.contains(&format!("daily snapshot {} does not match the log", file.display())), "{error}");
    assert!(error.contains(&format!("state root mismatch at seq {}", offset.seq)), "{error}");
}

/// Under custody trust no range starts after the vault's finalized checkpoint: a snapshot after it starts
/// none, and the replay gives the verdict of the whole replay under the same vault history.
#[test]
fn a_snapshot_after_the_finalized_checkpoint_starts_no_range() {
    let ranged = Ranged::new("ranges-finalized-anchor", false);
    let signer = AccountId(ranged.key.address());
    // The snapshot is at the third checkpoint; the vault has finalized the second.
    let (parent, authorities) = ranged.history_through(1);
    let whole = crate::sequencer::replay_path_with_authorities(
        &ranged.dir,
        ranged.domain,
        (signer, &Default::default()),
        parent,
        authorities.clone(),
        seals(),
    )
    .expect("the whole log replays under the vault's history");
    let custody = Trust::Custody { domain: ranged.domain, signer, parent, authorities };
    let in_ranges = replay_ranges(&ranged.dir, &ranged.snapshots, custody, unkeyed(), jobs()).expect("in one range");
    assert_eq!((in_ranges.ranges, in_ranges.skipped.len()), (1, 0), "the snapshot starts no range");
    assert!(in_ranges.snapshots.is_empty(), "nor is listed for the audit's signature check");
    same(Audited::from(whole), in_ranges);
}

// ── Helpers ──

/// A log directory, under one key: a withdrawal approved under `V21` and the checkpoint that defers it, one
/// approved under `V22` and its checkpoint, an activation of `V27`, a tick and the checkpoint at which a daily
/// snapshot is published; then the deferred approval's release and the typed payout of the second through its
/// checkpoint, both after the snapshot, a tick and a last checkpoint. `absent` names in the payout the seq
/// after its checkpoint, at which the log holds none.
struct Ranged {
    dir: PathBuf,
    snapshots: PathBuf,
    domain: CheckpointDomain,
    key: EnclaveKey,
    checkpoints: Vec<Checkpoint>,
}

impl Ranged {
    fn new(name: &str, absent: bool) -> Self {
        let domain = CheckpointDomain { chain_id: 31337, vault: AccountId([9; 20]) };
        let key = EnclaveKey::generate();
        let (mut entries, mut engine) = (Vec::new(), Engine::new());
        let operator =
            Operator { address: AccountId([8; 20]), chain_id: domain.chain_id, vault: domain.vault, pq_key_id: None };
        let activate = |version| Command::Admin(AdminCommand::ActivateProtocol { version });
        for cmd in [
            Command::Admin(AdminCommand::SetClientAuth(ClientAuth::Unsigned)),
            Command::Admin(AdminCommand::SetOperator(operator)),
            activate(ProtocolVersion::V21),
            deposit(100, "ranged-deposit"),
            withdraw(40),
        ] {
            append_command(&mut entries, &mut engine, cmd);
        }
        // Approved before `V22`, so the engine keeps no approval: the checkpoint defers its release.
        let legacy = (engine.last_seq().unwrap(), Fixed::from_int(40));
        let first = checkpoint(&mut engine, &key, domain, CheckpointParent::default());
        entries.push(LogEntry::Checkpoint(first.clone()));
        for cmd in [activate(ProtocolVersion::V22), withdraw(10)] {
            append_command(&mut entries, &mut engine, cmd);
        }
        let second = checkpoint(&mut engine, &key, domain, checkpoint_parent(&first));
        entries.push(LogEntry::Checkpoint(second.clone()));
        let typed = typed_payout(&engine, &key, domain, absent);
        for cmd in [activate(ProtocolVersion::V27), Command::Tick] {
            append_command(&mut entries, &mut engine, cmd);
        }
        let third = checkpoint(&mut engine, &key, domain, checkpoint_parent(&second));
        entries.push(LogEntry::Checkpoint(third.clone()));
        let snapshot = Job {
            offset: Offset { seq: third.seq, index: 1 },
            checkpoint: third.clone(),
            ts: engine.now(),
            engine: Encoding::Encoded(serde_json::to_string(&engine).unwrap()),
            carried: crate::daily_snapshots::nothing_carried().0,
            history: crate::daily_snapshots::nothing_carried().1,
            signing: Signing::for_tests(),
        };
        entries.push(LogEntry::Withdrawal(release(legacy, &key, domain)));
        entries.push(LogEntry::Withdrawal(typed));
        append_command(&mut entries, &mut engine, Command::Tick);
        let fourth = checkpoint(&mut engine, &key, domain, checkpoint_parent(&third));
        entries.push(LogEntry::Checkpoint(fourth.clone()));

        let dir = scratch_dir(name);
        let manifest = watch::channel(Manifest::default()).0;
        let mut writer = SegmentedLog::open(&dir, |_| Ok(())).unwrap().into_writer(2, manifest).unwrap();
        for entry in &entries {
            writer.append(entry).unwrap();
        }
        writer.flush().unwrap();
        let snapshots = scratch_dir(&format!("{name}-snapshots"));
        publish_now(&snapshots, snapshot).unwrap();
        // The range-mode features this log exercises are those of a snapshot with no replay state.
        for (_, file) in crate::daily_snapshots::list(&snapshots).unwrap() {
            crate::sequencer::replay::ranges::fixture::without_carried(&file);
        }
        Self { dir, snapshots, domain, key, checkpoints: vec![first, second, third, fourth] }
    }

    /// The vault's finalized anchor, the last checkpoint, and its signer history: every checkpoint under
    /// the one key, in epoch 1.
    fn history(&self) -> (CheckpointParent, crate::checkpoints::SignerHistory) {
        self.history_through(self.checkpoints.len() - 1)
    }

    /// As `history` with the checkpoint at `last` the finalized anchor, the vault holding none after it.
    fn history_through(&self, last: usize) -> (CheckpointParent, crate::checkpoints::SignerHistory) {
        let anchor = checkpoint_parent(&self.checkpoints[last]);
        let history = crate::checkpoints::SignerHistory {
            own_pq: None,
            own_journal: None,
            checkpoints: self.checkpoints[..=last].iter().map(|cp| accepted(cp, 1)).collect(),
            epochs: [(1, AccountId(self.key.address()))].into(),
        };
        (anchor, history)
    }
}

/// The untyped release of `TRADER`'s nonce 1, approved at `seq` for `amount` and deferred.
fn release((seq, amount): (u64, Fixed), key: &EnclaveKey, domain: CheckpointDomain) -> SignedWithdrawal {
    SignedWithdrawal {
        account: TRADER,
        amount,
        nonce: 1,
        chain_id: domain.chain_id,
        vault: domain.vault,
        signature: key.sign_withdrawal(domain.chain_id, &domain.vault.0, TRADER, amount, 1),
        pq_signature: None,
        approved_seq: Some(seq),
        authorization: None,
    }
}

/// The typed payout of the approval `engine` holds for `TRADER`, through the checkpoint at `engine`'s last
/// seq, or, when `absent`, naming the seq after it with that checkpoint's root and proof.
fn typed_payout(engine: &Engine, key: &EnclaveKey, domain: CheckpointDomain, absent: bool) -> SignedWithdrawal {
    let nonce = engine.withdrawal_approvals().find(|approval| approval.account == TRADER).expect("held").nonce;
    let proof = engine.approval_proof(TRADER, nonce).unwrap();
    let mut withdrawal = SignedWithdrawal {
        account: TRADER,
        amount: proof.approval.amount,
        nonce,
        chain_id: domain.chain_id,
        vault: domain.vault,
        signature: String::new(),
        pq_signature: None,
        approved_seq: Some(proof.approval.approved_seq),
        authorization: Some(Authorization {
            signer: AccountId(key.address()),
            signer_epoch: 1,
            issued_at: 1,
            expires_at: 1 + LIFETIME_SECONDS,
            checkpoint_seq: proof.seq + u64::from(absent),
            checkpoint_root: proof.root,
            siblings: proof.siblings,
        }),
    };
    (withdrawal.signature, withdrawal.pq_signature) = key.sign_payout(&withdrawal).unwrap().fields();
    withdrawal
}

fn jobs() -> NonZeroUsize {
    NonZeroUsize::new(2).unwrap()
}

/// Run-end seal checks, as a replay in ranges checks them.
fn seals() -> SealChecks {
    SealChecks::RunEnds
}

/// Run-end seal checks under no identity, as these replays in ranges and whole replays check them.
fn unkeyed() -> (SealChecks, &'static crate::sequencer::Identities) {
    static NONE: crate::sequencer::Identities = crate::sequencer::Identities::new();
    (seals(), &NONE)
}

/// Requires the whole replay and the replay in ranges, in two ranges, to agree on what an audit reports.
fn agree(whole: Audited, in_ranges: Audited) {
    assert_eq!(in_ranges.ranges, 2);
    same(whole, in_ranges);
}

/// Requires the whole replay and the replay in ranges to agree on what an audit reports, in however many ranges.
fn same(whole: Audited, in_ranges: Audited) {
    assert_eq!(
        (whole.commands, whole.checkpoints, whole.pending, &whole.checkpoint_signers),
        (in_ranges.commands, in_ranges.checkpoints, in_ranges.pending, &in_ranges.checkpoint_signers)
    );
    let state = |audited: &Audited| serde_json::to_string(&audited.engine).unwrap();
    assert_eq!(state(&whole), state(&in_ranges));
}
