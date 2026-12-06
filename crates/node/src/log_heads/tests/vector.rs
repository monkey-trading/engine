//! The hybrid log-head vector, `contracts/test/fixtures/log-heads-hybrid.json`, which Foundry's
//! `LogHeadsHybridVector.t.sol` posts, verifies and proves through `LogHeads`, `FaultProof` and the pinned
//! ML-DSA-65 verifier: a v1 head, a v2 head that latches a turn's assignment, an ordinary v2 head after it, and a v2
//! head naming another link at the latching head's seq, each signed with both halves under the test key 0x1234 with
//! the published development ML-DSA seed, `hybrid.json`'s pair: ML-DSA-65 over `engine.hybrid.v1 ‖ digest`, then
//! ECDSA over the digest bound to the ML-DSA half's keccak-256 (`hybrid_head_digest`, `LogHeads.hybridHeadDigest`).
//! ML-DSA signs hedged, so the vector is written once (`write_the_hybrid_log_head_vector`, ignored) and checked here:
//! its digests are the ones the node signs, and both halves verify under the pair it names.

use alloy::primitives::{Address, B256, U256, keccak256};
use engine_wire::{PqPublicKey, Signer};
use serde_json::{Value, json};

use crate::log_heads::{Head, HeadV2, Hold};
use crate::tee::EnclaveKey;

const CHAIN_ID: u64 = 31_337;
const VAULT: [u8; 20] = [0x11; 20];
const EPOCH: u64 = 1;

#[test]
fn the_vectors_digests_are_the_ones_the_node_signs_and_both_halves_verify() {
    let vector: Value = serde_json::from_str(&std::fs::read_to_string(path()).unwrap()).unwrap();
    let key = key();
    assert_eq!(text(&vector["signer"]), key.address_hex());
    let pq = PqPublicKey::from_bytes(&bytes(&vector["pqPublicKey"])).unwrap();
    assert_eq!(&pq, key.pq_public_key());
    assert_eq!(bytes(&vector["pqKeyId"]), pq.key_id());
    let signer = Signer::hybrid(key.address(), pq);

    for (name, digest) in digests() {
        let entry = &vector[name];
        assert_eq!(bytes(&entry["digest"]), digest, "{name}'s digest");
        let pq = bytes(&entry["pqSignature"]);
        let ecdsa = text(&entry["signature"]);
        let bound = hybrid_head_digest(digest, keccak256(&pq).0);
        assert_eq!(ecdsa, key.sign_digest(bound), "ECDSA signs the digest bound to the ML-DSA half, deterministically");
        assert!(ml_dsa_verifies(&signer, digest, &pq), "{name}'s ML-DSA half verifies over its digest");
    }
    let latching_pq = bytes(&vector["latching"]["pqSignature"]);
    let (_, conflicting) = digests()[3];
    assert!(!ml_dsa_verifies(&signer, conflicting, &latching_pq), "one head's ML-DSA signature is not another's");
}

#[test]
#[ignore = "writes contracts/test/fixtures/log-heads-hybrid.json; run once, as ML-DSA signs hedged"]
fn write_the_hybrid_log_head_vector() {
    let key = key();
    let signed = |digest: [u8; 32]| {
        let pq = decoded(&key.sign_hybrid(digest).unwrap().pq);
        let ecdsa = key.sign_digest(hybrid_head_digest(digest, keccak256(&pq).0));
        json!({
            "digest": hex32(digest),
            "signature": ecdsa,
            "pqSignature": format!("0x{}", hex::encode(pq)),
        })
    };
    let mut entries = serde_json::Map::new();
    for ((name, digest), fields) in digests().into_iter().zip(fields()) {
        let mut entry = signed(digest);
        for (field, value) in fields.as_object().unwrap() {
            entry[field] = value.clone();
        }
        entries.insert(name.to_owned(), entry);
    }
    let mut vector = json!({
        "description": "Hybrid log-head vector: a v1 head, a v2 head latching turn 20765's assignment at position 0, \
            an ordinary v2 head after it, and a v2 head naming another link at the latching head's seq, each signed by \
            the node's hybrid signer (ECDSA under test key 0x1234, ML-DSA-65 under the published development seed \
            0x43..43) for vault 0x11..11's signer epoch 1 on chain 31337. Written by engine-node's \
            write_the_hybrid_log_head_vector.",
        "chainId": CHAIN_ID,
        "vault": format!("0x{}", hex::encode(VAULT)),
        "epoch": EPOCH,
        "signer": key.address_hex(),
        "pqPublicKey": format!("0x{}", hex::encode(key.pq_public_key().as_bytes())),
        "pqKeyId": hex32(key.pq_public_key().key_id()),
    });
    for (name, entry) in entries {
        vector[name] = entry;
    }
    std::fs::write(path(), serde_json::to_string_pretty(&vector).unwrap() + "\n").unwrap();
}

