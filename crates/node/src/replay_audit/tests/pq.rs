//! The log's ML-DSA halves held to the vault's signer epochs (`pq::check`).

use std::collections::BTreeMap;

use super::*;
use crate::log::{Checkpoint, LogEntry, SignerKey};
use crate::replay_audit::custody_checks;
use crate::replay_audit::pq::{self, Epochs, Newest, PqReport, Verdict};
use crate::tee::EnclaveKey;

/// Each checkpoint and payout is checked under the PQ key id of the epoch that signed it: those under the
/// `--signer`'s key verify, those under an earlier epoch's key, which the replay does not hold, are unchecked,
/// and the newest checkpoint's verdict is reported.
#[tokio::test]
async fn each_half_is_held_to_its_epochs_key_and_the_newest_checkpoint_is_reported() {
    let fixture = Fixture::new("audit-pq");
    let report = check(&fixture).await.unwrap();
    let second = fixture.parent().seq;
    let newest = Newest { seq: second, epochs: vec![2], verdict: Verdict::Verified(key_id(&fixture.current)) };
    assert_eq!(report, PqReport { verified: 2, unchecked: 2, classical: 0, newest: Some(newest) });
    let shown = report.to_string();
    assert!(shown.contains("2 verified under the vault's keys, 2 unchecked, 0 in epochs with no PQ key"), "{shown}");
    let verdict = format!("seq {second}, signer epoch 2: both halves verify under ML-DSA key id 0x");
    assert!(shown.contains(&verdict), "{shown}");
}

/// An earlier epoch's halves verify under the key a `signer` entry of the log carries, which the epoch's id binds;
/// a `signer` entry carrying another key leaves them unchecked.
#[tokio::test]
async fn an_earlier_epochs_halves_verify_under_the_key_its_signer_entry_carries() {
    for (case, carried, verified, unchecked) in [("own", true, 4, 0), ("another", false, 2, 2)] {
        let fixture = Fixture::new(&format!("audit-pq-signer-entry-{case}"));
        let key = if carried { fixture.old.pq_public_key() } else { fixture.current.pq_public_key() };
        let signer = SignerKey { signer: AccountId(fixture.old.address()), pq_public_key: key.to_base64() };
        let mut entries = fixture.entries.clone();
        entries.insert(1, LogEntry::Signer(signer));
        write_file(&fixture.path, &entries);
        let report = check(&fixture).await.unwrap();
        assert_eq!((report.verified, report.unchecked, report.classical), (verified, unchecked, 0), "{case}");
    }
}

/// A checkpoint or payout whose ML-DSA half an epoch requires refuses the replay, naming it, when the half
/// is stripped or is another entry's.
#[tokio::test]
async fn a_stripped_or_swapped_half_refuses_the_replay_naming_its_entry() {
    let second = Fixture::new("audit-pq-seq").parent().seq;
    let cases: [(&str, Tamper, String); 3] = [
        (
            "stripped",
            |entries| checkpoints(entries).pop().unwrap().pq_signature = None,
            format!("the checkpoint at seq {second} carries no ML-DSA half"),
        ),
        (
            "swapped",
            |entries| {
                let payout = payouts(entries).pop().unwrap().pq_signature.clone();
                checkpoints(entries).pop().unwrap().pq_signature = payout;
            },
            format!("the checkpoint at seq {second}'s ML-DSA half does not verify"),
        ),
        (
            "a payout's stripped",
            |entries| payouts(entries).pop().unwrap().pq_signature = None,
            format!("the authorization of {TRADER}'s nonce 1 carries no ML-DSA half"),
        ),
    ];
    for (case, tamper, refusal) in cases {
        let fixture = Fixture::new(&format!("audit-pq-{}", case.replace(' ', "-")));
        let mut entries = fixture.entries.clone();
        tamper(&mut entries);
        write_file(&fixture.path, &entries);
        let refused = check(&fixture).await.unwrap_err();
        assert!(refused.to_string().contains(&refusal), "{case}: {refused:#}");
    }
}

