//! Holders of three earlier releases, frozen as those releases send and read their messages (`Era`). Each one's
//! challenge, its request schema, which rejects any field it does not know, and its tags, digests and HPKE suite are
//! written out here, never read from the code under test. A change to either format therefore fails these tests as it
//! would fail the upgrade. The holder checks what its release checks of the successor: the request's quote over its
//! report data, and the standby key's signature. A holder from before hybrid signatures also checks the admission in
//! its schema, whose signer it recovers under its digest (`admitted_by`), and the handed-over key's confirmation on
//! ECDSA alone. A holder from before the encryption key checks the standby key's signature and the confirmation on
//! both halves.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use engine_core::eip712::{self, B256, Signature};
use engine_wire::{PqPublicKey, Signer, verify_hybrid};
use hpke::aead::ChaCha20Poly1305;
use hpke::kdf::HkdfSha256;
use hpke::kem::{X25519HkdfSha256, XWing};
use hpke::{Deserializable, OpModeS, Serializable};
use serde::Deserialize;
use sha2::Sha256;
use sha3::{Digest as _, Keccak256};

use super::super::*;
use crate::handover::assigned::Binding;
use crate::handover::tail::Tip;
use crate::secrets::SignedBundle;

/// The release a frozen holder runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(clippy::enum_variant_names, reason = "each era is named for the change that ended it")]
pub(in crate::handover::predecessor::tests) enum Era {
    /// From before X-Wing: DHKEM(X25519), keys with no ML-DSA-65 seed.
    BeforeXWing,
    /// From X-Wing and the hybrid identity to before hybrid signatures: X-Wing, keys with the ML-DSA-65 seed, and the
    /// standby key's and the confirmation's ECDSA halves alone. Its keys are key-set format 2, which has no X-Wing seed
    /// for the encryption key.
    BeforeHybridSignatures,
    /// From hybrid signatures to before the encryption key: X-Wing, keys of key-set format 2, and the standby key's
    /// signature, the confirmation and the acknowledgement on both halves.
    BeforeEncryptionKey,
}

/// The challenge the release before X-Wing reads: every field it knows, and no other.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "the fields hold the schema the successor parses")]
pub(in crate::handover::predecessor::tests) struct Challenge {
    pub nonce: String,
    #[serde(default)]
    pub standby: bool,
}

/// The request the release before X-Wing reads: every field it knows, and no other.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "the fields the tests do not read still hold the schema the holder parses")]
pub(in crate::handover::predecessor::tests) struct Request {
    pub public_key: String,
    /// Read from X-Wing on: the release before it refuses a request naming either (`hold` checks it named none).
    #[serde(default)]
    pub kem: Option<u16>,
    #[serde(default)]
    pub key_set: Option<u32>,
    pub config_sha256: String,
    #[serde(default)]
    pub log_tip: Option<u64>,
    #[serde(default)]
    pub tail: Option<Tip>,
    #[serde(default)]
    pub reads: String,
    #[serde(default)]
    pub secrets_only: bool,
    #[serde(default)]
    pub binding: Option<Binding>,
    #[serde(default)]
    pub standby_signature: Option<String>,
    #[serde(default)]
    pub admission: Option<serde_json::Value>,
    /// Read from hybrid signatures on: an earlier release rejects a request naming either (`hold_as` checks it named
    /// neither).
    #[serde(default)]
    pub signatures: Option<u32>,
    #[serde(default)]
    pub standby: Option<Standby>,
    pub evidence: serde_json::Value,
}

/// The standby key's signature on both halves, as the releases from hybrid signatures read it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::handover::predecessor::tests) struct Standby {
    pub key: String,
    pub pq_public_key: String,
    pub signature: String,
    pub pq_signature: String,
}

/// The admission the releases before hybrid signatures read: every field they know, and no other.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Admission {
    key: String,
    release: String,
    signature: String,
}

