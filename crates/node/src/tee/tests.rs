use super::*;
use k256::ecdsa::signature::hazmat::PrehashVerifier;
use k256::ecdsa::{RecoveryId, Signature, VerifyingKey};
use sha2::{Digest as _, Sha256};

fn recover(digest: [u8; 32], sig_hex: &str) -> VerifyingKey {
    let sig = hex::decode(sig_hex.trim_start_matches("0x")).unwrap();
    assert_eq!(sig.len(), 65);
    let signature = Signature::from_slice(&sig[..64]).unwrap();
    let recid = RecoveryId::from_byte(sig[64] - 27).unwrap();
    let key = VerifyingKey::recover_from_prehash(&digest, &signature, recid).unwrap();
    key.verify_prehash(&digest, &signature).unwrap();
    key
}

#[test]
fn log_head_signature_matches_the_contract_vector_byte_for_byte() {
    // The same fixed inputs and expected signature as `LogHeads.t.sol`'s vector test: key
    // 0x1234, chain 31337, vault 0x1111…11, epoch 7, seq 42, link 0x…2a, parent (41, 0x…29).
    let secret = 0x1234u64.to_be_bytes();
    let mut raw = [0u8; 32];
    raw[24..].copy_from_slice(&secret);
    let key = EnclaveKey::from_secret(&raw);
    let vault = [0x11; 20];
    let mut link = [0u8; 32];
    link[31] = 0x2a;
    let mut parent_link = [0u8; 32];
    parent_link[31] = 0x29;
    assert_eq!(key.address_hex(), "0xcf03dd0a894ef79cb5b601a43c4b25e3ae4c67ed");
    let digest = log_head_digest(31337, &vault, 7, 42, &link, 41, &parent_link);
    // The digest is the contract's: its known answer over it.
    assert_eq!(
        key.sign_digest(digest),
        "0xe6fb2b7d4ce26a25aa0997e2e550785451f8aa52a66a0b3f5f81092acd9f1162753bcfa3ee2e0626\
         ab9261097d77d213d96d3498c5dc6d99ddfbd4d6d1865dfa1b"
    );
    // The poster signs a head with both halves, its ECDSA half bound to its ML-DSA half.
    let signature = key.sign_log_head(digest).unwrap();
    let bound = crate::log_heads::hybrid_head_digest(digest, crate::log_heads::pq_hash(&signature.pq).unwrap());
    assert_eq!(&recover(bound, &signature.ecdsa), key.key.verifying_key());
    let signer = engine_wire::Signer::hybrid(key.address(), key.pq_public_key().clone());
    crate::log_heads::verify_head_pair(&signer, digest, &signature.ecdsa, &signature.pq).unwrap();
    // The domain separates heads from checkpoints and withdrawals over the same values.
    assert_ne!(digest, checkpoint_digest(31337, &vault, 42, &link));
    assert_ne!(digest, checkpoint_digest_v2(31337, &vault, 42, &link, Default::default()));
}

#[test]
fn log_head_digests_bind_the_chain_vault_epoch_seq_link_and_parent() {
    let (vault, link) = ([9u8; 20], [7u8; 32]);
    let digest = log_head_digest(1, &vault, 3, 42, &link, 10, &link);
    assert_ne!(digest, log_head_digest(2, &vault, 3, 42, &link, 10, &link));
    assert_ne!(digest, log_head_digest(1, &[8u8; 20], 3, 42, &link, 10, &link));
    assert_ne!(digest, log_head_digest(1, &vault, 4, 42, &link, 10, &link));
    assert_ne!(digest, log_head_digest(1, &vault, 3, 43, &link, 10, &link));
    assert_ne!(digest, log_head_digest(1, &vault, 3, 42, &[8u8; 32], 10, &link));
    assert_ne!(digest, log_head_digest(1, &vault, 3, 42, &link, 11, &link));
    assert_ne!(digest, log_head_digest(1, &vault, 3, 42, &link, 10, &[8u8; 32]));
}

#[test]
fn each_quote_takes_its_own_report_entry() {
    let attestor = ConfigfsTsm::default();
    assert_ne!(attestor.report_entry(), attestor.report_entry());
}

