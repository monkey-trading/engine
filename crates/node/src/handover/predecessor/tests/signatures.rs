//! The handover's signatures across the release that makes them hybrid. A successor from before them cannot read a
//! holder's challenge, which names them. A holder refuses, before its stop, a request its standby key signed on ECDSA
//! alone, one whose ML-DSA-65 half another key made, one naming another ML-DSA-65 key than its quote binds, and one
//! whose admission names another; and acknowledges no confirmation whose ML-DSA-65 half another key made. A successor
//! takes the keys and the secrets from a holder from before them once, signing on ECDSA alone with the operator's
//! admission from before the ML-DSA-65 id, and raises `handover_classical_signatures`.

use engine_core::eip712;
use serde::Deserialize;

use super::*;

use super::kem::frozen::{Era, Handed, admitted_by, hold_as};
use super::kem::{vault_naming, vault_release};
use crate::handover::admission::{ADMISSION_FILE, Admission};
use crate::handover::signatures::standby_report_data;
use crate::handover::signatures::{Signed, signed};
use crate::handover::{Requester, SIGNATURES, Signatures, StandbySignature, member_digest};
use crate::secrets::SignedBundle;
use crate::secrets::tests::{full, operator_key};
use crate::standby_key::StandbyKeys;

/// The challenge a release from before hybrid signatures reads: every field it knows, and no other.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "the fields hold the schema the successor parses")]
struct EarlierChallenge {
    nonce: String,
    #[serde(default)]
    standby: bool,
    #[serde(default)]
    kem: Option<u16>,
    #[serde(default)]
    key_set: Option<u32>,
}

#[test]
fn a_holder_naming_hybrid_signatures_is_asked_in_them_and_any_other_is_refused() {
    assert_eq!(Signatures::of_holder(Some(SIGNATURES)).unwrap(), Signatures::Hybrid);
    assert_eq!(Signatures::of_holder(None).unwrap(), Signatures::Classical);
    assert!(Signatures::of_holder(Some(3)).is_err());
    crate::handover::ensure_requested_signatures(Some(SIGNATURES)).unwrap();
    let stripped = crate::handover::ensure_requested_signatures(None).unwrap_err().to_string();
    assert!(stripped.contains("names no signatures") && stripped.contains("altered"), "{stripped}");
}

/// A successor from before hybrid signatures reads the challenge in its own schema, which refuses the `signatures`
/// field, so it stops before it sends anything.
#[tokio::test]
async fn a_successor_from_before_hybrid_signatures_cannot_read_a_holders_challenge() {
    let exchange = Exchange::start("handover-signatures-challenge").await;
    let mut stream = TcpStream::connect(&exchange.address).await.unwrap();
    let mut challenge: serde_json::Value = receive(&mut stream).await.unwrap();
    // A field later than its era's, which it refuses as well, is set aside to show the one this test is about.
    challenge.as_object_mut().unwrap().remove("admission_pq");
    assert_eq!(challenge["signatures"], SIGNATURES);
    let unread = serde_json::from_value::<EarlierChallenge>(challenge).unwrap_err().to_string();
    assert!(unread.contains("unknown field `signatures`"), "{unread}");
}