/// The key that signed `admission`, read in the schema of the releases before hybrid signatures and recovered under
/// their EIP-712 digest of `HandoverAdmission(address key,bytes32 release)` for `domain`; `None` for one whose fields
/// do not decode or whose signature recovers no key.
/// Panics on an admission those releases do not parse.
pub(in crate::handover::predecessor::tests) fn admitted_by(
    domain: CheckpointDomain,
    admission: &serde_json::Value,
) -> Option<AccountId> {
    let admission: Admission = serde_json::from_value(admission.clone()).expect("an admission the holder reads");
    let unhex = |text: &str| hex::decode(text.strip_prefix("0x").unwrap_or(text)).ok();
    let key: [u8; 20] = unhex(&admission.key)?.try_into().ok()?;
    let release: [u8; 32] = unhex(&admission.release)?.try_into().ok()?;
    let type_hash = Keccak256::digest(b"HandoverAdmission(address key,bytes32 release)");
    let mut key_word = [0u8; 32];
    key_word[12..].copy_from_slice(&key);
    let struct_hash = Keccak256::digest([type_hash.as_slice(), &key_word, &release].concat());
    let separator = eip712::domain(domain.chain_id, domain.vault).separator();
    let digest = Keccak256::digest([b"\x19\x01".as_slice(), separator.as_slice(), &struct_hash].concat());
    eip712::recover(&B256::from_slice(&digest), &admission.signature.parse().ok()?)
}

/// What the holder hands over: the keys, or the secrets alone.
pub(in crate::handover::predecessor::tests) enum Handed {
    /// The keys, and whether the holder waits for the confirmation and acknowledges it, as a take does.
    Keys(Box<KeySet>, bool),
    Secrets(SignedBundle),
}

/// The first half of report data: a SHA-256 over `tag`, the deployment and `parts`.
fn report_data(tag: &[u8], domain: CheckpointDomain, parts: &[&[u8]]) -> [u8; 64] {
    let mut hash = Sha256::new();
    hash.update(tag);
    hash.update(domain.chain_id.to_be_bytes());
    hash.update(domain.vault.0);
    for part in parts {
        hash.update(part);
    }
    let mut data = [0u8; 64];
    data[..32].copy_from_slice(&hash.finalize());
    data
}

/// A Keccak-256 over `tag`, the deployment and `request`, as the confirmations and a member's signature digest.
fn digest(tag: &[u8], domain: CheckpointDomain, request: &[u8; 64]) -> [u8; 32] {
    let mut hash = Keccak256::new();
    hash.update(tag);
    hash.update(domain.chain_id.to_be_bytes());
    hash.update(domain.vault.0);
    hash.update(request);
    hash.finalize().into()
}

/// Returns the report data that a request to `era`'s holder binds. It binds the request's kind, then its assignment,
/// then the standby key that signs it on both halves.
fn requested(era: Era, domain: CheckpointDomain, challenge: &[u8; 32], request: &Request) -> [u8; 64] {
    let public_key = hex::decode(&request.public_key).unwrap();
    let config = hex::decode(&request.config_sha256).unwrap();
    let reads = request.reads.as_bytes();
    let len = (reads.len() as u64).to_be_bytes();
    let (secrets, tail, keys): (&[u8], &[u8], &[u8]) = match era {
        Era::BeforeXWing => {
            (b"engine.handover.secrets-request.v1", b"engine.handover.request.v2", b"engine.handover.request.v3")
        }
        Era::BeforeHybridSignatures | Era::BeforeEncryptionKey => {
            (b"engine.handover.secrets-request.v2", b"engine.handover.tail-request.v2", b"engine.handover.request.v5")
        }
    };
    let data = match (&request.tail, request.secrets_only) {
        (_, true) => report_data(secrets, domain, &[challenge, &public_key, &config]),
        (Some(tip), false) => report_data(
            tail,
            domain,
            &[challenge, &public_key, &config, &tip.seq.to_be_bytes(), &tip.link.0, &len, reads],
        ),
        (None, false) => report_data(keys, domain, &[challenge, &public_key, &config, &len, reads]),
    };
    let data = match request.binding {
        Some(bound) => report_data(
            b"engine.handover.binding.v1",
            domain,
            &[
                &data,
                &bound.epoch.to_be_bytes(),
                &bound.turn.to_be_bytes(),
                &bound.position.to_be_bytes(),
                &bound.generation.to_be_bytes(),
            ],
        ),
        None => data,
    };
    // From hybrid signatures on, the report data binds the standby key and its ML-DSA-65 key's id.
    match &request.standby {
        Some(standby) => {
            let key = hex::decode(standby.key.strip_prefix("0x").unwrap_or(&standby.key)).unwrap();
            let pq_key_id = Keccak256::digest(BASE64.decode(&standby.pq_public_key).unwrap());
            report_data(b"engine.handover.standby.v1", domain, &[&data, &key, &pq_key_id])
        }
        None => data,
    }
}