#[test]
fn checkpoint_signatures_recover_to_the_enclave_key() {
    let key = EnclaveKey::generate();
    let (vault, root) = ([9u8; 20], [7u8; 32]);
    let sig = key.sign_checkpoint(1, &vault, 42, &root);
    assert_eq!(&recover(checkpoint_digest(1, &vault, 42, &root), &sig), key.key.verifying_key());
}

#[test]
fn tee_withdrawal_signature_matches_the_vault_vector_byte_for_byte() {
    let (withdrawal, vector) = crate::withdrawals::tests::vector();
    let mut secret = [0u8; 32];
    secret[30..].copy_from_slice(&0x1234u16.to_be_bytes());
    let key = EnclaveKey::from_secret(&secret);
    assert_eq!(key.address_hex().to_lowercase(), vector["signer"].as_str().unwrap().to_lowercase());
    let signed = key.sign_payout(&withdrawal).unwrap();
    assert_eq!(signed.ecdsa, vector["signature"].as_str().unwrap());
    let digest = crate::withdrawals::digest(&withdrawal).unwrap().0;
    engine_wire::verify_hybrid(&key.signer(), &digest, &signed.ecdsa, Some(&signed.pq)).unwrap();
}

#[test]
fn a_v2_checkpoint_and_a_payout_carry_both_halves_over_their_vault_digests() {
    let key = EnclaveKey::generate();
    let (vault, root) = ([9u8; 20], [7u8; 32]);
    let parent = crate::log::CheckpointParent { has_checkpoint: true, seq: 41, root: B256::from([6; 32]) };
    let digest = checkpoint_digest_v2(1, &vault, 42, &root, parent);
    let signed = key.sign_checkpoint_v2(1, &vault, 42, &root, parent).unwrap();
    engine_wire::verify_hybrid(&key.signer(), &digest, &signed.ecdsa, Some(&signed.pq)).unwrap();
    let other = checkpoint_digest_v2(1, &vault, 43, &root, parent);
    assert!(engine_wire::verify_hybrid(&key.signer(), &other, &signed.ecdsa, Some(&signed.pq)).is_err());
    let (withdrawal, _) = crate::withdrawals::tests::vector();
    let payout = key.sign_payout(&withdrawal).unwrap();
    let digest = crate::withdrawals::digest(&withdrawal).unwrap().0;
    engine_wire::verify_hybrid(&key.signer(), &digest, &payout.ecdsa, Some(&payout.pq)).unwrap();
    assert!(
        engine_wire::verify_hybrid(&key.signer(), &digest, &payout.ecdsa, Some(&signed.pq)).is_err(),
        "a checkpoint's ML-DSA half is no payout's"
    );
}

#[test]
fn checkpoint_digests_bind_the_chain_and_vault() {
    let (vault, root) = ([9u8; 20], [7u8; 32]);
    let digest = checkpoint_digest(1, &vault, 42, &root);
    assert_ne!(digest, checkpoint_digest(2, &vault, 42, &root));
    assert_ne!(digest, checkpoint_digest(1, &[8u8; 20], 42, &root));
    assert_ne!(digest, checkpoint_digest(1, &vault, 43, &root));
}

#[test]
fn a_verifier_recomputes_the_report_data_from_the_served_bundle() {
    let key = EnclaveKey::generate();
    let bundle = key.attestation_bundle([0xc1; 32], [0x7e; 32]);
    let att = attest_bundle(&MockAttestor, &bundle).unwrap();
    assert_eq!(att.provider, "mock");

    // What a verifier does: hash the served bundle, compare it with the report data, then read
    // each field from the bundle at its documented offset.
    let served = unhex(&att.bundle);
    let report_data = unhex(&att.report_data);
    assert_eq!(report_data[..32], Sha256::digest(&served)[..]);
    assert_eq!(report_data[32..], [0u8; 32]);
    let encryption_key = key.decryption_key().encryption_key();
    assert_eq!(served.len(), 169);
    assert_eq!(&served[..21], b"engine.attestation.v3");
    assert_eq!(served[21..41], key.address());
    assert_eq!(served[41..73], bundle.config_sha256);
    assert_eq!(served[73..105], bundle.tls_public_key_sha256);
    assert_eq!(served[105..137], key.pq_public_key().key_id());
    assert_eq!(served[137..169], encryption_key.key_id());
    // The served fields are the bundle's, the served ML-DSA and encryption keys are the ones whose ids it binds, and
    // the mock quote echoes the report data it binds.
    assert_eq!(unhex(&att.enclave_address), bundle.enclave_address);
    assert_eq!(unhex(&att.config_sha256), bundle.config_sha256);
    assert_eq!(unhex(&att.tls_public_key_sha256), bundle.tls_public_key_sha256);
    assert_eq!(att.pq_public_key.as_deref(), Some(&key.pq_public_key().to_base64()[..]));
    assert!(att.quote.ends_with(&hex::encode(&report_data)));
    assert_eq!(att.encryption_key.as_deref(), Some(&encryption_key.to_base64()[..]));
    let read = engine_verify::verify_mock_attestation(&att).expect("the mock attestation reads");
    assert_eq!(read.pq_public_key.as_ref(), Some(key.pq_public_key()));
    assert_eq!(read.encryption_key.as_ref(), Some(encryption_key));
}