/// An epoch whose PQ key id is zero, as a promotion begins, checks its entries' ECDSA halves alone, with or
/// without an ML-DSA half, and takes the `--signer`'s key unchecked against the vault.
#[tokio::test]
async fn an_epoch_with_no_pq_key_checks_ecdsa_alone() {
    let fixture = Fixture::new("audit-pq-promoted");
    fixture.chain.pq_ids.lock().unwrap().insert(2, [0; 32]);
    let mut entries = fixture.entries.clone();
    checkpoints(&mut entries).pop().unwrap().pq_signature = None;
    write_file(&fixture.path, &entries);
    let report = check(&fixture).await.unwrap();
    let newest = Newest { seq: fixture.parent().seq, epochs: vec![2], verdict: Verdict::NoPqKey };
    assert_eq!(report, PqReport { verified: 0, unchecked: 2, classical: 2, newest: Some(newest) });
    assert!(report.to_string().ends_with("the epoch holds no PQ key; ECDSA alone"), "{report}");
}

/// An address that held an epoch with no PQ key and one with a key has each checkpoint the vault took held to the
/// epoch the vault recorded it under: one taken under the keyed epoch refuses the replay with its half stripped or
/// another entry's, and one taken under the epoch with no key checks ECDSA alone.
#[tokio::test]
async fn a_checkpoint_is_held_to_the_epoch_the_vault_recorded_it_under() {
    let second = Fixture::new("audit-pq-recorded-seq").parent().seq;
    let cases: [(&str, u64, Tamper, Option<String>); 3] = [
        (
            "keyed-stripped",
            3,
            |entries| checkpoints(entries).pop().unwrap().pq_signature = None,
            Some(format!("the checkpoint at seq {second} carries no ML-DSA half")),
        ),
        (
            "keyed-swapped",
            3,
            |entries| {
                let payout = payouts(entries).pop().unwrap().pq_signature.clone();
                checkpoints(entries).pop().unwrap().pq_signature = payout;
            },
            Some(format!("the checkpoint at seq {second}'s ML-DSA half does not verify")),
        ),
        ("unkeyed-stripped", 2, |entries| checkpoints(entries).pop().unwrap().pq_signature = None, None),
    ];
    for (case, recorded, tamper, refusal) in cases {
        let mut fixture = Fixture::new(&format!("audit-pq-recorded-{case}"));
        // The current key's address holds epoch 2, which a promotion began, and epoch 3, which installed its key.
        fixture.chain.epochs.lock().unwrap().insert(3, fixture.signer());
        fixture.chain.pq_ids.lock().unwrap().extend([(2, [0; 32]), (3, key_id(&fixture.current))]);
        fixture.chain.at.lifecycle.as_mut().unwrap().signer_epoch = 3;
        fixture.chain.accepted.lock().unwrap().get_mut(&second).unwrap().signer_epoch = recorded;
        let mut entries = fixture.entries.clone();
        tamper(&mut entries);
        write_file(&fixture.path, &entries);
        let first = fixture.first().seq;
        match refusal {
            Some(refusal) => {
                let refused = check(&fixture).await.unwrap_err();
                assert!(refused.to_string().contains(&refusal), "{case}: {refused:#}");
            }
            None => {
                let report = check(&fixture).await.unwrap();
                let newest = Newest { seq: second, epochs: vec![2], verdict: Verdict::NoPqKey };
                assert_eq!(report.newest, Some(newest), "{case}");
            }
        }
        // The checkpoint and its parent, read once, in one page.
        assert_eq!(*fixture.chain.checkpoint_pages.lock().unwrap(), vec![vec![first, second]], "{case}");
    }
}

/// Epochs whose PQ key ids differ are narrowed to the one the vault recorded a checkpoint under, else to those no
/// earlier than its parent's, and left as they are by a record that leaves none of them.
#[test]
fn a_checkpoints_epochs_are_narrowed_by_the_vaults_record() {
    let a = AccountId([0xa; 20]);
    let rows = BTreeMap::from([(1, (a, [1; 32])), (2, (a, [0; 32])), (3, (a, [1; 32])), (4, (a, [4; 32]))]);
    let epochs = Epochs { rows, current: 4, accepted: Some(10) };
    assert!(epochs.mixed(&[1, 2]) && epochs.mixed(&[3, 4]));
    assert!(!epochs.mixed(&[1, 3]), "two epochs of one key id check alike");
    assert_eq!(pq::narrow(vec![1, 2, 3, 4], 3, 0), vec![3], "the epoch the vault took it under");
    assert_eq!(pq::narrow(vec![1, 2, 3, 4], 0, 3), vec![3, 4], "none earlier than its parent's");
    assert_eq!(pq::narrow(vec![1, 2], 0, 3), vec![1, 2], "a record that leaves none");
    assert_eq!(pq::narrow(vec![1, 2], 0, 0), vec![1, 2], "no record of it or a parent");
}

