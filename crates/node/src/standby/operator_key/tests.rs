//! A follower fixes the operator's ML-DSA key from its own configuration or its own checks: a standby by
//! the id `[standby]` names, a member by the attestation its enclave checks, held for the origin and
//! enclave it was taken for.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::routing::get;
use engine_verify::fixtures::TestChain;
use tokio::net::TcpListener;

use super::*;
use crate::liveness::fake::{ChainState, FakeChain, LOG_HEADS, VAULT};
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
    let checks = (TeeProvider::ConfigfsTsm, Vec::new(), platform);
    let at = (1_800_000_000, None);
    let err = checked_key(&checks, &followed(&origin, &key), at, async |_| Ok(())).await.unwrap_err();
    assert!(format!("{err:#}").contains("never hands over to a mock one"), "{err:#}");
}

#[tokio::test]
async fn a_hardware_member_takes_the_key_once_the_quote_its_policy_and_the_release_check() {
    use engine_verify::fixtures::{LAUNCH_DIGEST, POLICY};
    let key = EnclaveKey::test_key();
    let config = [0x33; 32];
    let (chain, collateral, root, checks) = vendor();
    let served = hardware(&chain, &key.attestation_bundle(config, [0x44; 32]));
    let (origin, _) = serve_with(served.to_string(), collateral).await;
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
    let other_policy = crate::tee::sealing::Platform { policy: POLICY ^ 1, ..checks.2 };
    let other = (checks.0, checks.1.clone(), other_policy);
    let err = checked_key(&other, &followed(&origin, &key), at, async |_| Ok(())).await.unwrap_err();
    assert!(format!("{err:#}").contains("guest policy"), "{err:#}");
    let err =
        checked_key(&checks, &followed(&origin, &key), (1_800_000_000, None), async |_| Ok(())).await.unwrap_err();
    assert!(!format!("{err:#}").is_empty(), "a chain to no pinned root verifies nothing");
}

#[tokio::test]
async fn a_release_holds_the_keys_as_the_named_candidates_or_as_the_newest_heads() {
    let chain = FakeChain::new(ChainState::default());
    let at = (42_161, VAULT, LOG_HEADS);
    let release = Release { launch_digest: [0x11; 48], config_sha256: [0x22; 32] };
    let id = B256::from(release.id());
    let err = holds_keys(&chain, at, &release).await.unwrap_err();
    assert!(format!("{err:#}").contains("never approved or installed"), "{err:#}");
    // The named candidate's, approved or not, current or superseded: the bundle's signer is what binds it.
    let named = ChainState::default().named.0;
    chain.set(|chain| {
        chain.owners = vec![(id, named)];
        chain.approved = false;
    });
    holds_keys(&chain, at, &release).await.unwrap();
    // Another candidate's is refused, unless it signed the newest head, as the key holder's does.
    let holder = alloy::primitives::Address::repeat_byte(0xb2);
    chain.set(|chain| chain.owners = vec![(id, holder)]);
    let err = holds_keys(&chain, at, &release).await.unwrap_err();
    assert!(format!("{err:#}").contains("not the candidate the registry names"), "{err:#}");
    chain.set(|chain| chain.head_release = id);
    holds_keys(&chain, at, &release).await.unwrap();
    let other = Release { config_sha256: [0x23; 32], ..release };
    assert!(holds_keys(&chain, at, &other).await.is_err(), "another config is another release");
    chain.set(|chain| chain.down = true);
    assert!(holds_keys(&chain, at, &release).await.is_err(), "no quorum, no key");
}