/// The vector's file.
fn path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/test/fixtures/log-heads-hybrid.json")
}

// ── Helpers ──

/// `LogHeads.hybridHeadDigest`: the digest a head's ECDSA half signs, `digest` bound to its ML-DSA half's keccak-256.
fn hybrid_head_digest(digest: [u8; 32], pq_hash: [u8; 32]) -> [u8; 32] {
    keccak256([&b"engine.log-head.hybrid.v1"[..], &digest, &pq_hash].concat()).0
}

/// Whether `pq` is `signer`'s ML-DSA-65 half over `digest`: checked as `verify_hybrid` checks a pair whose ECDSA half
/// the test key signs over `digest` itself, so only the ML-DSA half decides.
fn ml_dsa_verifies(signer: &Signer, digest: [u8; 32], pq: &[u8]) -> bool {
    let ecdsa = key().sign_digest(digest);
    engine_wire::verify_hybrid(signer, &digest, &ecdsa, Some(&engine_wire::encode_pq_signature(pq))).is_ok()
}

/// The vector's key: test scalar 0x1234, with the published development ML-DSA seed.
fn key() -> EnclaveKey {
    let mut scalar = [0; 32];
    scalar[30..].copy_from_slice(&[0x12, 0x34]);
    EnclaveKey::from_secret(&scalar)
}

fn word(value: u64) -> B256 {
    B256::from(U256::from(value))
}

/// The v1 head: seq 7 at link 0x…07, the first of its epoch.
const V1: (u64, u64) = (7, 7);

/// A v2 head binding turn 20765's assignment at position 0 on release 0x…72 in generation 9, signed at
/// `signed_at`, at `seq` with link `link` extending `parent`.
fn v2(seq: u64, link: B256, parent: Option<Head>, signed_at: u64) -> HeadV2 {
    HeadV2 {
        head: Head { seq, link },
        parent,
        turn: 20_765,
        position: 0,
        release: word(0x72),
        generation: 9,
        stamp: signed_at - 250,
        signed_at,
        hold: Hold::Live,
        confirmer: Address::repeat_byte(0x22),
        block_number: 0,
        block_hash: B256::ZERO,
    }
}

/// The three v2 heads: one latching the assignment, the first post of the epoch's v2 heads extending the v1 head; an
/// ordinary one 70 s later extending it; and one naming another link at the latching head's seq.
fn heads_v2() -> [HeadV2; 3] {
    let v1 = Head { seq: V1.0, link: word(V1.1) };
    let latching = v2(42, word(0x2a), Some(v1), 1_794_123_456_789);
    let ordinary = v2(43, word(0x2b), Some(latching.head), latching.signed_at + 70_000);
    let conflicting = v2(42, word(0xbad), Some(v1), latching.signed_at + 1);
    [latching, ordinary, conflicting]
}

/// Each entry's name and the digest the node signs for it.
fn digests() -> [(&'static str, [u8; 32]); 4] {
    let vault = Address::from(VAULT);
    let v1 = crate::tee::log_head_digest(CHAIN_ID, &VAULT, EPOCH, V1.0, &word(V1.1).0, 0, &[0; 32]);
    let [latching, ordinary, conflicting] = heads_v2().map(|head| head.digest(CHAIN_ID, vault, EPOCH));
    [("v1", v1), ("latching", latching), ("ordinary", ordinary), ("conflicting", conflicting)]
}

/// Each entry's fields, in `digests`' order, as `LogHeads` takes them.
fn fields() -> [Value; 4] {
    let v1 = json!({ "seq": V1.0, "link": format!("{:#x}", word(V1.1)), "parentSeq": 0, "parentLink": hex32([0; 32]) });
    let [latching, ordinary, conflicting] = heads_v2().map(|head| {
        let parent = head.parent.unwrap_or_default();
        json!({
            "seq": head.head.seq,
            "link": format!("{:#x}", head.head.link),
            "parentSeq": parent.seq,
            "parentLink": format!("{:#x}", parent.link),
            "turn": head.turn,
            "position": head.position,
            "release": format!("{:#x}", head.release),
            "generation": head.generation,
            "stamp": head.stamp,
            "signedAt": head.signed_at,
            "hold": head.hold.code(),
            "confirmer": format!("{:#x}", head.confirmer),
            "blockNumber": head.block_number,
            "blockHash": format!("{:#x}", head.block_hash),
        })
    });
    [v1, latching, ordinary, conflicting]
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
