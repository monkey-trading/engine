//! The hybrid standby vouch vector, `contracts/test/fixtures/standby-vouch-hybrid.json`, which Foundry's
//! `StandbyVouchHybridVector.t.sol` checks against the schedule's digest, the key store's on-chain expansion and the
//! pinned ML-DSA-65 verifier: a vouch for a fresh standby key pair, signed with both halves by the test key 0x1234 with
//! the published development ML-DSA seed, over the `engine.standby-vouch.v2` digest naming the standby key's PQ key id
//! and its blob's code hashes as the node computes them. ML-DSA signs hedged, so the vector is written once
//! (`write_the_hybrid_standby_vouch_vector`, ignored) and checked here: its digest and code hashes are the ones the
//! node computes, and both halves verify under the voucher's pair.

use alloy::primitives::Address;
use engine_core::types::AccountId;
use engine_wire::{PqPublicKey, Signer};
use serde_json::{Value, json};

use crate::standby_key::chain::StandbyDomain;
use crate::standby_key::vouch::{Pair, vouch_digest};
use crate::tee::EnclaveKey;

const DOMAIN: StandbyDomain = StandbyDomain {
    chain_id: 31_337,
    vault: Address::repeat_byte(0x11),
    registry: Address::repeat_byte(0x22),
    schedule: Address::repeat_byte(0x33),
};
const CANDIDATE: AccountId = AccountId([0x44; 20]);
const RELEASE: [u8; 32] = [0x66; 32];
const NONCE: u64 = 7;
const EXPIRY: u64 = 1_800_000_000;

#[test]
fn the_vectors_digest_and_code_hashes_are_the_nodes_and_both_halves_verify() {
    let vector: Value = serde_json::from_str(&std::fs::read_to_string(path()).unwrap()).unwrap();
    let voucher = voucher();
    assert_eq!(text(&vector["voucher"]), voucher.address_hex());
    assert_eq!(bytes(&vector["voucherPqPublicKey"]), voucher.pq_public_key().as_bytes());
    let standby = PqPublicKey::from_bytes(&bytes(&vector["pqPublicKey"])).unwrap();
    assert_eq!(bytes(&vector["pqKeyId"]), standby.key_id());
    let code_hashes = engine_wire::pq_blob::code_hashes(&standby);
    assert_eq!(bytes(&vector["codeHash0"]), code_hashes[0], "half 0's code hash is the node's");
    assert_eq!(bytes(&vector["codeHash1"]), code_hashes[1], "half 1's code hash is the node's");
    let key: AccountId = text(&vector["key"]).parse().unwrap();
    let pair = Pair { key, pq_key_id: standby.key_id(), code_hashes };
    let digest = vouch_digest(&DOMAIN, CANDIDATE, &pair, RELEASE, NONCE, EXPIRY);
    assert_eq!(bytes(&vector["digest"]), digest, "the digest is the node's");

    let ecdsa = text(&vector["signature"]);
    assert_eq!(ecdsa, voucher.sign_digest(digest), "ECDSA signs the digest itself, deterministically");
    let pq = engine_wire::encode_pq_signature(&bytes(&vector["pqSignature"]));
    let identity = Signer::hybrid(voucher.address(), voucher.pq_public_key().clone());
    engine_wire::verify_hybrid(&identity, &digest, &ecdsa, Some(&pq)).unwrap();
    // The vouch pairs the key with its own ML-DSA-65 key alone: another key's id moves the digest.
    let other = Pair { pq_key_id: EnclaveKey::generate().pq_public_key().key_id(), ..pair };
    let moved = vouch_digest(&DOMAIN, CANDIDATE, &other, RELEASE, NONCE, EXPIRY);
    assert!(engine_wire::verify_hybrid(&identity, &moved, &voucher.sign_digest(moved), Some(&pq)).is_err());
}

#[test]
#[ignore = "writes contracts/test/fixtures/standby-vouch-hybrid.json; run once, as ML-DSA signs hedged"]
fn write_the_hybrid_standby_vouch_vector() {
    let (voucher, standby) = (voucher(), EnclaveKey::generate());
    let pq = standby.pq_public_key();
    let code_hashes = engine_wire::pq_blob::code_hashes(pq);
    let pair = Pair { key: AccountId(standby.address()), pq_key_id: pq.key_id(), code_hashes };
    let digest = vouch_digest(&DOMAIN, CANDIDATE, &pair, RELEASE, NONCE, EXPIRY);
    let signed = voucher.sign_hybrid(digest).unwrap();
    let vector = json!({
        "description": "Hybrid standby vouch vector: a vouch for a fresh standby key pair of candidate 0x44..44 on \
            release 0x66..66, nonce 7, expiring at 1800000000, under vault 0x11..11, registry 0x22..22 and schedule \
            0x33..33 on chain 31337, signed by the node's hybrid signer (ECDSA under test key 0x1234, ML-DSA-65 under \
            the published development seed 0x43..43) over the engine.standby-vouch.v2 digest naming the standby key's \
            PQ key id and its blob's code hashes. Written by engine-node's write_the_hybrid_standby_vouch_vector.",
        "chainId": DOMAIN.chain_id,
        "vault": format!("{:#x}", DOMAIN.vault),
        "registry": format!("{:#x}", DOMAIN.registry),
        "schedule": format!("{:#x}", DOMAIN.schedule),
        "candidate": format!("0x{}", hex::encode(CANDIDATE.0)),
        "key": format!("0x{}", hex::encode(standby.address())),
        "pqPublicKey": format!("0x{}", hex::encode(pq.as_bytes())),
        "pqKeyId": hex32(pq.key_id()),
        "codeHash0": hex32(code_hashes[0]),
        "codeHash1": hex32(code_hashes[1]),
        "release": hex32(RELEASE),
        "nonce": NONCE,
        "expiry": EXPIRY,
        "digest": hex32(digest),
        "voucher": voucher.address_hex(),
        "voucherPqPublicKey": format!("0x{}", hex::encode(voucher.pq_public_key().as_bytes())),
        "voucherPqKeyId": hex32(voucher.pq_public_key().key_id()),
        "signature": signed.ecdsa,
        "pqSignature": format!("0x{}", hex::encode(engine_wire::decode_pq_signature(&signed.pq).unwrap())),
    });
    std::fs::write(path(), serde_json::to_string_pretty(&vector).unwrap() + "\n").unwrap();
}

/// The vector's file.
fn path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/test/fixtures/standby-vouch-hybrid.json")
}

// ── Helpers ──

/// The vector's voucher: test scalar 0x1234, with the published development ML-DSA seed.
fn voucher() -> EnclaveKey {
    let mut scalar = [0; 32];
    scalar[30..].copy_from_slice(&[0x12, 0x34]);
    EnclaveKey::from_secret(&scalar)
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