/// A turn moves the operator to another origin under the same signer and epoch: the member follows it at
/// once under the key it holds, though the new origin's node has fetched no collateral yet, and takes the
/// origin once its quote checks in the background. A new epoch, or another key, is checked in full first.
#[tokio::test]
async fn a_hardware_member_follows_a_new_origin_of_its_signer_epoch_at_once_and_checks_its_quote_after() {
    let (key, other) = (EnclaveKey::test_key(), EnclaveKey::generate());
    let bundle = key.attestation_bundle([0x33; 32], [0x44; 32]);
    let (chain, collateral, root, checks) = vendor();
    let served = hardware(&chain, &bundle);
    let mut attested = Attested { checks: Arc::new(checks.clone()), chain: None, held: None, recheck: None };
    let (epoch, reads) = (Arc::new(AtomicU64::new(3)), Arc::new(AtomicUsize::new(0)));
    let read = || {
        let (epoch, reads) = (epoch.clone(), reads.clone());
        async move { Ok(epoch.load(Ordering::SeqCst)).inspect(|_| _ = reads.fetch_add(1, Ordering::SeqCst)) }
    };
    let check = || full_check(checks.clone(), root.clone());
    let (a, _) = serve_hardware(served.to_string(), Some(collateral.clone())).await;
    assert_eq!(attested.take(&followed(&a, &key), read(), check()).await.unwrap(), *key.pq_public_key());
    assert_eq!(attested.take(&followed(&a, &key), read(), check()).await.unwrap(), *key.pq_public_key());
    assert_eq!(reads.load(Ordering::SeqCst), 1, "the origin checked in full is followed with no read");

    // The next turn's origin, whose node has no collateral yet: followed at once, its check failing behind.
    let (b, b_collateral) = serve_hardware(served.to_string(), None).await;
    assert_eq!(attested.take(&followed(&b, &key), read(), check()).await.unwrap(), *key.pq_public_key());
    settled(&attested).await;
    attested.collect();
    assert_eq!(attested.held.as_ref().unwrap().origin, a, "an origin whose quote does not check is not taken");
    // Its collateral arrives: the next stint's check in the background passes, and the origin is taken.
    *b_collateral.lock().unwrap() = Some(collateral.clone());
    assert_eq!(attested.take(&followed(&b, &key), read(), check()).await.unwrap(), *key.pq_public_key());
    settled(&attested).await;
    let reads_before = reads.load(Ordering::SeqCst);
    assert_eq!(attested.take(&followed(&b, &key), read(), check()).await.unwrap(), *key.pq_public_key());
    assert_eq!(
        (attested.held.as_ref().unwrap().origin.as_str(), reads.load(Ordering::SeqCst)),
        (b.as_str(), reads_before)
    );

    // A new epoch, as a promotion makes, is checked in full before anything is followed.
    epoch.store(4, Ordering::SeqCst);
    let (c, _) = serve_hardware(served.to_string(), None).await;
    assert!(attested.take(&followed(&c, &key), read(), check()).await.is_err(), "a new epoch waits for its check");
    // So is another key under the same signer and epoch.
    epoch.store(3, Ordering::SeqCst);
    let swapped = AttestationBundle { pq_public_key: Some(other.pq_public_key().clone()), ..bundle };
    let swapped = hardware(&chain, &swapped);
    let (d, d_collateral) = serve_hardware(swapped.to_string(), None).await;
    assert!(attested.take(&followed(&d, &key), read(), check()).await.is_err(), "another key waits for its check");
    *d_collateral.lock().unwrap() = Some(collateral);
    assert_eq!(attested.take(&followed(&d, &key), read(), check()).await.unwrap(), *other.pq_public_key());
}

// ── Helpers ──

/// The chip the hardware tests' quotes come from.
const CHIP: [u8; 64] = [0x5a; 64];

/// A test vendor chain for `CHIP`, the collateral a node relays for it, the root it ends at, and a
/// member's checks that admit a quote on it.
fn vendor() -> (TestChain, String, String, PeerChecks) {
    use engine_verify::fixtures::{LAUNCH_DIGEST, POLICY, REPORTED_TCB, collateral_of, cpu_model, crl_revoking};
    use engine_verify::fixtures::{pem_wrap, test_chain};
    let chain = test_chain(CHIP, REPORTED_TCB);
    let collateral = collateral_of(&chain, &crl_revoking(&chain, &[]));
    let root = pem_wrap(&collateral.root, "CERTIFICATE");
    let platform = crate::tee::sealing::Platform { launch_digest: LAUNCH_DIGEST, policy: POLICY, tcb: 0 };
    let collateral = String::from_utf8(collateral.to_json()).unwrap();
    (chain, collateral, root, (TeeProvider::ConfigfsTsm, vec![cpu_model()], platform))
}

/// `bundle`'s attestation as a hardware enclave serves it, quoted on `chain`.
fn hardware(chain: &TestChain, bundle: &AttestationBundle) -> serde_json::Value {
    use engine_verify::fixtures::{LAUNCH_DIGEST, forged_report};
    let mut served = serde_json::to_value(attest_bundle(&MockAttestor, bundle).unwrap()).unwrap();
    served["provider"] = "sev_guest".into();
    served["quote"] =
        format!("0x{}", hex::encode(forged_report(chain, LAUNCH_DIGEST, bundle.report_data(), CHIP))).into();
    served
}

/// A full check under `checks`, its chain ending at `root`, whatever release the quote proves.
fn full_check(checks: PeerChecks, root: String) -> Check {
    let checks = Arc::new(checks);
    Box::new(move |followed| {
        let (checks, root) = (checks.clone(), root.clone());
        Box::pin(async move { checked_key(&checks, &followed, (1_800_000_000, Some(&root)), async |_| Ok(())).await })
    })
}

/// Waits for `attested`'s background check, if any, to finish.
async fn settled(attested: &Attested) {
    for _ in 0..400 {
        if attested.recheck.as_ref().is_none_or(|(_, task)| task.is_finished()) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("the background check did not finish");
}

/// Serves `attestation`, and `collateral` while it is set, else 503, as a node before its first fetch
/// from the vendor does; returns its origin and the collateral, which a test may set.
async fn serve_hardware(attestation: String, collateral: Option<String>) -> (String, Arc<Mutex<Option<String>>>) {
    let collateral = Arc::new(Mutex::new(collateral));
    let relayed = collateral.clone();
    let answer = move || {
        let relayed = relayed.lock().unwrap().clone();
        std::future::ready(relayed.ok_or(axum::http::StatusCode::SERVICE_UNAVAILABLE))
    };
    let app = Router::new()
        .route("/v1/attestation", get(move || std::future::ready(attestation.clone())))
        .route("/v1/attestation/collateral", get(answer));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (origin, collateral)
}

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
