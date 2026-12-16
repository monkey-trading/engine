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
/// once under the key it holds, though the new origin's node has fetched no collateral yet, pages Warning
/// `operator_quote_unverified` while that origin's quote does not check, resolves it once the operator
/// leaves the origin, and takes an origin once its quote checks. The member's next follower, as after its
/// own turn, shares the key and follows its successor at once too.
#[tokio::test]
async fn a_hardware_member_follows_a_new_origin_of_its_signer_epoch_at_once_and_checks_its_quote_after() {
    let (_guard, mut alerts, mut resolved) = crate::test_support::capture_alerts_and_resolutions();
    let key = EnclaveKey::test_key();
    let (chain, collateral, root, checks) = vendor();
    let served = hardware(&chain, &key.attestation_bundle([0x33; 32], [0x44; 32])).to_string();
    let keys = HeldKeys::default();
    let mut member = Source::new(&checks, &root, keys.clone());
    let (a, _) = serve_hardware(served.clone(), Some(collateral.clone())).await;
    assert_eq!(member.take(&a, &key).await.unwrap(), *key.pq_public_key());
    assert_eq!(member.take(&a, &key).await.unwrap(), *key.pq_public_key());
    assert_eq!(member.checks(), 1, "the origin checked in full is followed with no check");

    // The next turn's origin, whose node has no collateral yet: followed at once, its check failing behind.
    let (b, _) = serve_hardware(served.clone(), None).await;
    assert_eq!(member.take(&b, &key).await.unwrap(), *key.pq_public_key());
    member.settled().await;
    let raised = alerts.try_recv().expect("a failed check pages");
    assert_eq!((raised["alert"].as_str(), raised["origin"].as_str()), ("operator_quote_unverified", b.as_str()));
    assert_eq!(member.take(&b, &key).await.unwrap(), *key.pq_public_key(), "followed while unverified");
    assert_eq!(keys.lock().unwrap().held.as_ref().unwrap().origin, a, "an origin that does not check is not taken");

    // The operator moves on before that origin's quote checks: its episode ends, and the next origin, whose
    // quote checks, is taken.
    let (c, _) = serve_hardware(served.clone(), Some(collateral.clone())).await;
    assert_eq!(member.take(&c, &key).await.unwrap(), *key.pq_public_key());
    let resolution = resolved.try_recv().expect("the left origin's episode ends");
    assert!(crate::alerts::resolution::ends_episode(&raised, &resolution), "{resolution:?}");
    member.settled().await;
    let checks_before = member.checks();
    assert_eq!(member.take(&c, &key).await.unwrap(), *key.pq_public_key());
    assert_eq!(keys.lock().unwrap().held.as_ref().unwrap().origin, c);
    assert_eq!(member.checks(), checks_before, "an origin taken is followed with no check");

    // After the member's own turn, its next follower shares the key and follows the successor at once.
    let mut next = Source::new(&checks, &root, keys.clone());
    let (d, _) = serve_hardware(served, None).await;
    assert_eq!(next.take(&d, &key).await.unwrap(), *key.pq_public_key());
    assert_eq!(next.checks(), 1, "only the check in the background");
}

/// A new signer epoch, as a `setSigner` that installs the same address again at the same hostname makes,
/// and another key under the same signer and epoch are each checked in full before anything is followed.
#[tokio::test]
async fn a_hardware_member_checks_a_new_epoch_or_another_key_in_full_first() {
    let (key, other) = (EnclaveKey::test_key(), EnclaveKey::generate());
    let (chain, collateral, root, checks) = vendor();
    let bundle = key.attestation_bundle([0x33; 32], [0x44; 32]);
    let mut member = Source::new(&checks, &root, HeldKeys::default());
    let (origin, relayed) = serve_hardware(hardware(&chain, &bundle).to_string(), Some(collateral.clone())).await;
    assert_eq!(member.take(&origin, &key).await.unwrap(), *key.pq_public_key());

    member.epoch.store(4, Ordering::SeqCst);
    *relayed.lock().unwrap() = None;
    assert!(member.take(&origin, &key).await.is_err(), "the same address in a new epoch waits for its check");
    *relayed.lock().unwrap() = Some(collateral.clone());
    assert_eq!(member.take(&origin, &key).await.unwrap(), *key.pq_public_key());
    assert_eq!(member.checks(), 3, "the refused check and the one that passed");

    let swapped = AttestationBundle { pq_public_key: Some(other.pq_public_key().clone()), ..bundle };
    let (moved, relayed) = serve_hardware(hardware(&chain, &swapped).to_string(), None).await;
    assert!(member.take(&moved, &key).await.is_err(), "another key waits for its check");
    *relayed.lock().unwrap() = Some(collateral);
    assert_eq!(member.take(&moved, &key).await.unwrap(), *other.pq_public_key());
}