/// A request its standby key signed on ECDSA alone, for the upgrade from a holder from before hybrid signatures, as
/// a host that strips the challenge's field makes a successor send, is refused before the stop; so is one naming
/// the signatures with no hybrid signature.
#[tokio::test]
async fn a_holder_refuses_a_request_signed_on_ecdsa_alone_before_it_stops() {
    let mut exchange = Exchange::start("handover-signatures-classical").await;
    exchange.make_upgrade_current();
    let config = exchange.successor.file_sha256;
    let (domain, requester) = (exchange.domain(), exchange.requester());
    let classical = |request| signed(domain, request, Some(&requester), Signatures::Classical).unwrap();
    let (mut stream, _, request) = exchange.connect_with(config, classical).await;
    assert!(request.standby_signature.is_some() && request.standby.is_none(), "{request:?}");
    send(&mut stream, &Request { signatures: None, ..request }).await.unwrap();
    let reply = timeout(Duration::from_secs(5), receive(&mut stream)).await.expect("no answer in time").unwrap();
    let Reply::Refused { reason } = reply else { panic!("keys for a request signed on ECDSA alone") };
    assert!(reason.contains("names no signatures"), "{reason}");
    exchange.assert_kept("a request signed on ECDSA alone");

    let (mut stream, _, request) = exchange.connect_with(config, classical).await;
    send(&mut stream, &request).await.unwrap();
    let reply = timeout(Duration::from_secs(5), receive(&mut stream)).await.expect("no answer in time").unwrap();
    let Reply::Refused { reason } = reply else { panic!("keys for a request naming signatures it does not carry") };
    assert!(reason.contains("carries no hybrid signature by a standby key"), "{reason}");
    exchange.assert_kept("a request naming hybrid signatures signed on ECDSA alone");
}

/// The holder takes the standby key's ML-DSA-65 key from what its own enclave verified, never from the request
/// alone: the quote binds its id, and an admission names it. A request whose ML-DSA-65 half another key made, or
/// none, is refused; so is one naming another ML-DSA-65 key with that key's valid half, whether its quote binds the
/// first key's id or, quoted afresh, the admission names it.
#[tokio::test]
async fn a_request_whose_ml_dsa_half_another_key_made_is_refused() {
    let mut exchange = Exchange::start("handover-signatures-replaced").await;
    exchange.make_upgrade_current();
    let (domain, config) = (exchange.domain(), exchange.successor.file_sha256);
    let other = StandbyKeys::for_test(&scratch_dir("handover-signatures-replaced-other"));
    let (own, requester) = (exchange.requesting.keys.clone(), exchange.requester());
    let hybrid = |request| signed(domain, request, Some(&requester), Signatures::Hybrid).unwrap();
    // The ML-DSA-65 half another standby key made over the same request.
    let replaced = |request| {
        let signed = hybrid(request);
        let pq_signature = other.sign_hybrid(member_digest(domain, &signed.request)).unwrap().pq;
        let standby = signed.standby.map(|standby| StandbySignature { pq_signature, ..standby });
        Signed { standby, ..signed }
    };
    // No ML-DSA-65 half.
    let stripped = |request| {
        let signed = hybrid(request);
        let standby = signed.standby.map(|standby| StandbySignature { pq_signature: String::new(), ..standby });
        Signed { standby, ..signed }
    };
    // The address's ECDSA half with another key's ML-DSA-65 key and half, under the quote over the first's id.
    let substituted = |request: [u8; 64]| {
        let signed = hybrid(request);
        let pq_key_id = other.pq_public_key().key_id();
        let bound = standby_report_data(domain, &request, own.address(), &pq_key_id);
        Signed { standby: Some(mixed(&own, &other, member_digest(domain, &bound))), ..signed }
    };
    for (what, sign, says) in [
        ("another key's ML-DSA-65 half", &replaced as &dyn Fn([u8; 64]) -> Signed, "is not standby key"),
        ("no ML-DSA-65 half", &stripped, "is not standby key"),
        ("another ML-DSA-65 key its quote does not bind", &substituted, "binds other data"),
    ] {
        let (mut stream, _, request) = exchange.connect_with(config, sign).await;
        send(&mut stream, &request).await.unwrap();
        let reply = timeout(Duration::from_secs(5), receive(&mut stream)).await.expect("no answer in time").unwrap();
        let Reply::Refused { reason } = reply else { panic!("{what}: the holder answered with more than a refusal") };
        assert!(reason.contains(says), "{what}: {reason}");
        exchange.assert_kept(what);
    }
    // Quoted afresh over the other key's id, as an enclave whose quote a host could forge would: the admission
    // names the first key's ML-DSA-65 key.
    let requote = |request: [u8; 64]| {
        let signed = hybrid(request);
        let pq_key_id = other.pq_public_key().key_id();
        let request = standby_report_data(domain, &request, own.address(), &pq_key_id);
        Signed { request, standby: Some(mixed(&own, &other, member_digest(domain, &request))), ..signed }
    };
    let (mut stream, _, request) = exchange.connect_with(config, requote).await;
    send(&mut stream, &request).await.unwrap();
    let reply = timeout(Duration::from_secs(5), receive(&mut stream)).await.expect("no answer in time").unwrap();
    let Reply::Refused { reason } = reply else { panic!("keys for an ML-DSA-65 key the admission does not name") };
    assert!(reason.contains("the admission names standby key"), "{reason}");
    exchange.assert_kept("an ML-DSA-65 key the admission does not name");
}

