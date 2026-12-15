//! The log's ML-DSA halves held to the vault's signer epochs (`pq::check`).

use std::collections::BTreeMap;

use super::*;
use crate::log::{Checkpoint, LogEntry, SignerKey};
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

// ── Helpers ──

/// A change to a log's entries.
type Tamper = fn(&mut [LogEntry]);

async fn check(fixture: &Fixture) -> anyhow::Result<PqReport> {
    pq::check(&fixture.path, &fixture.chain, fixture.domain, (fixture.signer(), fixture.current.pq_public_key())).await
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
