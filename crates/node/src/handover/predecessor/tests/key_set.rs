//! The key-set format between releases. A successor from before the hybrid identity cannot read a holder's challenge,
//! which states format 3, whose keys carry an ML-DSA-65 seed and an X-Wing seed. A holder rejects a request for the
//! keys that states another format, or none, or states it outside the request's quote, before its stop. A successor
//! receives the format-2 keys of a holder from before the encryption key and adds the encryption key.

use serde::Deserialize;

use super::*;

use super::kem::frozen::{Era, Handed, hold_as};
use super::kem::{vault_naming, vault_release};
use crate::handover::admission::Admission;
use crate::handover::{Format, KEY_SET_FORMAT, OneTimeKey, Requester, request_report_data_in};
use crate::secrets::tests::operator_key;
use crate::standby_key::StandbyKeys;

/// The challenge a release with X-Wing and from before the hybrid identity reads: every field it knows, and no other.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "the fields hold the schema that release parses")]
struct XWingChallenge {
    nonce: String,
    #[serde(default)]
    standby: bool,
    #[serde(default)]
    kem: Option<u16>,
}

/// Such a successor reads the challenge in its own schema, which refuses the `key_set` field, so it stops before it
/// sends anything.
#[tokio::test]
async fn a_successor_from_before_the_hybrid_identity_cannot_read_a_holders_challenge() {
    let exchange = Exchange::start("handover-key-set-challenge").await;
    let mut stream = TcpStream::connect(&exchange.address).await.unwrap();
    let mut challenge: serde_json::Value = receive(&mut stream).await.unwrap();
    // A field later than its era's, which it refuses as well, is set aside to show the one this test is about.
    challenge.as_object_mut().unwrap().remove("admission_pq");
    assert_eq!(challenge["key_set"], KEY_SET_FORMAT);
    let unread = serde_json::from_value::<XWingChallenge>(challenge).unwrap_err().to_string();
    assert!(unread.contains("unknown field `key_set`"), "{unread}");
}

/// A request for the keys naming no format, as only a connection altered after the challenge carries, or another
/// format, is refused before the stop.
#[tokio::test]
async fn a_holder_refuses_a_request_for_the_keys_naming_no_key_set_or_another_before_it_stops() {
    let mut exchange = Exchange::start("handover-key-set-holder").await;
    exchange.make_upgrade_current();
    let config = exchange.successor.file_sha256;
    let refused =
        [(None, "names no key-set format"), (Some(1), "reads key-set format 1"), (Some(2), "reads key-set format 2")];
    for (key_set, said) in refused {
        let (mut stream, _, request) = exchange.connect(config).await;
        send(&mut stream, &Request { key_set, ..request }).await.unwrap();
        let reply = timeout(Duration::from_secs(5), receive(&mut stream)).await.expect("no answer in time").unwrap();
        let Reply::Refused { reason } = reply else { panic!("{said}: the holder answered with more than a refusal") };
        assert!(reason.contains(said), "{said}: {reason}");
    }
    assert!(exchange.drains.try_recv().is_err(), "sequencing stopped");
    assert!(!exchange.run.is_finished(), "the holder stopped serving");
}