/// HPKE base mode in `era`'s suite, DHKEM(X25519, HKDF-SHA256) before X-Wing and X-Wing from it, with HKDF-SHA256 and
/// ChaCha20-Poly1305: the encapsulated key and the ciphertext.
fn seal(era: Era, info: &[u8], public_key: &[u8], aad: &[u8], plaintext: &[u8]) -> (Vec<u8>, Vec<u8>) {
    match era {
        Era::BeforeXWing => seal_in::<X25519HkdfSha256>(info, public_key, aad, plaintext),
        Era::BeforeHybridSignatures | Era::BeforeEncryptionKey => seal_in::<XWing>(info, public_key, aad, plaintext),
    }
}

/// HPKE base mode under `K`, HKDF-SHA256 and ChaCha20-Poly1305.
fn seal_in<K: hpke::Kem>(info: &[u8], public_key: &[u8], aad: &[u8], plaintext: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let recipient = K::PublicKey::from_bytes(public_key).expect("a key of the holder's KEM");
    let (encapped, ciphertext) =
        hpke::single_shot_seal::<ChaCha20Poly1305, HkdfSha256, K>(&OpModeS::Base, &recipient, info, plaintext, aad)
            .unwrap();
    (encapped.to_bytes().to_vec(), ciphertext)
}

/// Holds one connection on `listener` as the release before X-Wing: a challenge asking for a standby signature, the
/// request read in that release's schema with its quote checked over that release's report data, the signature
/// checked to be `standby`'s where one is expected, and `handed` sealed and quoted under its tags, the confirmation
/// checked to be the handed-over key's where the holder waits for one. The request it read.
pub(in crate::handover::predecessor::tests) async fn hold(
    listener: TcpListener,
    domain: CheckpointDomain,
    standby: Option<AccountId>,
    handed: Handed,
) -> Request {
    hold_as(Era::BeforeXWing, listener, domain, standby, handed).await
}