/// A log directory, scanned in segments several at once, gives the report, and of two stripped halves the refusal of
/// the first in log order, that a read of the same entries as one file gives, with segments of every size.
#[tokio::test]
async fn a_scanned_directory_gives_the_report_and_refusal_a_whole_read_gives() {
    let fixture = Fixture::new("audit-pq-scan");
    let report = check(&fixture).await.unwrap();
    let mut stripped = fixture.entries.clone();
    checkpoints(&mut stripped).into_iter().for_each(|cp| cp.pq_signature = None);
    write_file(&fixture.path, &stripped);
    let refusal = check(&fixture).await.unwrap_err().to_string();
    let first = format!("the checkpoint at seq {} carries no ML-DSA half", fixture.first().seq);
    assert!(refusal.contains(&first), "{refusal}");
    let key = (fixture.signer(), fixture.current.pq_public_key());
    for segment_commands in [1, 2, 100] {
        let dir = segmented(&format!("audit-pq-scan-{segment_commands}"), &fixture.entries, segment_commands);
        let scanned = pq::check(&dir, &fixture.chain, fixture.domain, key).await.unwrap();
        assert_eq!(scanned, report, "{segment_commands} a segment");
        let dir = segmented(&format!("audit-pq-scan-stripped-{segment_commands}"), &stripped, segment_commands);
        let refused = pq::check(&dir, &fixture.chain, fixture.domain, key).await.unwrap_err();
        assert_eq!(refused.to_string(), refusal, "{segment_commands} a segment");
    }
}

/// A `--pq-key` that no epoch of the `--signer` holds is refused rather than leaving every half unchecked.
#[tokio::test]
async fn a_key_no_epoch_of_the_signer_holds_is_refused() {
    let fixture = Fixture::new("audit-pq-other-key");
    let refused =
        pq::check(&fixture.path, &fixture.chain, fixture.domain, (fixture.signer(), fixture.old.pq_public_key()))
            .await
            .unwrap_err();
    assert!(refused.to_string().contains("is not the PQ key id of any signer epoch of"), "{refused:#}");
}

/// A checkpoint past the vault's finalized one, from the signer in force, is held to the epoch in force alone,
/// as the vault will check it; an earlier one to every epoch of its signer's address.
#[test]
fn a_checkpoint_past_the_vaults_is_held_to_the_epoch_in_force() {
    let (a, b) = (AccountId([0xa; 20]), AccountId([0xb; 20]));
    let rows = BTreeMap::from([(1, (a, [1; 32])), (2, (b, [0; 32])), (3, (a, [3; 32]))]);
    let epochs = Epochs { rows, current: 3, accepted: Some(10) };
    assert_eq!(epochs.of_checkpoint(11, a), vec![3]);
    assert_eq!(epochs.of_checkpoint(10, a), vec![1, 3]);
    assert_eq!(epochs.of_checkpoint(11, b), vec![2], "an address not in force keeps its own epochs");
    assert!(epochs.of_checkpoint(11, AccountId([0xc; 20])).is_empty());
    let fresh = Epochs { accepted: None, ..epochs };
    assert_eq!(fresh.of_checkpoint(1, a), vec![3], "with nothing taken, every checkpoint is the vault's next");
}

/// Each daily snapshot a replay in ranges went on from is held to the pair of its checkpoint's epoch, whatever key the
/// replay holds: one by the epoch's key verifies, the retired epoch's under its own id, which the snapshot's carried key
/// gives; one of the format before hybrid signatures is counted; one whose ML-DSA half was altered, or that another
/// epoch's key signed, refuses the check, naming it.
#[tokio::test]
async fn each_daily_snapshot_is_held_to_its_checkpoints_epoch_pair() {
    let fixture = Fixture::new("audit-pq-snapshots");
    let (first, second) = (fixture.first(), last_checkpoint(&fixture.entries));
    let domain = fixture.domain;
    let current = snapshot_of("audit-pq-snapshot-current", &second, &fixture.current, domain);
    let retired = snapshot_of("audit-pq-snapshot-retired", &first, &fixture.old, domain);
    let earlier = snapshot_of("audit-pq-snapshot-earlier", &second, &fixture.current, domain);
    let mut written: serde_json::Value = serde_json::from_slice(&std::fs::read(&earlier).unwrap()).unwrap();
    for field in ["pq_public_key", "pq_signature"] {
        written.as_object_mut().unwrap().remove(field);
    }
    written["schema"] = 3.into();
    let rest = serde_json::to_string(&written).unwrap();
    std::fs::write(&earlier, format!("{{\"schema\":3,{}", &rest[1..])).unwrap();
    let checked = pq::check_snapshots(&fixture.chain, domain, &[retired, current.clone(), earlier]).await.unwrap();
    assert_eq!(checked, pq::Snapshots { verified: 2, classical: 0, earlier: 1 });
    assert!(checked.to_string().contains("daily snapshots: 2 verified under the vault's keys"), "{checked}");

    let altered = snapshot_of("audit-pq-snapshot-altered", &second, &fixture.current, domain);
    crate::daily_snapshots::alter_pq_signature(&altered, false);
    let foreign = snapshot_of("audit-pq-snapshot-foreign", &second, &fixture.old, domain);
    for (case, path) in [("an altered ML-DSA half", altered), ("another epoch's key", foreign)] {
        let refused = pq::check_snapshots(&fixture.chain, domain, &[current.clone(), path.clone()]).await.unwrap_err();
        let said = format!("daily snapshot {}'s signature verifies under none", path.display());
        assert!(format!("{refused:#}").contains(&said), "{case}: {refused:#}");
    }
}

