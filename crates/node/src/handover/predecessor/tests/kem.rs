//! The KEM between releases. A holder hands over only under X-Wing, and refuses a successor from before X-Wing, which
//! names no KEM, naming both formats, while sequencing goes on. A successor takes the keys and the secrets from a holder
//! from before X-Wing once, over DHKEM(X25519) in that release's format, and raises `handover_classical_kem`. It refuses
//! a holder naming any other KEM before it sends a request.

use super::*;

use crate::handover::kem::{self, ClassicalKx, Format};
use crate::handover::{fetch_secrets, hpke_info, keys_report_data_in, request_report_data_in, secrets};
use crate::secrets::SignedBundle;
use crate::secrets::tests::{full, operator_key};
use crate::test_support::capture_alerts;

/// Whether `message` names both KEMs and both formats, as a holder's refusal of a release from before X-Wing must.
fn names_both_formats(message: &str) -> bool {
    ["DHKEM(X25519)", "handover request v3", "X-Wing", "KEM 0x647a", "handover request v4"]
        .iter()
        .all(|part| message.contains(part))
}

#[test]
fn a_peer_naming_x_wing_passes_and_any_other_is_refused_naming_what_each_side_speaks() {
    crate::handover::ensure_kem("the successor", Some(KEM_ID)).unwrap();
    let before = crate::handover::ensure_kem("the successor", None).unwrap_err().to_string();
    assert!(names_both_formats(&before) && before.starts_with("the successor speaks"), "{before}");
    let other = crate::handover::ensure_kem("the enclave", Some(0x0020)).unwrap_err().to_string();
    assert!(other.contains("KEM 0x0020") && other.contains("KEM 0x647a"), "{other}");
    assert_eq!(Format::of_holder(Some(KEM_ID)).unwrap(), Format::XWing);
    assert_eq!(Format::of_holder(None).unwrap(), Format::Classical);
    assert!(Format::of_holder(Some(0x0020)).is_err());
}

#[tokio::test]
async fn a_holder_refuses_a_successor_from_before_x_wing_naming_both_formats_and_sequencing_goes_on() {
    let mut exchange = Exchange::start("handover-kem-holder").await;
    exchange.make_upgrade_current();
    let config = exchange.successor.file_sha256;
    // As a release from before X-Wing asks: an X25519 key, and no KEM named. Then another KEM, and X-Wing named over
    // a key that is not one.
    for (kem, x25519, said) in
        [(None, true, "handover request v3"), (Some(0x0020), false, "KEM 0x0020"), (Some(KEM_ID), true, "X-Wing key")]
    {
        let (mut stream, _, request) = exchange.connect(config).await;
        let public_key = if x25519 { hex::encode([7u8; 32]) } else { request.public_key.clone() };
        send(&mut stream, &Request { public_key, kem, ..request }).await.unwrap();
        let reply = timeout(Duration::from_secs(5), receive(&mut stream)).await.expect("no answer in time").unwrap();
        let Reply::Refused { reason } = reply else { panic!("{said}: the holder answered with more than a refusal") };
        assert!(reason.contains(said), "{said}: {reason}");
        if kem.is_none() {
            assert!(names_both_formats(&reason), "{reason}");
        }
    }
    assert!(exchange.drains.try_recv().is_err(), "sequencing stopped");
    assert!(!exchange.run.is_finished(), "the holder stopped serving");
}

/// What a holder from before X-Wing hands over: the keys, or the secrets alone.
enum Handed {
    Keys(KeySet),
    Secrets(SignedBundle),
}