/// A successor from before the hybrid identity, once a host strips the format from the holder's challenge, quotes a
/// request naming none. A host that then states this release's format in it is rejected before the stop: the format is
/// under the request's quote and standby signature, as the tag of its report data.
#[tokio::test]
async fn a_holder_refuses_a_format_named_outside_the_requests_quote_before_it_stops() {
    let mut exchange = Exchange::start("handover-key-set-unquoted").await;
    exchange.make_upgrade_current();
    let mut stream = TcpStream::connect(&exchange.address).await.unwrap();
    let challenge: Challenge = receive(&mut stream).await.unwrap();
    let challenge: [u8; 32] = hex::decode(challenge.nonce).unwrap().try_into().unwrap();
    let (_, public) = OneTimeKey::generate(Format::XWing);
    let reads = crate::handover::tail::version_name(engine_core::protocol::ProtocolVersion::LATEST);
    let config = exchange.successor.file_sha256;
    let unnamed = (Format::XWing, None);
    let quoted = request_report_data_in(unnamed, exchange.domain(), &challenge, &public, &config, &reads).unwrap();
    let signed = exchange.signed(quoted);
    let platform = Platform { launch_digest: UPGRADE, policy: 0, tcb: 0 };
    let quoting = Quoting { provider: TeeProvider::Mock, processor: None, kds_base: "https://kds.test" };
    let request = Request {
        public_key: hex::encode(&public),
        kem: Some(KEM_ID),
        key_set: Some(KEY_SET_FORMAT),
        config_sha256: hex::encode(config),
        log_tip: None,
        tail: None,
        reads,
        secrets_only: false,
        binding: None,
        signatures: Some(crate::handover::SIGNATURES),
        standby: signed.standby,
        standby_signature: None,
        admission: signed.admission,
        evidence: evidence::produce(&quoting, &MockAttestor, &platform, signed.request).await.unwrap(),
    };
    send(&mut stream, &request).await.unwrap();
    let reply = timeout(Duration::from_secs(5), receive(&mut stream)).await.expect("no answer in time").unwrap();
    let Reply::Refused { reason } = reply else { panic!("the holder answered with more than a refusal") };
    assert!(reason.contains("quote binds other data"), "{reason}");
    assert!(exchange.drains.try_recv().is_err(), "sequencing stopped");
    assert!(!exchange.run.is_finished(), "the holder stopped serving");
}

/// The upgrade into the encryption key. The holder signs on both halves and hands over keys of format 2, which carry
/// no X-Wing seed. The successor asks for format 2 in hybrid signatures, keeps the holder's signing keys, makes the
/// encryption key once as the keys arrive, and raises no alert.
#[tokio::test]
async fn a_successor_takes_format_2_keys_from_a_holder_with_hybrid_signatures_and_adds_the_encryption_key() {
    let (_guard, mut alerts) = capture_alerts();
    let (successor, successor_dir) = successor_config("handover-key-set-before-encryption");
    let old = KeySet::generate().unwrap();
    let head = write_log_tail(&successor.node.log_dir, 3, &old.enclave_key().unwrap());
    let mut handed = old.clone();
    handed.predecessor_head = Some(head);
    let domain = domain_of(&successor);
    let dir = &successor.tee.sealing.as_ref().unwrap().dir;
    let sealer = Box::new(MockSealer { launch_digest: UPGRADE });
    let keys = Arc::new(StandbyKeys::open_or_seal(dir, sealer, successor.file_sha256).unwrap());
    let release = vault_release(&successor);
    let standby = (keys.address(), keys.pq_public_key().key_id());
    let admission = Admission::sign(&operator_key(), domain, standby, release.id());
    let requester = Requester { key: keys.clone(), admission: Some(admission) };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let signer = Some(keys.address());
    let era = Era::BeforeEncryptionKey;
    let holder = tokio::spawn(hold_as(era, listener, domain, signer, Handed::Keys(Box::new(handed), true)));
    let vault = vault_naming(&successor, AccountId(old.enclave_key().unwrap().address()));
    let metrics = crate::metrics::Metrics::new();
    let sealer = MockSealer { launch_digest: UPGRADE };
    let store = take(&successor, &address, (&sealer, &MockAttestor, Some(&requester)), &vault, None, &metrics).await;
    let store = store.expect("the keys of a holder from before the encryption key");
    let read = holder.await.unwrap();
    assert_eq!((read.key_set, read.signatures), (Some(2), Some(crate::handover::SIGNATURES)));
    let (taken, old) = (store.keys().enclave_key().unwrap(), old.enclave_key().unwrap());
    assert_eq!((taken.address(), taken.pq_public_key()), (old.address(), old.pq_public_key()), "another identity");
    let encryption_key = |key: &crate::tee::EnclaveKey| key.decryption_key().encryption_key().clone();
    assert_ne!(encryption_key(&taken), encryption_key(&old), "the format-2 keys carried the holder's encryption key");
    assert!(file_for(&successor_dir, &release, GENERATION).exists(), "the keys were not sealed");
    assert!(alerts.try_recv().is_err(), "a handover in hybrid signatures warns of nothing");
}
