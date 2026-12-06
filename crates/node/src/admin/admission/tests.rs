//! `sign-admission` writes the admission a successor's node reads, signed by the key given, for the
//! config's custody chain and vault, naming the standby key's ML-DSA-65 key, and refuses a release, key or
//! ML-DSA-65 key id it cannot name.

use super::*;

use engine_core::eip712;
use k256::ecdsa::SigningKey;

use crate::admin::PqKey;
use crate::handover::admission::ADMISSION_FILE;
use crate::test_support::{dev_config, scratch_dir};

/// The ML-DSA-65 key id the tests name, in hex.
const PQ_KEY_ID: [u8; 32] = [0x3c; 32];

/// The arguments naming `release`, `key` and `PQ_KEY_ID`, writing into `dir`'s admission file.
fn args(release: &str, key: &str, dir: &std::path::Path) -> SignArgs {
    let pq_key_id = format!("0x{}", hex::encode(PQ_KEY_ID));
    SignArgs { release: release.into(), key: key.into(), pq_key_id, out: dir.join(ADMISSION_FILE) }
}

#[tokio::test]
async fn the_admission_names_the_key_its_ml_dsa_key_and_release_signed_by_the_key_given_for_the_configs_vault() {
    let dir = scratch_dir("admin-sign-admission");
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = dev_config();
    let key = SigningKey::from_slice(&[0x66; 32]).unwrap();
    let pq = PqKey::twin(&key);
    let pq_id = pq.public_key().key_id();
    let signer = AdminSigner::from_key(key.clone(), Some(pq));
    let standby = AccountId([0x5b; 20]);
    let release = format!("0x{}", hex::encode([0x2e; 32]));
    sign(&cfg, &signer, &args(&release, &standby.to_string(), &dir)).await.unwrap();
    let admission = Admission::read(&dir).unwrap().expect("the admission was written");
    assert!(admission.names((standby, PQ_KEY_ID), [0x2e; 32]), "{admission:?}");
    let domain = CheckpointDomain { chain_id: cfg.custody.chain_id, vault: cfg.custody.vault.parse().unwrap() };
    let address = eip712::address(key.verifying_key());
    assert_eq!(admission.signer(domain), Some(address));
    admission.check_signed_by(domain, (address, Some(pq_id))).unwrap();
    let other_chain = CheckpointDomain { chain_id: cfg.custody.chain_id + 1, ..domain };
    assert_ne!(admission.signer(other_chain), Some(address), "another chain");
    let err = admission.check_signed_by(other_chain, (address, Some(pq_id))).unwrap_err();
    assert!(format!("{err:#}").contains("is signed by"), "{err:#}");
}

/// An admission by a key with no ML-DSA-65 half passes a holder that expects none, and fails one that expects it.
#[tokio::test]
async fn an_admission_with_ecdsa_alone_fails_a_holder_expecting_both_halves() {
    let dir = scratch_dir("admin-sign-admission-classical");
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = dev_config();
    let key = SigningKey::from_slice(&[0x66; 32]).unwrap();
    let signer = AdminSigner::from_key(key.clone(), None);
    let release = format!("0x{}", hex::encode([0x2e; 32]));
    sign(&cfg, &signer, &args(&release, &AccountId([0x5b; 20]).to_string(), &dir)).await.unwrap();
    let admission = Admission::read(&dir).unwrap().expect("the admission was written");
    let domain = CheckpointDomain { chain_id: cfg.custody.chain_id, vault: cfg.custody.vault.parse().unwrap() };
    let address = eip712::address(key.verifying_key());
    admission.check_signed_by(domain, (address, None)).unwrap();
    let expected = PqKey::twin(&key).public_key().key_id();
    let err = admission.check_signed_by(domain, (address, Some(expected))).unwrap_err();
    assert!(format!("{err:#}").contains("carries no ML-DSA-65 signature"), "{err:#}");
}

#[tokio::test]
async fn a_release_key_or_ml_dsa_key_it_cannot_name_writes_nothing() {
    let dir = scratch_dir("admin-sign-admission-refused");
    std::fs::create_dir_all(&dir).unwrap();
    let signer = AdminSigner::from_key(SigningKey::from_slice(&[0x66; 32]).unwrap(), None);
    let release = hex::encode([0x2e; 32]);
    for (what, args, refusal) in [
        ("a short release", args(&hex::encode([0x2e; 31]), &AccountId([1; 20]).to_string(), &dir), "not the 32"),
        ("a release not in hex", args("0xnothex", &AccountId([1; 20]).to_string(), &dir), "not hex"),
        ("a key that is no address", args(&release, "0x1234", &dir), "not an address"),
        (
            "a short ML-DSA-65 key id",
            SignArgs { pq_key_id: hex::encode([0x3c; 31]), ..args(&release, &AccountId([1; 20]).to_string(), &dir) },
            "--pq-key-id is 31 bytes",
        ),
    ] {
        let err = sign(&dev_config(), &signer, &args).await.expect_err(what);
        assert!(format!("{err:#}").contains(refusal), "{what}: {err:#}");
        assert!(!dir.join(ADMISSION_FILE).exists(), "{what}: an admission was written");
    }
}
