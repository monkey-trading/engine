//! The held key's `operator_quote_unverified` episodes and the seed of the key a member handed over (#1632).

use super::*;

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

/// The seed reads the vault's signer and signer epoch through the custody quorum: it holds the key handed over, under
/// the epoch it reads, while the vault's signer is that enclave, holds nothing once the signer is another, and fails
/// when the chain cannot be read (#1632).
#[tokio::test]
async fn a_member_seeds_the_key_it_handed_over_under_the_vaults_signer_and_epoch() {
    let key = EnclaveKey::test_key();
    let handed = (AccountId(key.address()), key.pq_public_key().clone());
    let chain = FakeChain::new(ChainState { signer: Address::from(key.address()), epoch: 5, ..ChainState::default() });
    let keys = HeldKeys::default();
    assert!(seed_handed(&chain, VAULT, &keys, handed.clone()).await.unwrap(), "the vault's signer is the enclave");
    assert_eq!(keys.lock().unwrap().held.as_ref().map(|held| held.epoch), Some(5));
    let others = HeldKeys::default();
    chain.set(|chain| chain.signer = Address::repeat_byte(0xee));
    assert!(!seed_handed(&chain, VAULT, &others, handed.clone()).await.unwrap(), "the vault names another signer");
    assert!(others.lock().unwrap().held.is_none());
    chain.set(|chain| chain.down = true);
    assert!(seed_handed(&chain, VAULT, &others, handed).await.is_err(), "the chain cannot be read");
}

/// A check that ends while the member, holding the keys' lock, leaves its origin takes nothing and opens no episode
/// once it gets the lock: it is no longer the check the keys wait for (#1632).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_check_that_ends_as_the_member_leaves_its_origin_opens_no_episode() {
    let key = EnclaveKey::test_key();
    let (chain, collateral, root, checks) = vendor();
    let served = hardware(&chain, &key.attestation_bundle([0x33; 32], [0x44; 32])).to_string();
    let keys = HeldKeys::default();
    let mut member = Source::new(&checks, &root, keys.clone());
    let (a, _) = serve_hardware(served.clone(), Some(collateral)).await;
    member.take(&a, &key).await.unwrap();
    let c = serve_late(served).await;
    member.take(&c, &key).await.unwrap();
    let finished = member.finished();
    {
        // The member holds the lock while the check fails, then leaves the origin and lets it go.
        let mut held = keys.lock().unwrap();
        for _ in 0..200 {
            if member.finished() > finished {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(member.finished() > finished, "the check did not end");
        held.leave(None);
    }
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let keys = keys.lock().unwrap();
    assert_eq!((keys.unverified.as_deref(), keys.recheck.is_some()), (None, false), "the stale check took the keys");
}

/// A full check that takes the key at an origin, as at a new signer epoch, aborts the background check of that origin
/// still running, which pages nothing (#1632).
#[tokio::test]
async fn a_full_check_aborts_the_background_check_of_its_origin() {
    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    let key = EnclaveKey::test_key();
    let (chain, collateral, root, checks) = vendor();
    let served = hardware(&chain, &key.attestation_bundle([0x33; 32], [0x44; 32])).to_string();
    let keys = HeldKeys::default();
    let mut member = Source::new(&checks, &root, keys.clone());
    let (a, _) = serve_hardware(served.clone(), Some(collateral.clone())).await;
    member.take(&a, &key).await.unwrap();
    let (c, asked) = serve_late_once(served, collateral).await;
    member.take(&c, &key).await.unwrap();
    // The background check asks for the collateral first, and gets the late refusal.
    for _ in 0..200 {
        if asked.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(asked.load(Ordering::SeqCst), 1, "the background check did not ask for the collateral");
    let finished = member.finished();
    member.epoch.store(4, Ordering::SeqCst);
    assert_eq!(member.take(&c, &key).await.unwrap(), *key.pq_public_key(), "the new epoch's full check takes it");
    tokio::time::sleep(LATE * 3).await;
    assert_eq!(member.finished(), finished + 1, "the background check ran to its end beside the full check");
    assert!(alerts.try_recv().is_err(), "the aborted check paged");
    assert!(keys.lock().unwrap().unverified.is_none(), "the aborted check opened an episode");
}

// ── Helpers ──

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

/// Serves `attestation`, and `collateral` to every request but the first, which a 503 answers after `LATE`; returns its
/// origin and how many collateral requests it took.
async fn serve_late_once(attestation: String, collateral: String) -> (String, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = asked.clone();
    let answer = move || {
        let (first, collateral) = (asked.fetch_add(1, Ordering::SeqCst) == 0, collateral.clone());
        async move {
            if first {
                tokio::time::sleep(LATE).await;
                return Err(axum::http::StatusCode::SERVICE_UNAVAILABLE);
            }
            Ok(collateral)
        }
    };
    let app = Router::new()
        .route("/v1/attestation", get(move || std::future::ready(attestation.clone())))
        .route("/v1/attestation/collateral", get(answer));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (origin, counted)
}
