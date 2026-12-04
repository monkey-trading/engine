//! The KEM between releases. A holder hands over only under X-Wing. It refuses a successor from before X-Wing, which
//! names no KEM, naming both formats, and sequencing goes on. A successor refuses a holder from before X-Wing the same
//! way, before it sends a request, for the keys and for the secrets alone.

use super::*;

use crate::handover::fetch_secrets;

/// Whether `message` names both KEMs and both formats, as a refusal between a release from before X-Wing and one from
/// after it must.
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

#[tokio::test]
async fn a_successor_refuses_a_holder_from_before_x_wing_naming_both_formats_and_sends_it_nothing() {
    let (successor, _successor_dir) = successor_config("handover-kem-successor");
    let named = CurrentRelease {
        id: Release { launch_digest: UPGRADE, config_sha256: successor.file_sha256 }.id(),
        generation: GENERATION,
    };
    let vault = Vault {
        signer: AccountId([0x11; 20]),
        current: Arc::new(Mutex::new(named)),
        rotation: Default::default(),
        synced: Arc::default(),
        scheduled: Default::default(),
        finalized: Default::default(),
    };
    let sealer = MockSealer { launch_digest: UPGRADE };
    for secrets_only in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        // A holder from before X-Wing: its challenge names no KEM, and it takes whatever request follows.
        let holder = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let challenge = Challenge { nonce: hex::encode([0x5c; 32]), standby: true, kem: None };
            send(&mut stream, &challenge).await.unwrap();
            receive::<Request>(&mut stream).await.is_ok()
        });
        let refused = if secrets_only {
            fetch_secrets(&successor, &address, (&sealer, &MockAttestor, None), AccountId([0x22; 20]), &[]).await.err()
        } else {
            let metrics = crate::metrics::Metrics::new();
            take(&successor, &address, (&sealer, &MockAttestor, None), &vault, None, &metrics).await.err()
        };
        let refused = format!("{:#}", refused.expect("took from a holder from before X-Wing"));
        assert!(names_both_formats(&refused) && refused.contains("the predecessor speaks"), "{refused}");
        assert!(!holder.await.unwrap(), "secrets only {secrets_only}: a request went to the holder");
    }
}