/// A daily snapshot of a checkpoint in an epoch with no PQ key, as a promotion begins, is checked on its ECDSA half
/// alone and counted so, its ECDSA half altered refusing the check; where its signer's address also holds a keyed
/// epoch the vault recorded the checkpoint under, it is held to that epoch's key and counted verified.
#[tokio::test]
async fn a_snapshot_of_an_epoch_with_no_pq_key_is_checked_on_ecdsa_alone() {
    let fixture = Fixture::new("audit-pq-snapshots-promoted");
    fixture.chain.pq_ids.lock().unwrap().insert(2, [0; 32]);
    let second = last_checkpoint(&fixture.entries);
    let promoted = snapshot_of("audit-pq-snapshot-promoted", &second, &fixture.current, fixture.domain);
    let checked = pq::check_snapshots(&fixture.chain, fixture.domain, std::slice::from_ref(&promoted)).await.unwrap();
    assert_eq!(checked, pq::Snapshots { verified: 0, classical: 1, earlier: 0 });
    let text = std::fs::read_to_string(&promoted).unwrap();
    let written: serde_json::Value = serde_json::from_str(&text).unwrap();
    let ecdsa = written["signature"].as_str().unwrap();
    let flipped = format!("{}{}{}", &ecdsa[..10], if &ecdsa[10..11] == "1" { "2" } else { "1" }, &ecdsa[11..]);
    std::fs::write(&promoted, text.replacen(ecdsa, &flipped, 1)).unwrap();
    assert!(pq::check_snapshots(&fixture.chain, fixture.domain, &[promoted]).await.is_err(), "an altered ECDSA half");

    let mut mixed = Fixture::new("audit-pq-snapshots-mixed");
    // The current key's address holds epoch 2, which a promotion began, and epoch 3, which installed its key and
    // under which the vault took the checkpoint.
    mixed.chain.epochs.lock().unwrap().insert(3, mixed.signer());
    mixed.chain.pq_ids.lock().unwrap().extend([(2, [0; 32]), (3, key_id(&mixed.current))]);
    mixed.chain.at.lifecycle.as_mut().unwrap().signer_epoch = 3;
    let second = last_checkpoint(&mixed.entries);
    mixed.chain.accepted.lock().unwrap().get_mut(&second.seq).unwrap().signer_epoch = 3;
    let keyed = snapshot_of("audit-pq-snapshot-keyed", &second, &mixed.current, mixed.domain);
    let checked = pq::check_snapshots(&mixed.chain, mixed.domain, std::slice::from_ref(&keyed)).await.unwrap();
    assert_eq!(checked, pq::Snapshots { verified: 1, classical: 0, earlier: 0 }, "held to the keyed epoch");
    crate::daily_snapshots::alter_pq_signature(&keyed, false);
    assert!(pq::check_snapshots(&mixed.chain, mixed.domain, &[keyed]).await.is_err(), "the keyed epoch needs ML-DSA");
}