/// An `operator_quote_unverified` episode ends once the member stops following, as for its own turn, and a check still
/// running then is aborted and pages nothing (#1632).
#[tokio::test]
async fn a_member_that_stops_following_ends_its_episode_and_aborts_a_running_check() {
    let (_guard, mut alerts, mut resolved) = crate::test_support::capture_alerts_and_resolutions();
    let key = EnclaveKey::test_key();
    let (chain, collateral, root, checks) = vendor();
    let served = hardware(&chain, &key.attestation_bundle([0x33; 32], [0x44; 32])).to_string();
    let keys = HeldKeys::default();
    let mut member = Source::new(&checks, &root, keys.clone());
    let (a, _) = serve_hardware(served.clone(), Some(collateral)).await;
    member.take(&a, &key).await.unwrap();
    let (b, _) = serve_hardware(served.clone(), None).await;
    member.take(&b, &key).await.unwrap();
    member.settled().await;
    let raised = alerts.try_recv().expect("a failed check pages");
    stop_following(&keys);
    let resolution = resolved.try_recv().expect("stopping ends the episode");
    assert!(crate::alerts::resolution::ends_episode(&raised, &resolution), "{resolution:?}");

    // A check still running when the member stops following is aborted: once its answer would have come, it has not
    // finished, and nothing paged.
    let c = serve_late(served).await;
    member.take(&c, &key).await.unwrap();
    let finished = member.finished();
    stop_following(&keys);
    tokio::time::sleep(LATE * 3).await;
    assert_eq!(member.finished(), finished, "the check was not aborted");
    assert!(alerts.try_recv().is_err(), "a check of an origin no longer followed paged");
}

/// A full check that takes the key at an origin whose episode is open, as after a new signer epoch, ends that episode
/// (#1632).
#[tokio::test]
async fn a_full_check_that_takes_the_key_ends_its_origins_episode() {
    let (_guard, mut alerts, mut resolved) = crate::test_support::capture_alerts_and_resolutions();
    let key = EnclaveKey::test_key();
    let (chain, collateral, root, checks) = vendor();
    let served = hardware(&chain, &key.attestation_bundle([0x33; 32], [0x44; 32])).to_string();
    let mut member = Source::new(&checks, &root, HeldKeys::default());
    let (a, _) = serve_hardware(served.clone(), Some(collateral.clone())).await;
    member.take(&a, &key).await.unwrap();
    let (b, relayed) = serve_hardware(served, None).await;
    member.take(&b, &key).await.unwrap();
    member.settled().await;
    let raised = alerts.try_recv().expect("a failed check pages");

    *relayed.lock().unwrap() = Some(collateral);
    member.epoch.store(4, Ordering::SeqCst);
    assert_eq!(member.take(&b, &key).await.unwrap(), *key.pq_public_key(), "the new epoch's full check takes it");
    let resolution = resolved.try_recv().expect("the full check ends the episode");
    assert!(crate::alerts::resolution::ends_episode(&raised, &resolution), "{resolution:?}");
}