/// A confirmation whose ML-DSA-65 half another key made ends nothing: the holder acknowledges none and serves on.
#[tokio::test]
async fn a_confirmation_whose_ml_dsa_half_another_key_made_ends_nothing() {
    let mut exchange = Exchange::start("handover-signatures-confirm").await;
    exchange.make_upgrade_current();
    let head = write_log_tail(&exchange.successor_log, 3, &exchange.old.enclave_key().unwrap());
    let answer = exchange.answer_drain(Ok(head));
    let (mut stream, report_data, request) = exchange.connect(exchange.successor.file_sha256).await;
    send(&mut stream, &request).await.unwrap();
    assert!(matches!(receive(&mut stream).await.unwrap(), Reply::Keys { .. }));
    let digest = crate::handover::confirm_digest(exchange.domain(), &report_data);
    let signature = exchange.old.enclave_key().unwrap().sign_hybrid(digest).unwrap().ecdsa;
    let pq_signature = Some(EnclaveKey::generate().sign_hybrid(digest).unwrap().pq);
    send(&mut stream, &Confirm { signature, pq_signature }).await.unwrap();
    assert!(receive::<Reply>(&mut stream).await.is_err(), "a confirmation another key's half signed was acknowledged");
    assert!(!exchange.run.is_finished(), "it ended the predecessor");

    exchange.take().await.unwrap();
    timeout(Duration::from_secs(5), exchange.run).await.expect("the predecessor ended").unwrap().unwrap();
    assert_eq!(answer.await.unwrap(), 1, "the second successor stopped sequencing again");
}

/// The one handover a successor signs on ECDSA alone: the upgrade into hybrid signatures, whose holder names none. It
/// sends the standby key's ECDSA half and the admission from before the ML-DSA-65 id, confirms on ECDSA alone, takes
/// the holder's acknowledgement on ECDSA alone, and warns.
#[tokio::test]
async fn a_successor_takes_the_keys_from_a_holder_from_before_hybrid_signatures_once_and_warns() {
    let (_guard, mut alerts) = capture_alerts();
    let (successor, successor_dir) = successor_config("handover-signatures-earlier");
    let old = KeySet::generate().unwrap();
    let head = write_log_tail(&successor.node.log_dir, 3, &old.enclave_key().unwrap());
    let mut handed = old.clone();
    handed.predecessor_head = Some(head);
    let (requester, release) = earlier_requester(&successor);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let signer = Some(requester.key.address());
    let era = Era::BeforeHybridSignatures;
    let holder =
        tokio::spawn(hold_as(era, listener, domain_of(&successor), signer, Handed::Keys(Box::new(handed), true)));
    assert_eq!(release, vault_release(&successor));
    let vault = vault_naming(&successor, AccountId(old.enclave_key().unwrap().address()));
    let sealer = MockSealer { launch_digest: UPGRADE };
    let metrics = crate::metrics::Metrics::new();
    let store = take(&successor, &address, (&sealer, &MockAttestor, Some(&requester)), &vault, None, &metrics).await;
    let store = store.expect("the keys of a holder from before hybrid signatures");
    let read = holder.await.unwrap();
    let admission = read.admission.expect("the admission from before the ML-DSA-65 id");
    let operator = eip712::address(operator_key().verifying_key());
    assert_eq!(admitted_by(domain_of(&successor), &admission), Some(operator), "the operator's admission");
    // The keys crossed X-Wing with their seed, which the successor keeps. They carried no X-Wing seed, key-set
    // format 2, so the successor made the encryption key once as they arrived.
    let taken = store.keys().enclave_key().unwrap();
    assert_eq!(taken.pq_public_key(), old.enclave_key().unwrap().pq_public_key(), "the holder's seed was replaced");
    let encryption_key = |key: &crate::tee::EnclaveKey| key.decryption_key().encryption_key().clone();
    assert_ne!(encryption_key(&taken), encryption_key(&old.enclave_key().unwrap()), "the format-2 keys carried one");
    assert!(file_for(&successor_dir, &vault_release(&successor), GENERATION).exists(), "the keys were not sealed");
    let alert = alerts.try_recv().expect("the Warning");
    assert_eq!((alert["alert"].as_str(), alert["level"].as_str()), ("handover_classical_signatures", "WARN"));
    assert_eq!(alert["what"], "keys");
    assert!(alerts.try_recv().is_err(), "one Warning for the one handover");
}