#[test]
fn a_hybrid_signature_verifies_under_the_attested_identity_alone() {
    let (key, other) = (EnclaveKey::generate(), EnclaveKey::generate());
    let digest = [0x5a; 32];
    let signer = engine_wire::Signer::hybrid(key.address(), key.pq_public_key().clone());
    let signed = key.sign_hybrid(digest).unwrap();
    assert_eq!(engine_wire::verify_hybrid(&signer, &digest, &signed.ecdsa, Some(&signed.pq)), Ok(()));
    // Hedged: a second signature over the same digest differs, and verifies too.
    let again = key.sign_hybrid(digest).unwrap();
    assert_ne!(again.pq, signed.pq);
    assert_eq!(engine_wire::verify_hybrid(&signer, &digest, &again.ecdsa, Some(&again.pq)), Ok(()));
    // Another enclave's ML-DSA half, or one over another digest, is refused beside a sound ECDSA half.
    for pq in [other.sign_hybrid(digest).unwrap().pq, key.sign_hybrid([0x5b; 32]).unwrap().pq] {
        assert_eq!(
            engine_wire::verify_hybrid(&signer, &digest, &signed.ecdsa, Some(&pq)),
            Err(engine_wire::Error::WrongPqSigner)
        );
    }
}

#[test]
fn the_marks_key_derives_from_the_journal_key_alone() {
    let key = |signing: u8, journal: u8| {
        EnclaveKey::from_secrets(&[signing; 32], &[0x43; 32], [journal; 32], &[0x43; 32]).unwrap()
    };
    assert_eq!(key(0x11, 0x22).marks_key(), key(0x33, 0x22).marks_key());
    assert_ne!(key(0x11, 0x22).marks_key(), key(0x11, 0x23).marks_key());
    // Nor is it the earlier derivation from the signing secret, so a cache keyed by it reads as
    // written under another key.
    use sha2::Digest as _;
    let earlier: [u8; 32] =
        Sha256::new().chain_update(b"engine.marks.cache.row.v1").chain_update([0x11; 32]).finalize().into();
    assert_ne!(key(0x11, 0x11).marks_key(), earlier);
}

#[test]
fn changing_any_bundle_field_changes_the_report_data() {
    let (address, config, tls) = ([0x11; 20], [0x22; 32], [0x33; 32]);
    let base = bundle(address, config, tls).report_data();
    let mut flipped_address = address;
    flipped_address[19] ^= 1;
    let mut flipped_config = config;
    flipped_config[0] ^= 1;
    let mut flipped_tls = tls;
    flipped_tls[31] ^= 1;
    for (what, other) in [
        ("address", bundle(flipped_address, config, tls)),
        ("config hash", bundle(address, flipped_config, tls)),
        ("TLS key hash", bundle(address, config, flipped_tls)),
        // The fields keep their places: swapping the two hashes is another bundle.
        ("field order", bundle(address, tls, config)),
    ] {
        assert_ne!(other.report_data(), base, "a changed {what} left the report data unchanged");
        assert_eq!(other.report_data()[32..], [0u8; 32]);
    }
}

// ── Helpers ──

fn bundle(enclave_address: [u8; 20], config_sha256: [u8; 32], tls_public_key_sha256: [u8; 32]) -> AttestationBundle {
    AttestationBundle {
        enclave_address,
        config_sha256,
        tls_public_key_sha256,
        pq_public_key: None,
        encryption_key: None,
    }
}

fn unhex(hex: &str) -> Vec<u8> {
    hex::decode(hex.trim_start_matches("0x")).unwrap()
}
