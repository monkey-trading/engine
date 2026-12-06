//! A holder from before X-Wing, frozen as the release before it sends and reads its messages. Its challenge, its request
//! schema, which refuses any field it does not know, and its tags, digests and HPKE suite are written out here, never
//! read from the code under test, so a change to the classical format fails these tests as it would fail the upgrade.
//! It checks what that release checks of the successor: the request's quote over its report data, the standby
//! signature, and the confirmation by the handed-over key.

use engine_core::eip712::{self, B256, Signature};
use hpke::aead::ChaCha20Poly1305;
use hpke::kdf::HkdfSha256;
use hpke::kem::X25519HkdfSha256;
use hpke::{Deserializable, OpModeS, Serializable};
use serde::Deserialize;
use sha2::Sha256;
use sha3::{Digest as _, Keccak256};

use super::super::*;
use crate::handover::assigned::Binding;
use crate::handover::tail::Tip;
use crate::secrets::SignedBundle;

/// The challenge the release before X-Wing reads: every field it knows, and no other.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "the fields hold the schema the successor parses")]
pub(super) struct Challenge {
    pub nonce: String,
    #[serde(default)]
    pub standby: bool,
}

/// The request the release before X-Wing reads: every field it knows, and no other.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "the fields the tests do not read still hold the schema the holder parses")]
pub(super) struct Request {
    pub public_key: String,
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
    pub evidence: serde_json::Value,
}

/// What the holder hands over: the keys, or the secrets alone.
pub(super) enum Handed {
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

/// The report data a request binds, by its kind, then its assignment.
fn requested(domain: CheckpointDomain, challenge: &[u8; 32], request: &Request) -> [u8; 64] {
    let public_key = hex::decode(&request.public_key).unwrap();
    let config = hex::decode(&request.config_sha256).unwrap();
    let reads = request.reads.as_bytes();
    let len = (reads.len() as u64).to_be_bytes();
    let data = match (&request.tail, request.secrets_only) {
        (_, true) => report_data(b"engine.handover.secrets-request.v1", domain, &[challenge, &public_key, &config]),
        (Some(tip), false) => report_data(
            b"engine.handover.request.v2",
            domain,
            &[challenge, &public_key, &config, &tip.seq.to_be_bytes(), &tip.link.0, &len, reads],
        ),
        (None, false) => {
            report_data(b"engine.handover.request.v3", domain, &[challenge, &public_key, &config, &len, reads])
        }
    };
    match request.binding {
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
    }
}

/// HPKE base mode in the release before X-Wing's suite, DHKEM(X25519, HKDF-SHA256), HKDF-SHA256 and
/// ChaCha20-Poly1305: the encapsulated key and the ciphertext.
fn seal(info: &[u8], public_key: &[u8], aad: &[u8], plaintext: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let recipient = <X25519HkdfSha256 as hpke::Kem>::PublicKey::from_bytes(public_key).expect("an X25519 key");
    let (encapped, ciphertext) = hpke::single_shot_seal::<ChaCha20Poly1305, HkdfSha256, X25519HkdfSha256>(
        &OpModeS::Base,
        &recipient,
        info,
        plaintext,
        aad,
    )
    .unwrap();
    (encapped.to_bytes().to_vec(), ciphertext)
}

/// Holds one connection on `listener` as the release before X-Wing: a challenge asking for a standby signature, the
/// request read in that release's schema with its quote checked over that release's report data, the signature
/// checked to be `standby`'s where one is expected, and `handed` sealed and quoted under its tags, the confirmation
/// checked to be the handed-over key's where the holder waits for one. The request it read.
pub(super) async fn hold(
    listener: TcpListener,
    domain: CheckpointDomain,
    standby: Option<AccountId>,
    handed: Handed,
) -> Request {
    let (mut stream, _) = listener.accept().await.unwrap();
    let challenge = [0x5c; 32];
    send(&mut stream, &serde_json::json!({ "nonce": hex::encode(challenge), "standby": true })).await.unwrap();
    let request: Request = receive(&mut stream).await.expect("a request the release before X-Wing reads");
    let requested = requested(domain, &challenge, &request);
    let evidence: crate::handover::Evidence = serde_json::from_value(request.evidence.clone()).expect("evidence");
    evidence::verify(TeeProvider::Mock, &[], &evidence, &requested, None, None).expect("a quote over the request");
    if let Some(standby) = standby {
        let signature: Signature = request.standby_signature.as_deref().expect("a standby signature").parse().unwrap();
        let member = B256::from(digest(b"engine.handover.member.v1", domain, &requested));
        assert_eq!(eip712::recover(&member, &signature), Some(standby), "signed by the member's standby key");
    }
    let public_key = hex::decode(&request.public_key).unwrap();
    let quoting = Quoting { provider: TeeProvider::Mock, processor: None, kds_base: "https://kds.test" };
    let platform = Platform { launch_digest: RELEASE, policy: 0, tcb: 0 };
    let deployment = [domain.chain_id.to_be_bytes().as_slice(), &domain.vault.0].concat();
    match handed {
        Handed::Keys(keys, confirms) => {
            let info = [b"engine.handover.v1".as_slice(), &deployment].concat();
            // A release from before X-Wing holds keys from before the ML-DSA seed, which its schema has no field for.
            let sent_keys = serde_json::to_vec(&KeySet::clone(&keys).without_post_quantum()).unwrap();
            let (encapped, ciphertext) = seal(&info, &public_key, &requested, &sent_keys);
            let sent = Sha256::digest([encapped.as_slice(), &ciphertext].concat());
            let bound = report_data(b"engine.handover.keys.v1", domain, &[&requested, &sent]);
            let evidence = evidence::produce(&quoting, &MockAttestor, &platform, bound).await.unwrap();
            let (encapped_key, ciphertext) = (hex::encode(encapped), hex::encode(ciphertext));
            send(&mut stream, &Reply::Keys { encapped_key, ciphertext, evidence }).await.unwrap();
            if confirms {
                let confirm: Confirm = receive(&mut stream).await.unwrap();
                let confirmed = B256::from(digest(b"engine.handover.confirm.v1", domain, &requested));
                let signature: Signature = confirm.signature.parse().expect("a signature");
                let signer = AccountId(keys.enclave_key().unwrap().address());
                assert_eq!(eip712::recover(&confirmed, &signature), Some(signer), "confirmed by the handed-over key");
                let acknowledged = digest(b"engine.handover.confirmed.v1", domain, &requested);
                let signature = keys.enclave_key().unwrap().sign_digest(acknowledged);
                send(&mut stream, &Reply::Confirmed { signature }).await.unwrap();
            }
        }
        Handed::Secrets(signed) => {
            let info = [b"engine.handover.secrets.v1".as_slice(), &deployment].concat();
            let (encapped, ciphertext) = seal(&info, &public_key, &requested, &signed.to_bytes().unwrap());
            let sent = Sha256::digest([encapped.as_slice(), &ciphertext].concat());
            let bound = report_data(b"engine.handover.secrets.v1", domain, &[&requested, &sent]);
            let evidence = evidence::produce(&quoting, &MockAttestor, &platform, bound).await.unwrap();
            let (encapped_key, ciphertext) = (hex::encode(encapped), hex::encode(ciphertext));
            send(&mut stream, &Reply::Secrets { encapped_key, ciphertext, evidence }).await.unwrap();
        }
    }
    request
}
