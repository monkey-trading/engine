//! The KEM between releases. A successor from before X-Wing cannot read a holder's challenge, which names X-Wing. A
//! holder refuses a request naming no KEM, or another, before its stop. A successor takes the keys and the secrets from a
//! holder from before X-Wing once, over DHKEM(X25519) in that release's format, which `frozen` holds as that release
//! sends and reads it, and raises `handover_classical_kem`. It refuses a holder naming any other KEM before it sends a
//! request.

pub(super) mod frozen;
use frozen::{Handed, hold};

use super::*;

use crate::handover::Format;
use crate::handover::assigned::Binding;
use crate::handover::evidence::CollateralCache;
use crate::handover::fetch_secrets;
use crate::handover::successor::ask;
use crate::handover::tail::Tip;
use crate::secrets::SignedBundle;
use crate::secrets::tests::{full, operator_key};
use crate::standby_key::StandbyKeys;
use crate::test_support::capture_alerts;

/// Whether `message` names both KEMs and both formats, as the tool's refusal of an enclave from before X-Wing must.
fn names_both_formats(message: &str) -> bool {
    ["DHKEM(X25519)", "handover request v3", "X-Wing", "KEM 0x647a", "handover request v4"]
        .iter()
        .all(|part| message.contains(part))
}

#[test]
fn a_peer_naming_x_wing_passes_and_any_other_is_refused_naming_what_each_side_speaks() {
    crate::handover::ensure_kem("the enclave", Some(KEM_ID)).unwrap();
    let before = crate::handover::ensure_kem("the enclave", None).unwrap_err().to_string();
    assert!(names_both_formats(&before) && before.starts_with("the enclave speaks"), "{before}");
    crate::handover::ensure_requested_kem(Some(KEM_ID)).unwrap();
    let stripped = crate::handover::ensure_requested_kem(None).unwrap_err().to_string();
    assert!(stripped.contains("names no KEM") && stripped.contains("altered"), "{stripped}");
    let other = crate::handover::ensure_kem("the enclave", Some(0x0020)).unwrap_err().to_string();
    assert!(other.contains("KEM 0x0020") && other.contains("KEM 0x647a"), "{other}");
    assert_eq!(Format::of_holder(Some(KEM_ID)).unwrap(), Format::XWing);
    assert_eq!(Format::of_holder(None).unwrap(), Format::Classical);
    assert!(Format::of_holder(Some(0x0020)).is_err());
}

/// A successor from before X-Wing reads the challenge in its own schema, which refuses the `kem` field, so it stops
/// before it sends anything.
#[tokio::test]
async fn a_successor_from_before_x_wing_cannot_read_a_holders_challenge() {
    let exchange = Exchange::start("handover-kem-challenge").await;
    let mut stream = TcpStream::connect(&exchange.address).await.unwrap();
    let mut challenge: serde_json::Value = receive(&mut stream).await.unwrap();
    // A field later than its era's, which it refuses as well, is set aside to show the one this test is about.
    challenge.as_object_mut().unwrap().remove("admission_pq");
    assert_eq!(challenge["kem"], KEM_ID);
    let unread = serde_json::from_value::<frozen::Challenge>(challenge).unwrap_err().to_string();
    assert!(unread.contains("unknown field `kem`"), "{unread}");
}

/// A request naming no KEM, as only a connection altered after the challenge carries, another KEM, or X-Wing over a key
/// that is not one, is refused before the stop.
#[tokio::test]
async fn a_holder_refuses_a_request_naming_no_kem_or_another_before_it_stops() {
    let mut exchange = Exchange::start("handover-kem-holder").await;
    exchange.make_upgrade_current();
    let config = exchange.successor.file_sha256;
    for (kem, x25519, said) in
        [(None, true, "altered after it"), (Some(0x0020), false, "KEM 0x0020"), (Some(KEM_ID), true, "X-Wing key")]
    {
        let (mut stream, _, request) = exchange.connect(config).await;
        let public_key = if x25519 { hex::encode([7u8; 32]) } else { request.public_key.clone() };
        send(&mut stream, &Request { public_key, kem, ..request }).await.unwrap();
        let reply = timeout(Duration::from_secs(5), receive(&mut stream)).await.expect("no answer in time").unwrap();
        let Reply::Refused { reason } = reply else { panic!("{said}: the holder answered with more than a refusal") };
        assert!(reason.contains(said), "{said}: {reason}");
    }
    assert!(exchange.drains.try_recv().is_err(), "sequencing stopped");
    assert!(!exchange.run.is_finished(), "the holder stopped serving");
}

