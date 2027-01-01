//! This module builds and checks the watcher-status vectors, `watcher_statuses`. Each vector holds a watcher's signed
//! status (`engine_wire::watcher`), the pair that a deployment lists the watcher under, and what `verify_status` gives.
//! When the status verifies, the vector also holds the state that `health` gives at a reader's time. Every signature is
//! deterministic, so `build` makes the vectors again from the keys the file names and this module's cases. The replay
//! requires the file to hold exactly what `build` makes. `write_the_watcher_vectors` (ignored) writes them.

use engine_wire::watcher::{
    CheckStatus, Health, Position, Providers, STATUS_VERSION, StatusError, StatusSigner, WatcherStatus, health,
    status_digest, verify_status,
};
use engine_wire::watcher::{ListedWatcher, Proving};
use serde::Serialize;

use super::*;

/// When each status is signed, and the reader's time and head for a fresh one.
const SIGNED_AT_MS: u64 = 1_800_000_000_000;
/// The deployment that each status names and each reader serves, and another vault.
const CHAIN_ID: u64 = 31337;
const VAULT: &str = "0x5fbdb2315678afecb367f032d93f642f64180aa3";
const VAULT_ELSEWHERE: &str = "0x00000000000000000000000000000000000000f1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WatcherStatusVector {
    name: String,
    /// The pair the deployment lists the watcher under, its address and its ML-DSA-65 key id, and the deployment the
    /// reader serves, its chain and vault.
    address: String,
    pq_key_id: String,
    chain_id: u64,
    vault: String,
    /// The answer's body, and the values of `X-Watcher-Signature` and `X-Watcher-Signature-PQ`.
    body: String,
    digest: String,
    signature: String,
    pq_signature: String,
    /// The error's name for a status that does not verify (`kind`), or none.
    error: Option<String>,
    /// For a status that verifies: the reader's time, the stamp of the head it knows, and the state `health` gives.
    now_ms: Option<u64>,
    head_stamp_ms: Option<u64>,
    health: Option<Health>,
}

#[test]
fn the_watcher_vectors_are_what_the_keys_and_cases_make() {
    let vectors = vectors();
    let built = build(&vectors);
    assert_eq!(vectors.watcher_statuses, built, "watcher_statuses");
    for v in &built {
        let listed = ListedWatcher {
            address: bytes(&v.address),
            pq_key_id: bytes(&v.pq_key_id),
            chain_id: v.chain_id,
            vault: bytes(&v.vault),
        };
        assert_eq!(hex0x(&status_digest(v.body.as_bytes())), v.digest, "{}", v.name);
        match verify_status(v.body.as_bytes(), &v.signature, &v.pq_signature, &listed) {
            Ok(status) => {
                assert_eq!(v.error, None, "{}", v.name);
                let (now, head) = (v.now_ms.unwrap(), v.head_stamp_ms.unwrap());
                assert_eq!(Some(health(&status, now, head)), v.health, "{}", v.name);
            }
            Err(error) => assert_eq!(v.error.as_deref(), Some(status_kind(&error)), "{}", v.name),
        }
    }
    let states: Vec<&str> = built.iter().filter_map(|v| v.health.as_ref()).map(state).collect();
    for wanted in ["healthy", "behind", "silent"] {
        assert!(states.contains(&wanted), "no vector is {wanted}");
    }
    for wanted in ["other_address", "other_key", "other_deployment", "signature", "version", "malformed"] {
        assert!(built.iter().any(|v| v.error.as_deref() == Some(wanted)), "no vector fails as {wanted}");
    }
}

#[test]
#[ignore = "writes tests/vectors.json"]
fn write_the_watcher_vectors() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors.json");
    let mut file: serde_json::Value = serde_json::from_str(VECTORS).unwrap();
    file["watcher_statuses"] = serde_json::to_value(build(&vectors())).unwrap();
    std::fs::write(path, serde_json::to_string_pretty(&file).unwrap() + "\n").unwrap();
}

