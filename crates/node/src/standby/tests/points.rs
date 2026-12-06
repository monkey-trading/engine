//! A follow requires the operator's chain points: a forged point ends the stint at once, and a stream
//! whose points stop ends it at the deadline, its entries taken as their ECDSA signatures verified.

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
