//! A follower fixes the operator's ML-DSA key from its own configuration or its own checks: a standby by
//! the id `[standby]` names, a member by the attestation its enclave checks, held for the origin and
//! enclave it was taken for.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::routing::get;
use tokio::net::TcpListener;

use super::*;
use crate::liveness::fake::{ChainState, FakeChain, VAULT};
use crate::tee::{EnclaveKey, MockAttestor, attest_bundle};
use crate::test_support::dev_config;

#[tokio::test]
async fn a_standby_takes_the_served_key_only_under_its_configured_id() {
    let key = EnclaveKey::test_key();
    let (origin, _) = serve(attestation(&key, true)).await;
    let followed = followed(&origin, &key);
    let named = B256::from(key.pq_public_key().key_id());
    let signer = OperatorKeys::named(named).signer(&dev_config(), &followed).await.unwrap();
    assert_eq!(signer, key.signer());

    let err = OperatorKeys::named(B256::repeat_byte(7)).signer(&dev_config(), &followed).await.unwrap_err();
    assert!(format!("{err:#}").contains("not [standby].pq_key_id 0x0707"), "{err:#}");
}

#[tokio::test]
async fn the_served_bundle_must_name_the_followed_enclave_and_bind_an_ml_dsa_key() {
    let (key, other) = (EnclaveKey::test_key(), EnclaveKey::generate());
    let named = B256::from(key.pq_public_key().key_id());
    let (another, _) = serve(attestation(&other, true)).await;
    let err = OperatorKeys::named(named).signer(&dev_config(), &followed(&another, &key)).await.unwrap_err();
    assert!(format!("{err:#}").contains("not the followed"), "{err:#}");
    for mut keys in [OperatorKeys::named(named), OperatorKeys::mock_attested()] {
        let (classical, _) = serve(attestation(&key, false)).await;
        let err = keys.signer(&dev_config(), &followed(&classical, &key)).await.unwrap_err();
        assert!(format!("{err:#}").contains("binds no ML-DSA key"), "{err:#}");
    }
}

#[tokio::test]
async fn a_mock_member_takes_the_key_its_mock_quote_binds_and_holds_it_for_the_origin_and_enclave() {
    let key = EnclaveKey::test_key();
    let (origin, served) = serve(attestation(&key, true)).await;
    let mut keys = OperatorKeys::mock_attested();
    assert_eq!(keys.signer(&dev_config(), &followed(&origin, &key)).await.unwrap(), key.signer());

    // A quote over another bundle binds nothing: the key a member already took stays, and a member that
    // has none refuses it.
    let mut forged: serde_json::Value = serde_json::from_str(&served.lock().unwrap()).unwrap();
    forged["quote"] = attestation_value(&EnclaveKey::generate(), true)["quote"].clone();
    *served.lock().unwrap() = forged.to_string();
    assert_eq!(keys.signer(&dev_config(), &followed(&origin, &key)).await.unwrap(), key.signer(), "held");
    let err = OperatorKeys::mock_attested().signer(&dev_config(), &followed(&origin, &key)).await.unwrap_err();
    assert!(format!("{err:#}").contains("mock quote binds another bundle"), "{err:#}");
    // Another origin is read afresh.
    let (moved, _) = serve(forged.to_string()).await;
    assert!(keys.signer(&dev_config(), &followed(&moved, &key)).await.is_err(), "another origin read again");
}

#[tokio::test]
async fn a_hardware_member_refuses_a_mock_operators_quote() {
    let key = EnclaveKey::test_key();
    let (origin, _) = serve(attestation(&key, true)).await;
    let platform = crate::tee::sealing::Platform { launch_digest: [0; 48], policy: 0x30000, tcb: 0 };
    let mut keys = OperatorKeys::attested((TeeProvider::ConfigfsTsm, Vec::new(), platform));
    let err = keys.signer(&dev_config(), &followed(&origin, &key)).await.unwrap_err();
    assert!(format!("{err:#}").contains("never hands over to a mock one"), "{err:#}");
}