/// The checks a custody audit makes once its log has replayed give the daily snapshots' report beside the log's, and
/// the snapshots' without the signer's ML-DSA key; with no snapshot they give none; and a snapshot whose ML-DSA half was
/// altered fails them, naming it.
#[tokio::test]
async fn a_custody_audit_checks_the_snapshots_its_ranges_went_on_from() {
    let fixture = Fixture::new("audit-pq-custody-snapshots");
    let second = last_checkpoint(&fixture.entries);
    let snapshot = snapshot_of("audit-pq-custody-snapshot", &second, &fixture.current, fixture.domain);
    let snapshots = std::slice::from_ref(&snapshot);
    let (path, chain, domain, signer) = (&fixture.path, &fixture.chain, fixture.domain, fixture.signer());
    let key = Some(fixture.current.pq_public_key().clone());
    let verified = Some(pq::Snapshots { verified: 1, classical: 0, earlier: 0 });

    let checks = custody_checks(path, chain, domain, (signer, key.clone()), snapshots).await.unwrap();
    assert!(checks.log.is_some(), "the log's halves under the signer's key");
    assert_eq!(checks.snapshots, verified);
    let shown = checks.to_string();
    assert!(shown.contains("ML-DSA halves: ") && shown.contains("daily snapshots: 1 verified under the vault's keys"));
    let classical = custody_checks(path, chain, domain, (signer, None), snapshots).await.unwrap();
    assert_eq!((classical.log.is_none(), classical.snapshots), (true, verified), "the snapshots without the key");
    let whole = custody_checks(path, chain, domain, (signer, key), &[]).await.unwrap();
    assert!(whole.snapshots.is_none() && !whole.to_string().contains("daily snapshots"), "no snapshot, no report");

    crate::daily_snapshots::alter_pq_signature(&snapshot, false);
    let refused = custody_checks(path, chain, domain, (signer, None), snapshots).await.unwrap_err();
    let said = format!("daily snapshot {}'s signature verifies under none", snapshot.display());
    assert!(format!("{refused:#}").contains(&said), "{refused:#}");
}

// ── Helpers ──

/// The last checkpoint of `entries`.
fn last_checkpoint(entries: &[LogEntry]) -> Checkpoint {
    entries
        .iter()
        .rev()
        .find_map(|entry| match entry {
            LogEntry::Checkpoint(cp) => Some(cp.clone()),
            _ => None,
        })
        .unwrap()
}

/// A change to a log's entries.
type Tamper = fn(&mut [LogEntry]);

async fn check(fixture: &Fixture) -> anyhow::Result<PqReport> {
    pq::check(&fixture.path, &fixture.chain, fixture.domain, (fixture.signer(), fixture.current.pq_public_key())).await
}

/// A daily snapshot of `checkpoint`, at offset index 1, in a directory named for `name`, signed by `key` in `domain`
/// over an empty engine, which the check reads only as bytes.
fn snapshot_of(
    name: &str,
    checkpoint: &Checkpoint,
    key: &std::sync::Arc<EnclaveKey>,
    domain: crate::log::CheckpointDomain,
) -> std::path::PathBuf {
    use crate::daily_snapshots::{Job, Signing, publish_now};
    use crate::snapshot::sealing::Encoding;
    let dir = scratch_dir(name);
    let signing = Signing { key: key.clone(), domain };
    let offset = crate::log::Offset { seq: checkpoint.seq, index: 1 };
    let engine = Encoding::Encoded(serde_json::to_string(&engine_core::Engine::default()).unwrap());
    let job = Job::bare(offset, checkpoint.clone(), 0, engine, signing);
    dir.join(publish_now(&dir, job).unwrap().file)
}

/// A log directory holding `entries`, `segment_commands` commands a segment.
fn segmented(name: &str, entries: &[LogEntry], segment_commands: u64) -> std::path::PathBuf {
    let dir = scratch_dir(name);
    let segmented = SegmentedLog::open(&dir, |_| Ok(())).unwrap();
    let mut writer = segmented.into_writer(segment_commands, watch::channel(Manifest::default()).0).unwrap();
    for entry in entries {
        writer.append(entry).unwrap();
    }
    writer.sync().unwrap();
    dir
}

fn key_id(key: &EnclaveKey) -> [u8; 32] {
    key.pq_public_key().key_id()
}

fn checkpoints(entries: &mut [LogEntry]) -> Vec<&mut Checkpoint> {
    entries
        .iter_mut()
        .filter_map(|entry| match entry {
            LogEntry::Checkpoint(cp) => Some(cp),
            _ => None,
        })
        .collect()
}

fn payouts(entries: &mut [LogEntry]) -> Vec<&mut crate::sequencer::SignedWithdrawal> {
    entries
        .iter_mut()
        .filter_map(|entry| match entry {
            LogEntry::Withdrawal(payout) => Some(payout),
            _ => None,
        })
        .collect()
}
