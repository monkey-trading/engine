//! The hybrid vault vector, `contracts/test/fixtures/hybrid.json`, which Foundry's `HybridVector.t.sol` posts
//! and pays through the vault and the pinned ML-DSA-65 verifier: a first checkpoint at the root of
//! `contracts/test/fixtures/withdrawal.json`, and that file's withdrawal, each signed by `sign_hybrid` under the
//! test key 0x1234 with the published development ML-DSA seed. ML-DSA signs hedged, so the vector is written
//! once (`write_the_hybrid_vault_vector`, ignored) and checked here: its digests are the ones the node signs,
//! and both halves verify under the pair it names.

use engine_wire::{PqPublicKey, Signer};
use serde_json::{Value, json};

use super::*;
use crate::log::CheckpointParent;
use crate::withdrawals;

const VECTOR: &str = include_str!("../../../../contracts/test/fixtures/hybrid.json");

#[test]
fn the_vectors_digests_are_the_ones_the_node_signs_and_both_halves_verify() {
    let vector: Value = serde_json::from_str(VECTOR).unwrap();
    let key = key();
    assert_eq!(text(&vector["signer"]), key.address_hex());
    let pq = PqPublicKey::from_bytes(&bytes(&vector["pqPublicKey"])).unwrap();
    assert_eq!(&pq, key.pq_public_key());
    assert_eq!(bytes(&vector["pqKeyId"]), pq.key_id());
    let signer = Signer::hybrid(key.address(), pq);

    let (checkpoint, withdrawal) = digests();
    let signed = [(&vector["checkpoint"], checkpoint), (&vector["withdrawal"], withdrawal)];
    for (entry, digest) in signed {
        assert_eq!(bytes(&entry["digest"]), digest);
        let ecdsa = text(&entry["signature"]);
        assert_eq!(ecdsa, key.sign_digest(digest), "ECDSA signs deterministically");
        let pq = engine_wire::encode_pq_signature(&bytes(&entry["pqSignature"]));
        engine_wire::verify_hybrid(&signer, &digest, &ecdsa, Some(&pq)).unwrap();
    }
    let checkpoint_pq = engine_wire::encode_pq_signature(&bytes(&vector["checkpoint"]["pqSignature"]));
    let ecdsa = text(&vector["withdrawal"]["signature"]);
    assert!(
        engine_wire::verify_hybrid(&signer, &withdrawal, &ecdsa, Some(&checkpoint_pq)).is_err(),
        "the checkpoint's ML-DSA signature is not the withdrawal's"
    );
}

#[test]
#[ignore = "writes contracts/test/fixtures/hybrid.json; run once, as ML-DSA signs hedged"]
fn write_the_hybrid_vault_vector() {
    let key = key();
    let (checkpoint, withdrawal) = digests();
    let (withdrawal_vector, fields) = withdrawals::tests::vector();
    let signed = |digest: [u8; 32]| {
        let signature = key.sign_hybrid(digest).unwrap();
        json!({
            "digest": hex32(digest),
            "signature": signature.ecdsa,
            "pqSignature": format!("0x{}", hex::encode(decoded(&signature.pq))),
        })
    };
    let (seq, root) = (checkpoint_seq(&fields), checkpoint_root(&fields));
    let mut checkpoint_entry = signed(checkpoint);
    let fields_of = json!({
        "seq": seq,
        "root": hex32(root),
        "hasParent": false,
        "parentSeq": 0,
        "parentRoot": hex32([0; 32]),
    });
    for (name, value) in fields_of.as_object().unwrap() {
        checkpoint_entry[name] = value.clone();
    }
    let vector = json!({
        "description": "Hybrid vault vector: the first checkpoint at withdrawal.json's root, and withdrawal.json's \
            withdrawal, each signed by the node's hybrid signer (ECDSA under test key 0x1234, ML-DSA-65 under the \
            published development seed 0x43..43). Written by engine-node's write_the_hybrid_vault_vector.",
        "chainId": withdrawal_vector.chain_id,
        "vault": format!("0x{}", hex::encode(withdrawal_vector.vault.0)),
        "signer": key.address_hex(),
        "pqPublicKey": format!("0x{}", hex::encode(key.pq_public_key().as_bytes())),
        "pqKeyId": hex32(key.pq_public_key().key_id()),
        "checkpoint": checkpoint_entry,
        "withdrawal": signed(withdrawal),
    });
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/test/fixtures/hybrid.json");
    std::fs::write(path, serde_json::to_string_pretty(&vector).unwrap() + "\n").unwrap();
}

// ── Helpers ──

/// The vector's key: test scalar 0x1234, with the published development ML-DSA seed.
fn key() -> EnclaveKey {
    let mut scalar = [0; 32];
    scalar[30..].copy_from_slice(&[0x12, 0x34]);
    EnclaveKey::from_secret(&scalar)
}

/// The digests the node signs for the vector's checkpoint and for `withdrawal.json`'s withdrawal.
fn digests() -> ([u8; 32], [u8; 32]) {
    let (withdrawal, fields) = withdrawals::tests::vector();
    let parent = CheckpointParent { has_checkpoint: false, seq: 0, root: B256::ZERO };
    let checkpoint = checkpoint_digest_v2(
        withdrawal.chain_id,
        &withdrawal.vault.0,
        checkpoint_seq(&fields),
        &checkpoint_root(&fields),
        parent,
    );
    (checkpoint, withdrawals::digest(&withdrawal).unwrap().0)
}

fn checkpoint_seq(fields: &Value) -> u64 {
    fields["checkpointSeq"].as_u64().unwrap()
}

fn checkpoint_root(fields: &Value) -> [u8; 32] {
    bytes(&fields["root"]).try_into().unwrap()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}

fn bytes(value: &Value) -> Vec<u8> {
    hex::decode(value.as_str().unwrap().trim_start_matches("0x")).unwrap()
}

fn hex32(bytes: [u8; 32]) -> String {
    format!("0x{}", hex::encode(bytes))
}

fn decoded(pq: &str) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(pq).unwrap()
}