/// `hold`, as `era`'s holder.
pub(in crate::handover::predecessor::tests) async fn hold_as(
    era: Era,
    listener: TcpListener,
    domain: CheckpointDomain,
    standby: Option<AccountId>,
    handed: Handed,
) -> Request {
    let (mut stream, _) = listener.accept().await.unwrap();
    let challenge = [0x5c; 32];
    let nonce = hex::encode(challenge);
    let message = match era {
        Era::BeforeXWing => serde_json::json!({ "nonce": nonce, "standby": true }),
        Era::BeforeHybridSignatures => {
            serde_json::json!({ "nonce": nonce, "standby": true, "kem": 0x647a, "key_set": 2 })
        }
        Era::BeforeEncryptionKey => {
            serde_json::json!({ "nonce": nonce, "standby": true, "kem": 0x647a, "key_set": 2, "signatures": 2 })
        }
    };
    send(&mut stream, &message).await.unwrap();
    let request: Request = receive(&mut stream).await.expect("a request the holder's release reads");
    match era {
        Era::BeforeXWing => assert_eq!((request.kem, request.key_set), (None, None), "fields it refuses"),
        Era::BeforeHybridSignatures if request.secrets_only => assert_eq!(request.kem, Some(0x647a)),
        Era::BeforeHybridSignatures => assert_eq!((request.kem, request.key_set), (Some(0x647a), Some(2))),
        Era::BeforeEncryptionKey => {
            assert_eq!((request.kem, request.key_set, request.signatures), (Some(0x647a), Some(2), Some(2)));
        }
    }
    if era != Era::BeforeEncryptionKey {
        assert!(request.signatures.is_none() && request.standby.is_none(), "fields it refuses");
    }
    let requested = requested(era, domain, &challenge, &request);
    let evidence: crate::handover::Evidence = serde_json::from_value(request.evidence.clone()).expect("evidence");
    evidence::verify(TeeProvider::Mock, &[], &evidence, &requested, None, None).expect("a quote over the request");
    let member = digest(b"engine.handover.member.v1", domain, &requested);
    match (standby, era) {
        (Some(standby), Era::BeforeEncryptionKey) => {
            let signed = request.standby.as_ref().expect("a standby signature on both halves");
            let pq = PqPublicKey::from_base64(&signed.pq_public_key).expect("an ML-DSA-65 key");
            let verified =
                verify_hybrid(&Signer::hybrid(standby.0, pq), &member, &signed.signature, Some(&signed.pq_signature));
            assert_eq!(verified, Ok(()), "signed on both halves by the member's standby key");
        }
        (Some(standby), _) => {
            let signature: Signature =
                request.standby_signature.as_deref().expect("a standby signature").parse().unwrap();
            let recovered = eip712::recover(&B256::from(member), &signature);
            assert_eq!(recovered, Some(standby), "signed by the member's standby key");
        }
        (None, _) => {}
    }
    // The admission's schema changed with hybrid signatures, and the holder from before the encryption key checks it
    // in the same way as this release's holder, which its own tests cover.
    if let (Some(admission), false) = (&request.admission, era == Era::BeforeEncryptionKey) {
        assert!(admitted_by(domain, admission).is_some(), "an admission whose signer the holder cannot recover");
    }
    let public_key = hex::decode(&request.public_key).unwrap();
    let quoting = Quoting { provider: TeeProvider::Mock, processor: None, kds_base: "https://kds.test" };
    let platform = Platform { launch_digest: RELEASE, policy: 0, tcb: 0 };
    let deployment = [domain.chain_id.to_be_bytes().as_slice(), &domain.vault.0].concat();
    let (info, keys_tag, secrets_tag): (&[u8], &[u8], &[u8]) = match era {
        Era::BeforeXWing => (b"engine.handover.v1", b"engine.handover.keys.v1", b"engine.handover.secrets.v1"),
        Era::BeforeHybridSignatures | Era::BeforeEncryptionKey => {
            (b"engine.handover.v2", b"engine.handover.keys.v2", b"engine.handover.secrets.v2")
        }
    };
    match handed {
        Handed::Keys(keys, confirms) => {
            let info = [info, &deployment].concat();
            // A release from before X-Wing holds keys with no ML-DSA seed, since its schema has no field for one. A
            // release from before hybrid signatures holds keys with no X-Wing seed, which is key-set format 2.
            let sent_keys = match era {
                Era::BeforeXWing => KeySet::clone(&keys).without_post_quantum(),
                Era::BeforeHybridSignatures | Era::BeforeEncryptionKey => KeySet::clone(&keys).without_encryption_key(),
            };
            let (encapped, ciphertext) =
                seal(era, &info, &public_key, &requested, &serde_json::to_vec(&sent_keys).unwrap());
            let sent = Sha256::digest([encapped.as_slice(), &ciphertext].concat());
            let bound = report_data(keys_tag, domain, &[&requested, &sent]);
            let evidence = evidence::produce(&quoting, &MockAttestor, &platform, bound).await.unwrap();
            let (encapped_key, ciphertext) = (hex::encode(encapped), hex::encode(ciphertext));
            send(&mut stream, &Reply::Keys { encapped_key, ciphertext, evidence }).await.unwrap();
            if confirms {
                let confirm: Confirm = receive(&mut stream).await.unwrap();
                let confirmed = digest(b"engine.handover.confirm.v1", domain, &requested);
                let enclave = keys.enclave_key().unwrap();
                let acknowledged = digest(b"engine.handover.confirmed.v1", domain, &requested);
                let reply = if era == Era::BeforeEncryptionKey {
                    let identity = Signer::hybrid(enclave.address(), enclave.pq_public_key().clone());
                    let verified =
                        verify_hybrid(&identity, &confirmed, &confirm.signature, confirm.pq_signature.as_deref());
                    assert_eq!(verified, Ok(()), "confirmed on both halves by the handed-over key");
                    let signed = enclave.sign_hybrid(acknowledged).unwrap();
                    Reply::Confirmed { signature: signed.ecdsa, pq_signature: Some(signed.pq) }
                } else {
                    let signature: Signature = confirm.signature.parse().expect("a signature");
                    let recovered = eip712::recover(&B256::from(confirmed), &signature);
                    assert_eq!(recovered, Some(AccountId(enclave.address())), "confirmed by the handed-over key");
                    Reply::Confirmed { signature: enclave.sign_digest(acknowledged), pq_signature: None }
                };
                send(&mut stream, &reply).await.unwrap();
            }
        }
        Handed::Secrets(signed) => {
            let info = [secrets_tag, &deployment].concat();
            let (encapped, ciphertext) = seal(era, &info, &public_key, &requested, &signed.to_bytes().unwrap());
            let sent = Sha256::digest([encapped.as_slice(), &ciphertext].concat());
            let bound = report_data(secrets_tag, domain, &[&requested, &sent]);
            let evidence = evidence::produce(&quoting, &MockAttestor, &platform, bound).await.unwrap();
            let (encapped_key, ciphertext) = (hex::encode(encapped), hex::encode(ciphertext));
            send(&mut stream, &Reply::Secrets { encapped_key, ciphertext, evidence }).await.unwrap();
        }
    }
    request
}
