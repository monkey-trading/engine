//! A follow that finds the operator's log cut back below its copy, by an entry or a signed head, stops
//! and keeps its copy.

use super::*;

#[tokio::test]
async fn follow_stops_at_an_operator_cut_back_and_keeps_its_copy() {
    let operator = scratch_dir("standby-cut-back-operator");
    ticks(&operator, 8).await;
    let dir = scratch_dir("standby-cut-back-copy");
    copy_log(&operator, &dir);
    let before = log_entries(&dir);
    let (mut writer, mut copied) = open_copy(&dir, 100, Chain::new(DOMAIN, enclave())).unwrap();
    let head = copied.head().unwrap();
    // The host cuts the operator's log back and restarts it, and it sequences other commands past
    // the copy's head.
    cut_back(&operator, head.seq);
    ticks(&operator, 10).await;
    let frames = log_messages(&operator, Offset::start_of(head.seq)).into_iter().map(|message| (By::Operator, message));
    let (port, server, request) = operator_stream(frames.collect()).await;

    let err = follow(
        &mut writer,
        &mut copied,
        &config(),
        (&Followed::from_standby(&standby_section(port)), &enclave_signer()),
        Duration::from_secs(5),
        None,
        None,
    )
    .await
    .unwrap_err();
    let rollback = rollback_of(&err).unwrap_or_else(|| panic!("a rollback: {err:#}"));
    assert_eq!(rollback.copy_head, Some(head));
    assert!(rollback.evidence.starts_with(&format!("its entry at {}:0 differs", head.seq)), "{}", rollback.evidence);
    assert!(request.await.unwrap().contains(&format!("from={}", head.seq)));
    drop(writer);
    // The copy is as it was, and still replays to its roots.
    assert_eq!(log_entries(&dir), before);
    crate::sequencer::replay_path(&dir).unwrap();
    server.abort();
}

#[tokio::test]
async fn follow_stops_at_a_signed_head_behind_its_copy() {
    let operator = scratch_dir("standby-head-behind-operator");
    ticks(&operator, 2).await;
    let dir = scratch_dir("standby-head-behind-copy");
    copy_log(&operator, &dir);
    let before = log_entries(&dir);
    let (mut writer, mut copied) = open_copy(&dir, 100, Chain::new(DOMAIN, enclave())).unwrap();
    let head = copied.head().unwrap();
    let behind = Offset::start_of(head.seq - 1);
    let heartbeat = serde_json::json!({ "type": "heartbeat", "head": behind.to_string() }).to_string();
    let (port, server, _) = operator_stream(vec![(By::Operator, heartbeat)]).await;

    let err = follow(
        &mut writer,
        &mut copied,
        &config(),
        (&Followed::from_standby(&standby_section(port)), &enclave_signer()),
        Duration::from_secs(5),
        None,
        None,
    )
    .await
    .unwrap_err();
    let rollback = rollback_of(&err).unwrap_or_else(|| panic!("a rollback: {err:#}"));
    assert_eq!(
        rollback.evidence,
        format!("its signed head is {behind}, so it no longer holds the copy's entries after {behind} through {head}")
    );
    drop(writer);
    assert_eq!(log_entries(&dir), before);
    server.abort();
}