/// A holder from before X-Wing over loopback: a challenge naming no KEM, and an answer to the request in that release's
/// format, the KEM DHKEM(X25519) and the tags before X-Wing's, acknowledging a confirmation with the handed-over key.
async fn classical_holder(listener: TcpListener, domain: CheckpointDomain, config: [u8; 32], handed: Handed) {
    let (mut stream, _) = listener.accept().await.unwrap();
    let challenge = [0x5c; 32];
    send(&mut stream, &Challenge { nonce: hex::encode(challenge), standby: true, kem: None }).await.unwrap();
    let request: Request = receive(&mut stream).await.unwrap();
    assert_eq!(request.kem, None, "a field the holder does not read, which it refuses");
    let public_key = hex::decode(&request.public_key).unwrap();
    assert_eq!(public_key.len(), 32, "an X25519 key");
    let quoting = Quoting { provider: TeeProvider::Mock, processor: None, kds_base: "https://kds.test" };
    let platform = Platform { launch_digest: RELEASE, policy: 0, tcb: 0 };
    match handed {
        Handed::Keys(keys) => {
            let requested =
                request_report_data_in(Format::Classical, domain, &challenge, &public_key, &config, &request.reads);
            let plaintext = serde_json::to_vec(&keys).unwrap();
            let info = hpke_info(Format::Classical, domain);
            let (encapped_key, ciphertext) =
                kem::seal_in::<ClassicalKx>(&info, &public_key, &requested, &plaintext).unwrap();
            let bound = keys_report_data_in(Format::Classical, domain, &requested, &encapped_key, &ciphertext);
            let evidence = evidence::produce(&quoting, &MockAttestor, &platform, bound).await.unwrap();
            let (encapped_key, ciphertext) = (hex::encode(encapped_key), hex::encode(ciphertext));
            send(&mut stream, &Reply::Keys { encapped_key, ciphertext, evidence }).await.unwrap();
            let _: Confirm = receive(&mut stream).await.unwrap();
            let signature = keys.enclave_key().unwrap().sign_digest(confirmed_digest(domain, &requested));
            send(&mut stream, &Reply::Confirmed { signature }).await.unwrap();
        }
        Handed::Secrets(signed) => {
            assert!(request.secrets_only);
            let requested =
                secrets::request_report_data_in(Format::Classical, domain, &challenge, &public_key, &config);
            let info = secrets::hpke_info_in(Format::Classical, domain);
            let (encapped_key, ciphertext) =
                kem::seal_in::<ClassicalKx>(&info, &public_key, &requested, &signed.to_bytes().unwrap()).unwrap();
            let bound =
                secrets::reply_report_data_in(Format::Classical, domain, &requested, &encapped_key, &ciphertext);
            let evidence = evidence::produce(&quoting, &MockAttestor, &platform, bound).await.unwrap();
            let (encapped_key, ciphertext) = (hex::encode(encapped_key), hex::encode(ciphertext));
            send(&mut stream, &Reply::Secrets { encapped_key, ciphertext, evidence }).await.unwrap();
        }
    }
}

/// The vault naming the successor's release, with `signer` as its signer.
fn vault_naming(successor: &NodeConfig, signer: AccountId) -> Vault {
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
    let holder =
        tokio::spawn(classical_holder(listener, domain_of(&successor), successor.file_sha256, Handed::Keys(handed)));
    let vault = vault_naming(&successor, AccountId(old.enclave_key().unwrap().address()));
    let sealer = MockSealer { launch_digest: UPGRADE };
    let metrics = crate::metrics::Metrics::new();
    let store = take(&successor, &address, (&sealer, &MockAttestor, None), &vault, None, &metrics).await.unwrap();
    holder.await.unwrap();
    assert_eq!(store.keys().enclave_key().unwrap().address(), old.enclave_key().unwrap().address());
    assert!(file_for(&successor_dir, &vault_release(&successor), GENERATION).exists(), "the keys were not sealed");
    let alert = alerts.try_recv().expect("the Warning");
    assert_eq!((alert["alert"].as_str(), alert["level"].as_str()), ("handover_classical_kem", "WARN"));
    assert_eq!(alert["what"], "keys");
    assert!(alert["holder"].contains("handover request v3"), "{alert:?}");
    assert!(alerts.try_recv().is_err(), "one Warning for the one handover");
}

#[tokio::test]
async fn a_successor_takes_the_secrets_from_a_holder_from_before_x_wing_once_over_x25519_and_warns() {
    let (_guard, mut alerts) = capture_alerts();
    let (successor, _successor_dir) = successor_config("handover-kem-classical-secrets");
    let domain = domain_of(&successor);
    let signed = full(1, "a").sign(domain, &operator_key());
    let operator = signed.signer(domain).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let handed = Handed::Secrets(SignedBundle::from_bytes(&signed.to_bytes().unwrap()).unwrap());
    let holder = tokio::spawn(classical_holder(listener, domain, successor.file_sha256, handed));
    let sealer = MockSealer { launch_digest: UPGRADE };
    let taken = fetch_secrets(&successor, &address, (&sealer, &MockAttestor, None), operator, &[]).await.unwrap();
    holder.await.unwrap();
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
            let challenge = Challenge { nonce: hex::encode([0x5c; 32]), standby: true, kem: Some(0x0020) };
            send(&mut stream, &challenge).await.unwrap();
            receive::<Request>(&mut stream).await.is_ok()
        });
        let refused = if secrets_only {
            fetch_secrets(&successor, &address, (&sealer, &MockAttestor, None), AccountId([0x22; 20]), &[]).await.err()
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
fn vault_release(successor: &NodeConfig) -> Release {
    Release { launch_digest: UPGRADE, config_sha256: successor.file_sha256 }
}