/// The vault naming the successor's release, with `signer` as its signer.
pub(super) fn vault_naming(successor: &NodeConfig, signer: AccountId) -> Vault {
    let named = CurrentRelease { id: vault_release(successor).id(), generation: GENERATION };
    Vault {
        signer,
        current: Arc::new(Mutex::new(named)),
        rotation: Default::default(),
        synced: Arc::default(),
        scheduled: Default::default(),
        finalized: Default::default(),
    }
}

/// The one handover a successor runs in the format before X-Wing: the upgrade into it, whose holder names no KEM.
#[tokio::test]
async fn a_successor_takes_the_keys_from_a_holder_from_before_x_wing_once_over_x25519_and_warns() {
    let (_guard, mut alerts) = capture_alerts();
    let (successor, successor_dir) = successor_config("handover-kem-classical");
    let old = KeySet::generate().unwrap();
    let head = write_log_tail(&successor.node.log_dir, 3, &old.enclave_key().unwrap());
    let mut handed = old.clone();
    handed.predecessor_head = Some(head);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let holder = tokio::spawn(hold(listener, domain_of(&successor), None, Handed::Keys(Box::new(handed), true)));
    let vault = vault_naming(&successor, AccountId(old.enclave_key().unwrap().address()));
    let sealer = MockSealer { launch_digest: UPGRADE };
    let metrics = crate::metrics::Metrics::new();
    let store = take(&successor, &address, (&sealer, &MockAttestor, None), &vault, None, &metrics).await.unwrap();
    let read = holder.await.unwrap();
    assert!(read.tail.is_none() && read.binding.is_none() && !read.secrets_only, "{read:?}");
    assert_eq!(store.keys().enclave_key().unwrap().address(), old.enclave_key().unwrap().address());
    // The keys crossed the classical KEM without an ML-DSA seed, which the successor then made itself.
    let taken = store.keys().enclave_key().unwrap();
    assert_ne!(taken.pq_public_key(), old.enclave_key().unwrap().pq_public_key(), "the holder's seed travelled");
    assert!(file_for(&successor_dir, &vault_release(&successor), GENERATION).exists(), "the keys were not sealed");
    let alert = alerts.try_recv().expect("the Warning");
    assert_eq!((alert["alert"].as_str(), alert["level"].as_str()), ("handover_classical_kem", "WARN"));
    assert_eq!(alert["what"], "keys");
    assert!(alert["holder"].contains("handover request v3"), "{alert:?}");
    // A holder from before X-Wing is from before hybrid signatures too.
    let signatures = alerts.try_recv().expect("the signatures' Warning");
    assert_eq!((signatures["alert"].as_str(), signatures["what"].as_str()), ("handover_classical_signatures", "keys"));
    assert!(alerts.try_recv().is_err(), "one Warning of each for the one handover");
}