#[tokio::test]
async fn a_hardware_member_takes_the_key_once_the_quote_its_policy_and_the_release_check() {
    use engine_verify::fixtures::{LAUNCH_DIGEST, POLICY, REPORTED_TCB, collateral_of, cpu_model, crl_revoking};
    use engine_verify::fixtures::{forged_report, pem_wrap, test_chain};
    let key = EnclaveKey::test_key();
    let (chip, config) = ([0x5a; 64], [0x33; 32]);
    let chain = test_chain(chip, REPORTED_TCB);
    let bundle = key.attestation_bundle(config, [0x44; 32]);
    let mut served = serde_json::to_value(attest_bundle(&MockAttestor, &bundle).unwrap()).unwrap();
    served["provider"] = "sev_guest".into();
    served["quote"] =
        format!("0x{}", hex::encode(forged_report(&chain, LAUNCH_DIGEST, bundle.report_data(), chip))).into();
    let collateral = collateral_of(&chain, &crl_revoking(&chain, &[]));
    let (origin, _) = serve_with(served.to_string(), String::from_utf8(collateral.to_json()).unwrap()).await;
    let root = pem_wrap(&collateral.root, "CERTIFICATE");
    let platform = crate::tee::sealing::Platform { launch_digest: LAUNCH_DIGEST, policy: POLICY, tcb: 0 };
    let checks = (TeeProvider::ConfigfsTsm, vec![cpu_model()], platform);
    let at = (1_800_000_000, Some(root.as_str()));

    let approved = Mutex::new(None);
    let approve = async |release: Release| {
        *approved.lock().unwrap() = Some(release.id());
        Ok(())
    };
    let taken = checked_key(&checks, &followed(&origin, &key), at, approve).await.unwrap();
    assert_eq!(taken, *key.pq_public_key());
    let proven = Release { launch_digest: LAUNCH_DIGEST, config_sha256: config };
    assert_eq!(*approved.lock().unwrap(), Some(proven.id()), "the release the quote proves, with the bundle's config");

    let refuse = async |_: Release| anyhow::bail!("not approved");
    let err = checked_key(&checks, &followed(&origin, &key), at, refuse).await.unwrap_err();
    assert!(format!("{err:#}").contains("not approved"), "{err:#}");
    let other_policy = crate::tee::sealing::Platform { policy: POLICY ^ 1, ..platform };
    let other = (TeeProvider::ConfigfsTsm, vec![cpu_model()], other_policy);
    let err = checked_key(&other, &followed(&origin, &key), at, async |_| Ok(())).await.unwrap_err();
    assert!(format!("{err:#}").contains("guest policy"), "{err:#}");
    let err =
        checked_key(&checks, &followed(&origin, &key), (1_800_000_000, None), async |_| Ok(())).await.unwrap_err();
    assert!(!format!("{err:#}").is_empty(), "a chain to no pinned root verifies nothing");
}

#[tokio::test]
async fn a_release_counts_once_it_belongs_to_a_candidate_whichever_member_the_registry_names() {
    let chain = FakeChain::new(ChainState::default());
    let release = Release { launch_digest: [0x11; 48], config_sha256: [0x22; 32] };
    let err = owned(&chain, (42_161, VAULT), &release).await.unwrap_err();
    assert!(format!("{err:#}").contains("never approved or installed"), "{err:#}");
    // The holder's release, while the registry names another member and approves nothing.
    let holder = alloy::primitives::Address::repeat_byte(0xb2);
    chain.set(|chain| {
        chain.owners = vec![(B256::from(release.id()), holder)];
        chain.approved = false;
    });
    assert_ne!(holder, ChainState::default().named.0);
    owned(&chain, (42_161, VAULT), &release).await.unwrap();
    let other = Release { config_sha256: [0x23; 32], ..release };
    assert!(owned(&chain, (42_161, VAULT), &other).await.is_err(), "another config is another release");
    chain.set(|chain| chain.down = true);
    assert!(owned(&chain, (42_161, VAULT), &release).await.is_err(), "no quorum, no key");
}

// ── Helpers ──

/// The operator at `origin`, whose enclave is `key`'s.
fn followed(origin: &str, key: &EnclaveKey) -> Followed {
    Followed {
        origin: origin.to_owned(),
        enclave: AccountId(key.address()),
        mirrors: Vec::new(),
        danger_accept_invalid_certs: false,
        bucket: None,
    }
}

/// `key`'s mock attestation as `/v1/attestation` serves it, its bundle v2 when `hybrid`, else v1.
fn attestation(key: &EnclaveKey, hybrid: bool) -> String {
    attestation_value(key, hybrid).to_string()
}

/// `attestation`, as JSON.
fn attestation_value(key: &EnclaveKey, hybrid: bool) -> serde_json::Value {
    let mut bundle = key.attestation_bundle([0x33; 32], [0x44; 32]);
    if !hybrid {
        bundle.pq_public_key = None;
    }
    serde_json::to_value(attest_bundle(&MockAttestor, &bundle).unwrap()).unwrap()
}

/// Serves `attestation` at `/v1/attestation`, and empty collateral, on a loopback port; returns its
/// origin and what it serves, which a test may change.
async fn serve(attestation: String) -> (String, Arc<Mutex<String>>) {
    serve_with(attestation, "{}".to_owned()).await
}

/// `serve`, with `collateral` at `/v1/attestation/collateral`.
async fn serve_with(attestation: String, collateral: String) -> (String, Arc<Mutex<String>>) {
    let served = Arc::new(Mutex::new(attestation));
    let serving = served.clone();
    let app = Router::new()
        .route("/v1/attestation", get(move || std::future::ready(serving.lock().unwrap().clone())))
        .route("/v1/attestation/collateral", get(move || std::future::ready(collateral.clone())));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (origin, served)
}
