//! A follow requires the operator's chain points: a forged point ends the stint at once, and a stream
//! whose points stop ends it at the deadline, its entries taken as their ECDSA signatures verified. The
//! operator's signed close ends a stint as a WebSocket close does, and its bare point as its trusted time
//! halts confirms the frames before the halt, so the connection outlives the deadline. A slow read of the
//! key spends the stint's budget, not a budget of its own.

use super::*;

use std::time::Instant;

#[tokio::test]
async fn a_stint_fails_at_a_forged_point_and_takes_nothing_from_it_on() {
    let operator = scratch_dir("standby-forged-point-operator");
    ticks(&operator, 2).await;
    let messages = log_messages(&operator, Offset::start_of(0));
    let mut frames: Vec<_> = messages.iter().take(3).map(|message| (By::Operator, message.clone())).collect();
    frames.push((By::ForgedPoint, messages[3].clone()));
    let (port, server, _) = operator_stream(frames).await;
    let dir = scratch_dir("standby-forged-point");
    let (mut writer, mut copied) = open_copy(&dir, 100, Chain::new(DOMAIN, enclave())).unwrap();
    let following = (&Followed::from_standby(&standby_section(port)), &enclave_signer());
    let err =
        follow(&mut writer, &mut copied, &config(), following, Duration::from_secs(5), None, None).await.unwrap_err();
    assert!(format!("{err:#}").contains("ML-DSA signature is not the attested key's"), "{err:#}");
    drop(writer);
    assert_eq!(entries(&dir), log_entries(&operator)[..3]);
    server.abort();
}

#[tokio::test]
async fn a_stint_whose_points_stop_fails_at_the_deadline() {
    let operator = scratch_dir("standby-stripped-points-operator");
    ticks(&operator, 2).await;
    let messages = log_messages(&operator, Offset::start_of(0));
    let mut frames = vec![(By::Operator, messages[0].clone())];
    frames.extend(messages.iter().skip(1).take(3).map(|message| (By::Unpointed, message.clone())));
    // The stand-in holds the connection open after its frames, as a host that stripped the points would.
    let (port, server, _) = operator_stream(frames).await;
    let dir = scratch_dir("standby-stripped-points");
    let (mut writer, mut copied) = open_copy(&dir, 100, Chain::new(DOMAIN, enclave())).unwrap();
    let following = (&Followed::from_standby(&standby_section(port)), &enclave_signer());
    let started = Instant::now();
    let err =
        follow(&mut writer, &mut copied, &config(), following, Duration::from_secs(30), None, None).await.unwrap_err();
    let budget = engine_wire::MAX_HEARTBEAT_INTERVAL_MS + engine_wire::PQ_GRACE_MS;
    assert!(format!("{err:#}").contains(&format!("confirmed frame 1 within {budget} ms")), "{err:#}");
    let waited = started.elapsed();
    assert!(waited >= Duration::from_millis(budget) && waited < Duration::from_secs(15), "{waited:?}");
    drop(writer);
    // Nothing is held back: the entries were taken as their frames' ECDSA signatures verified.
    assert_eq!(entries(&dir), log_entries(&operator)[..4]);
    server.abort();
}

#[tokio::test]
async fn a_stint_ends_at_the_operators_signed_close_with_its_entries() {
    let operator = scratch_dir("standby-signed-close-operator");
    ticks(&operator, 2).await;
    let messages = log_messages(&operator, Offset::start_of(0));
    let mut frames = vec![(By::Operator, messages[0].clone())];
    frames.extend(messages[1..3].iter().map(|message| (By::Unpointed, message.clone())));
    let close = serde_json::json!({ "type": "close", "reason": "the server stopped" }).to_string();
    frames.push((By::Operator, close));
    // The stand-in holds the connection open after the close: the stint ends at the close, not its budget.
    let (port, server, _) = operator_stream(frames).await;
    let dir = scratch_dir("standby-signed-close");
    let (mut writer, mut copied) = open_copy(&dir, 100, Chain::new(DOMAIN, enclave())).unwrap();
    let following = (&Followed::from_standby(&standby_section(port)), &enclave_signer());
    let started = Instant::now();
    follow(&mut writer, &mut copied, &config(), following, Duration::from_secs(30), None, None).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    drop(writer);
    assert_eq!(entries(&dir), log_entries(&operator)[..3]);
    server.abort();
}

#[tokio::test]
async fn a_bare_point_as_the_operators_time_halts_keeps_the_stint_past_the_deadline() {
    let operator = scratch_dir("standby-halt-point-operator");
    ticks(&operator, 2).await;
    let messages = log_messages(&operator, Offset::start_of(0));
    let mut frames = vec![(By::Operator, messages[0].clone())];
    frames.extend(messages[1..3].iter().map(|message| (By::Unpointed, message.clone())));
    // Trusted time halts: the operator confirms the frames it sent, then sends nothing it must sign.
    frames.push((By::BarePoint, String::new()));
    let (port, server, _) = operator_stream(frames).await;
    let dir = scratch_dir("standby-halt-point");
    let (mut writer, mut copied) = open_copy(&dir, 100, Chain::new(DOMAIN, enclave())).unwrap();
    let following = (&Followed::from_standby(&standby_section(port)), &enclave_signer());
    let budget = engine_wire::MAX_HEARTBEAT_INTERVAL_MS + engine_wire::PQ_GRACE_MS + 1_500;
    let started = Instant::now();
    let cfg = config();
    follow(&mut writer, &mut copied, &cfg, following, Duration::from_millis(budget), None, None).await.unwrap();
    assert!(started.elapsed() >= Duration::from_millis(budget), "the stint ran its budget");
    drop(writer);
    assert_eq!(entries(&dir), log_entries(&operator)[..3]);
    server.abort();
}

#[tokio::test]
async fn a_stints_key_read_and_its_stream_share_one_budget() {
    let operator = scratch_dir("standby-key-budget-operator");
    ticks(&operator, 2).await;
    let dir = scratch_dir("standby-key-budget-copy");
    copy_log(&operator, &dir);
    let key = EnclaveKey::test_key().pq_public_key().clone();
    let read = Duration::from_millis(1_500);
    let mut follower = Follower::open(&dir, 1024, DOMAIN, enclave(), [enclave()].into(), None, |_| {})
        .unwrap()
        .with_operator_keys(crate::standby::OperatorKeys::fixed_after(key, read));
    let (tip, _) = follower.tip().unwrap();
    let frames = log_messages(&operator, Offset::start_of(tip)).into_iter().map(|message| (By::Operator, message));
    // The stand-in holds its stream open: the stint runs to the end of its budget.
    let (port, server, _) = operator_stream(frames.collect()).await;
    let (budget, started) = (Duration::from_secs(2), Instant::now());
    follower.stint(&config(), &Followed::from_standby(&standby_section(port)), budget).await.unwrap();
    let ran = started.elapsed();
    assert!(ran >= budget && ran < budget + read / 2, "the stint ran {ran:?} of a {budget:?} budget");
    server.abort();
}