#[tokio::test]
async fn a_successor_takes_the_secrets_from_a_holder_from_before_hybrid_signatures_once_and_warns() {
    let (_guard, mut alerts) = capture_alerts();
    let (successor, _successor_dir) = successor_config("handover-signatures-earlier-secrets");
    let domain = domain_of(&successor);
    let signed = full(1, "a").sign(domain, &operator_key());
    let operator = crate::test_support::classical_operator(signed.signer(domain).unwrap());
    let (requester, _) = earlier_requester(&successor);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let handed = Handed::Secrets(SignedBundle::from_bytes(&signed.to_bytes().unwrap()).unwrap());
    let signer = Some(requester.key.address());
    let holder = tokio::spawn(hold_as(Era::BeforeHybridSignatures, listener, domain, signer, handed));
    let sealer = MockSealer { launch_digest: UPGRADE };
    let parts =
        (&sealer as &dyn crate::tee::sealing::Sealer, &MockAttestor as &dyn crate::tee::Attestor, Some(&requester));
    let taken = crate::handover::fetch_secrets(&successor, &address, parts, operator, &[]).await.unwrap();
    assert!(holder.await.unwrap().secrets_only);
    assert_eq!(taken.bundle.version, 1);
    let alert = alerts.try_recv().expect("the Warning");
    assert_eq!((alert["alert"].as_str(), alert["what"].as_str()), ("handover_classical_signatures", "secrets"));
}

// ── Helpers ──

/// `own`'s address and ECDSA half with `other`'s ML-DSA-65 key and half, over `digest`.
fn mixed(own: &StandbyKeys, other: &StandbyKeys, digest: [u8; 32]) -> StandbySignature {
    StandbySignature {
        key: own.address(),
        pq_public_key: other.pq_public_key().to_base64(),
        signature: own.sign_hybrid(digest).unwrap().ecdsa,
        pq_signature: other.sign_hybrid(digest).unwrap().pq,
    }
}

/// A successor's standby keys, sealed in its sealing directory, with the operator's admission of them from before
/// the ML-DSA-65 id, as the earlier release's `engine admin` writes it there, and its release.
fn earlier_requester(cfg: &NodeConfig) -> (Requester, Release) {
    let dir = &cfg.tee.sealing.as_ref().unwrap().dir;
    let keys = Arc::new(
        StandbyKeys::open_or_seal(dir, Box::new(MockSealer { launch_digest: UPGRADE }), cfg.file_sha256).unwrap(),
    );
    let release = Release { launch_digest: UPGRADE, config_sha256: cfg.file_sha256 };
    let earlier = Admission::sign_classical(&operator_key(), domain_of(cfg), keys.address(), release.id());
    std::fs::write(dir.join(ADMISSION_FILE), serde_json::to_vec(&earlier).unwrap()).unwrap();
    (Requester::with_admission(keys, dir), release)
}