/// A tail request, a turn's take bound to its assignment and signed with the member's standby key, and both at once, in
/// the format before X-Wing: the holder of that release reads each, checks the signature, and its keys open.
#[tokio::test]
async fn tail_and_turn_requests_reach_a_holder_from_before_x_wing() {
    let (successor, _successor_dir) = successor_config("handover-kem-classical-tail");
    let standby = Arc::new(StandbyKeys::for_test(&scratch_dir("handover-kem-classical-standby")));
    let requester = crate::handover::Requester { key: standby.clone(), admission: None };
    let tip = Tip { seq: 41, link: [0x7e; 32].into() };
    let binding = Binding { epoch: 3, turn: 812, position: 1, generation: 9 };
    let platform = Platform { launch_digest: UPGRADE, policy: 0, tcb: 0 };
    let collateral = CollateralCache::new(Duration::from_secs(60));
    for (tail, turn) in [(Some(&tip), None), (None, Some(&binding)), (Some(&tip), Some(&binding))] {
        let keys = KeySet::generate().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let signer = turn.map(|_| standby.address());
        let handed = Handed::Keys(Box::new(keys.clone()), false);
        let holder = tokio::spawn(hold(listener, domain_of(&successor), signer, handed));
        let parts = (turn, turn.map(|_| &requester));
        let answered = ask(&successor, &address, &MockAttestor, &platform, (None, tail), parts, &collateral)
            .await
            .expect("the keys of a holder from before X-Wing");
        let read = holder.await.unwrap();
        assert_eq!((read.tail.as_ref(), read.binding.as_ref()), (tail, turn));
        assert_eq!(read.standby_signature.is_some(), turn.is_some());
        // The seed did not travel: the successor made its own, beside the keys the holder handed over.
        assert!(answered.keys.carries_post_quantum());
        assert_eq!(answered.keys.clone().without_post_quantum(), keys.clone().without_post_quantum());
    }
}

#[tokio::test]
async fn a_successor_takes_the_secrets_from_a_holder_from_before_x_wing_once_over_x25519_and_warns() {
    let (_guard, mut alerts) = capture_alerts();
    let (successor, _successor_dir) = successor_config("handover-kem-classical-secrets");
    let domain = domain_of(&successor);
    let signed = full(1, "a").sign(domain, &operator_key());
    let operator = crate::test_support::classical_operator(signed.signer(domain).unwrap());
    let standby = Arc::new(StandbyKeys::for_test(&scratch_dir("handover-kem-classical-secrets-standby")));
    let requester = crate::handover::Requester { key: standby.clone(), admission: None };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let handed = Handed::Secrets(SignedBundle::from_bytes(&signed.to_bytes().unwrap()).unwrap());
    let holder = tokio::spawn(hold(listener, domain, Some(standby.address()), handed));
    let sealer = MockSealer { launch_digest: UPGRADE };
    let parts =
        (&sealer as &dyn crate::tee::sealing::Sealer, &MockAttestor as &dyn crate::tee::Attestor, Some(&requester));
    let taken = fetch_secrets(&successor, &address, parts, operator, &[]).await.unwrap();
    assert!(holder.await.unwrap().secrets_only);
    assert_eq!(taken.bundle.version, 1);
    let alert = alerts.try_recv().expect("the Warning");
    assert_eq!((alert["alert"].as_str(), alert["what"].as_str()), ("handover_classical_kem", "secrets"));
}

#[tokio::test]
async fn a_successor_refuses_a_holder_naming_another_kem_and_sends_it_nothing() {
    let (successor, _successor_dir) = successor_config("handover-kem-other");
    let vault = vault_naming(&successor, AccountId([0x11; 20]));
    let sealer = MockSealer { launch_digest: UPGRADE };
    for secrets_only in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let holder = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let challenge = Challenge {
                nonce: hex::encode([0x5c; 32]),
                standby: true,
                kem: Some(0x0020),
                key_set: Some(crate::handover::KEY_SET_FORMAT),
                signatures: Some(crate::handover::SIGNATURES),
                admission_pq: true,
            };
            send(&mut stream, &challenge).await.unwrap();
            receive::<Request>(&mut stream).await.is_ok()
        });
        let refused = if secrets_only {
            fetch_secrets(
                &successor,
                &address,
                (&sealer, &MockAttestor, None),
                crate::test_support::classical_operator(AccountId([0x22; 20])),
                &[],
            )
            .await
            .err()
        } else {
            let metrics = crate::metrics::Metrics::new();
            take(&successor, &address, (&sealer, &MockAttestor, None), &vault, None, &metrics).await.err()
        };
        let refused = format!("{:#}", refused.expect("took from a holder naming another KEM"));
        assert!(refused.contains("the predecessor speaks KEM 0x0020"), "{refused}");
        assert!(!holder.await.unwrap(), "secrets only {secrets_only}: a request went to the holder");
    }
}

/// The release the vault names for `successor`.
pub(super) fn vault_release(successor: &NodeConfig) -> Release {
    Release { launch_digest: UPGRADE, config_sha256: successor.file_sha256 }
}
