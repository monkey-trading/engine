//! A stint its `until` ends while it still connects ends there, with nothing appended, rather than at
//! the connection's timeout: an operator that takes the connection and never completes the handshake
//! holds a member waiting to take its turn for its retry pause alone.

use super::*;

use std::time::Instant;

use crate::standby::follow::follow_until;

#[tokio::test]
async fn a_stint_its_until_ends_while_connecting_returns_at_once() {
    let dir = scratch_dir("standby-follow-connecting");
    let (mut writer, mut copied) = open_copy(&dir, 100, Chain::new(DOMAIN, enclave())).unwrap();
    // An operator that accepts each connection and never answers it.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let holding = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    let (ended, until) = tokio::sync::watch::channel(false);
    let (cfg, followed) = (config(), Followed::from_standby(&standby_section(port)));
    let started = Instant::now();
    let budget = (Duration::from_secs(60), Some(until));
    let signer = enclave_signer();
    let stint = follow_until(&mut writer, &mut copied, &cfg, (&followed, &signer), budget, None, None);
    let end = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        ended.send_replace(true);
    };
    let (stinted, ()) = tokio::join!(tokio::time::timeout(Duration::from_secs(10), stint), end);
    let failed = stinted.expect("the stint waited past its end for the handshake").unwrap_err();
    assert!(format!("{failed:#}").contains("before the stream"), "the stint failed as {failed:#}");
    assert!(started.elapsed() < Duration::from_secs(5), "the stint ended at {:?}", started.elapsed());
    holding.abort();
}

#[tokio::test]
async fn a_stints_handshake_spends_its_budget() {
    let dir = scratch_dir("standby-follow-handshake-budget");
    let (mut writer, mut copied) = open_copy(&dir, 100, Chain::new(DOMAIN, enclave())).unwrap();
    // An operator that accepts each connection and never answers it.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let holding = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    let (cfg, followed, signer) = (config(), Followed::from_standby(&standby_section(port)), enclave_signer());
    let started = Instant::now();
    let budget = Duration::from_secs(1);
    let stint =
        crate::standby::follow::follow(&mut writer, &mut copied, &cfg, (&followed, &signer), budget, None, None);
    let stinted = tokio::time::timeout(Duration::from_secs(10), stint).await.expect("the handshake outran the budget");
    assert!(stinted.is_err(), "a stint that never connected failed");
    assert!(started.elapsed() < Duration::from_secs(3), "the stint ended at {:?}", started.elapsed());
    holding.abort();
}

#[tokio::test]
async fn a_standbys_key_read_and_its_stream_share_one_budget() {
    let dir = scratch_dir("standby-standby-key-budget");
    let (mut writer, mut copied) = open_copy(&dir, 100, Chain::new(DOMAIN, enclave())).unwrap();
    // An operator that holds its stream open and sends nothing.
    let (port, server, _) = operator_stream(Vec::new()).await;
    let key = EnclaveKey::test_key().pq_public_key().clone();
    let mut keys = crate::standby::OperatorKeys::fixed_after(key, Duration::from_millis(1_500));
    let (cfg, followed) = (config(), Followed::from_standby(&standby_section(port)));
    let (budget, started) = (Duration::from_secs(2), Instant::now());
    let stinted =
        crate::standby::follow::standby_stint(&mut writer, &mut copied, &cfg, (&mut keys, &followed), budget).await;
    let ran = started.elapsed();
    // The stand-in sends no frame, so the stint ends as one that heard nothing, at the budget's end.
    let failed = format!("{:#}", stinted.unwrap_err());
    assert!(failed.contains("no frame"), "the stint failed as {failed}");
    assert!(ran >= budget && ran < budget + Duration::from_millis(750), "the stint ran {ran:?} of a {budget:?} budget");
    server.abort();
}