/// A member that handed the signer's keys over holds the ML-DSA key they carry for that signer and epoch, while the
/// vault's signer is still that enclave, so it follows its successor, which holds them, at once, while the successor's
/// node has no collateral to check its quote by; a held key of another epoch does not stand for it, and one a check
/// already took for that signer and epoch stays with the origin the check took it at (#1632).
#[tokio::test]
async fn a_member_seeded_with_the_key_it_handed_over_follows_its_successor_at_once() {
    let key = EnclaveKey::test_key();
    let (chain, collateral, root, checks) = vendor();
    let served = hardware(&chain, &key.attestation_bundle([0x33; 32], [0x44; 32])).to_string();
    let keys = HeldKeys::default();
    let mut member = Source::new(&checks, &root, keys.clone());
    let (successor, _) = serve_hardware(served.clone(), None).await;
    let handed = (AccountId(key.address()), key.pq_public_key().clone());
    assert!(!seed(&keys, (AccountId([0xee; 20]), 3), handed.clone()), "the vault's signer is another enclave");
    assert!(member.take(&successor, &key).await.is_err(), "with nothing held, it waits for the collateral");

    assert!(seed(&keys, (handed.0, 2), handed.clone()));
    assert!(member.take(&successor, &key).await.is_err(), "the key of another epoch waits for the collateral");
    assert!(seed(&keys, (handed.0, 3), handed.clone()));
    assert_eq!(member.take(&successor, &key).await.unwrap(), *key.pq_public_key());

    let (checked, _) = serve_hardware(served, Some(collateral)).await;
    member.take(&checked, &key).await.unwrap();
    member.settled().await;
    assert!(seed(&keys, (handed.0, 3), handed));
    assert_eq!(keys.lock().unwrap().held.as_ref().unwrap().origin, checked, "the origin a check took the key at");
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

/// A member's key source on hardware evidence, with the vault's signer epoch a test sets, 3 at first,
/// and a count of the full checks it starts.
struct Source {
    attested: Attested,
    epoch: Arc<AtomicU64>,
    checks: Arc<AtomicUsize>,
    /// The checks that ran to their end.
    finished: Arc<AtomicUsize>,
    check: (PeerChecks, String),
}

impl Source {
    /// A source under `checks`, its chain ending at `root`, holding its key in `keys`.
    fn new(checks: &PeerChecks, root: &str, keys: HeldKeys) -> Self {
        let attested = Attested { checks: Arc::new(checks.clone()), chain: None, keys };
        let (epoch, counted) = (Arc::new(AtomicU64::new(3)), Arc::new(AtomicUsize::new(0)));
        let finished = Arc::new(AtomicUsize::new(0));
        Self { attested, epoch, checks: counted, finished, check: (checks.clone(), root.to_owned()) }
    }

    /// The key for `key`'s enclave at `origin`, whatever release the quote proves.
    async fn take(&mut self, origin: &str, key: &EnclaveKey) -> anyhow::Result<PqPublicKey> {
        let epoch = self.epoch.load(Ordering::SeqCst);
        let (checks, root) = self.check.clone();
        let (counted, finished) = (self.checks.clone(), self.finished.clone());
        let check: Check = Box::new(move |followed| {
            counted.fetch_add(1, Ordering::SeqCst);
            let (checks, root, finished) = (checks.clone(), root.clone(), finished.clone());
            Box::pin(async move {
                let checked = checked_key(&checks, &followed, (1_800_000_000, Some(&root)), async |_| Ok(())).await;
                finished.fetch_add(1, Ordering::SeqCst);
                checked
            })
        });
        self.attested.take(&followed(origin, key), async move { Ok(epoch) }, check).await
    }

    /// The full checks it started, in the background or not.
    fn checks(&self) -> usize {
        self.checks.load(Ordering::SeqCst)
    }

    /// How many of its checks ran to their end.
    fn finished(&self) -> usize {
        self.finished.load(Ordering::SeqCst)
    }

    /// Waits for its background check, if any, to finish.
    async fn settled(&self) {
        for _ in 0..400 {
            if self.attested.lock().recheck.as_ref().is_none_or(|(_, task)| task.is_finished()) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("the background check did not finish");
    }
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

/// How long `serve_late`'s collateral takes to answer.
const LATE: std::time::Duration = std::time::Duration::from_millis(300);

/// Serves `attestation`, and 503 for the collateral only after `LATE`, as a node still fetching its first does; returns
/// its origin.
async fn serve_late(attestation: String) -> String {
    let late = || async {
        tokio::time::sleep(LATE).await;
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    };
    let app = Router::new()
        .route("/v1/attestation", get(move || std::future::ready(attestation.clone())))
        .route("/v1/attestation/collateral", get(late));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    origin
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