/// The watcher vectors the file's keys make.
fn build(vectors: &Vectors) -> Vec<WatcherStatusVector> {
    let (signing, pq) = (key(&vectors.private_key), pq_key(&vectors.pq_seed));
    let (other, other_pq) = (key(&vectors.other_private_key), pq_key(&vectors.other_pq_seed));
    let public = PqPublicKey::from_base64(&vectors.pq_public_key).expect("an ML-DSA-65 key");
    let other_public = PqPublicKey::from_bytes(&other_pq.verifying_key().encode()).expect("an ML-DSA-65 key");
    let listed = (vectors.signer.to_lowercase(), hex0x(&public.key_id()));
    let status = WatcherStatus {
        version: STATUS_VERSION,
        signer: StatusSigner { address: listed.0.clone(), pq_public_key: public.to_base64() },
        release: "0.1.0".to_owned(),
        chain_id: CHAIN_ID,
        vault: VAULT.to_owned(),
        signed_at_ms: SIGNED_AT_MS,
        copy: Some(Position { seq: 1_200, stamp_ms: SIGNED_AT_MS - 2_000 }),
        operator_head_seq: Some(1_201),
        checkpoint: None,
        checks: vec![CheckStatus { name: "follow".to_owned(), working: true, detail: None }],
        providers: Providers { total: 3, majority: true },
        proving: Some(Proving {
            account: "0x7070707070707070707070707070707070707070".to_owned(),
            balance_wei: "50000000000000000".to_owned(),
            needed_wei: "10000000000000000".to_owned(),
        }),
    };
    let body = |status: &WatcherStatus| serde_json::to_string(status).unwrap();
    let starved = WatcherStatus { providers: Providers { total: 3, majority: false }, ..status.clone() };
    let failing = WatcherStatus {
        checks: vec![CheckStatus {
            name: "follow".to_owned(),
            working: false,
            detail: Some("no operator served the stream".to_owned()),
        }],
        ..status.clone()
    };
    let other_version = body(&status).replacen(r#""version":1"#, r#""version":2"#, 1);
    let altered = body(&status).replacen(r#""release":"0.1.0""#, r#""release":"0.1.1""#, 1);
    let fresh = Some((SIGNED_AT_MS + 1_000, SIGNED_AT_MS));
    let cases: Vec<Case> = vec![
        Case::signed("a fresh status", body(&status), fresh),
        Case::signed("a status two intervals old", body(&status), Some((SIGNED_AT_MS + 60_001, SIGNED_AT_MS + 60_001))),
        Case::signed(
            "a copy that trails the head",
            body(&status),
            Some((SIGNED_AT_MS + 1_000, SIGNED_AT_MS + 700_000)),
        ),
        Case::signed("providers with no majority", body(&starved), fresh),
        Case::signed("a failing check", body(&failing), fresh),
        Case {
            listed_address: Some("0x1111111111111111111111111111111111111111".into()),
            ..Case::signed("another address listed", body(&status), None)
        },
        Case {
            listed_key_id: Some(hex0x(&other_public.key_id())),
            ..Case::signed("another key listed", body(&status), None)
        },
        Case { ecdsa_by_other: true, ..Case::signed("the ECDSA half by another key", body(&status), None) },
        Case { pq_by_other: true, ..Case::signed("the ML-DSA half by another key", body(&status), None) },
        Case { served: Some(altered), ..Case::signed("a body changed after signing", body(&status), None) },
        Case { listed_chain: Some(1), ..Case::signed("a status for another chain", body(&status), None) },
        Case {
            listed_vault: Some(VAULT_ELSEWHERE.to_owned()),
            ..Case::signed("a status for another vault", body(&status), None)
        },
        Case::signed("another version", other_version, None),
        Case::signed("no status", "{}".to_owned(), None),
    ];
    cases
        .into_iter()
        .map(|case| {
            let digest = status_digest(case.signed.as_bytes());
            let signature = sign(if case.ecdsa_by_other { &other } else { &signing }, digest);
            let pq_signature = sign_pq(if case.pq_by_other { &other_pq } else { &pq }, digest);
            let address = case.listed_address.unwrap_or_else(|| listed.0.clone());
            let pq_key_id = case.listed_key_id.unwrap_or_else(|| listed.1.clone());
            let chain_id = case.listed_chain.unwrap_or(CHAIN_ID);
            let vault = case.listed_vault.unwrap_or_else(|| VAULT.to_owned());
            let served = case.served.unwrap_or(case.signed);
            let listed = ListedWatcher {
                address: bytes(&address),
                pq_key_id: bytes(&pq_key_id),
                chain_id,
                vault: bytes(&vault),
            };
            let (error, now_ms, head_stamp_ms, health) =
                match verify_status(served.as_bytes(), &signature, &pq_signature, &listed) {
                    Ok(status) => {
                        let (now, head) = case.read.expect("a status that verifies is read at a time");
                        (None, Some(now), Some(head), Some(health(&status, now, head)))
                    }
                    Err(error) => (Some(status_kind(&error).to_owned()), None, None, None),
                };
            WatcherStatusVector {
                name: case.name.to_owned(),
                address,
                pq_key_id,
                chain_id,
                vault,
                digest: hex0x(&status_digest(served.as_bytes())),
                body: served,
                signature,
                pq_signature,
                error,
                now_ms,
                head_stamp_ms,
                health,
            }
        })
        .collect()
}

/// A vector's case: the body signed, what the answer serves, the pair and deployment listed and the keys that sign it.
struct Case {
    name: &'static str,
    signed: String,
    /// The body served, when not the one signed.
    served: Option<String>,
    listed_address: Option<String>,
    listed_key_id: Option<String>,
    listed_chain: Option<u64>,
    listed_vault: Option<String>,
    ecdsa_by_other: bool,
    pq_by_other: bool,
    /// The reader's time and head, for a status that verifies.
    read: Option<(u64, u64)>,
}

impl Case {
    /// `signed`, served as signed by the listed pair and read at `read`.
    fn signed(name: &'static str, signed: String, read: Option<(u64, u64)>) -> Self {
        Self {
            name,
            signed,
            served: None,
            listed_address: None,
            listed_key_id: None,
            listed_chain: None,
            listed_vault: None,
            ecdsa_by_other: false,
            pq_by_other: false,
            read,
        }
    }
}

/// The vectors' name for a status that does not verify.
fn status_kind(error: &StatusError) -> &'static str {
    match error {
        StatusError::Malformed(_) => "malformed",
        StatusError::Version(_) => "version",
        StatusError::OtherAddress => "other_address",
        StatusError::OtherKey => "other_key",
        StatusError::OtherDeployment { .. } => "other_deployment",
        StatusError::Signature(_) => "signature",
    }
}

/// The name of a state.
fn state(health: &Health) -> &'static str {
    match health {
        Health::Healthy => "healthy",
        Health::Behind { .. } => "behind",
        Health::Silent { .. } => "silent",
        Health::Unverified { .. } => "unverified",
    }
}
