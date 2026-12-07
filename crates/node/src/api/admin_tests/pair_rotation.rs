//! A rotation naming an ML-DSA-65 key id stays out of a log that records none for the operator: the engine would refuse
//! the id and spend the nonce, while the release before reads the command without it, as signed by no key, and spends
//! none. The node refuses it before the log, and so does `engine admin`, before it signs.

use super::*;

#[tokio::test]
async fn a_rotation_naming_an_ml_dsa_key_stays_out_of_a_log_recording_no_id() {
    let node = Node::classical("pair-rotation-early").await;
    let next = SigningKey::from_slice(&[0x55; 32]).unwrap();
    let address = engine_core::eip712::address(next.verifying_key());
    let pq_key_id = Some(crate::admin::PqKey::twin(&next).public_key().key_id());
    let logged = node.entries().len();
    let pair = node.sign(0, AdminCommand::RotateOperator { address, pq_key_id }, NOW + 60_000);
    let (status, body) = node.post("/v1/admin", serde_json::to_value(&pair).unwrap()).await;
    let refused = Some(crate::api::admin::PAIR_ROTATION_TOO_EARLY);
    assert_eq!((status, body["error"].as_str()), (StatusCode::BAD_REQUEST, refused));
    assert_eq!(node.entries().len(), logged, "the request entered the log");
    // The address alone rotates, on the nonce the refusal left unspent.
    let alone = node.sign(0, AdminCommand::RotateOperator { address, pq_key_id: None }, NOW + 60_000);
    let (status, events) = node.post("/v1/admin", serde_json::to_value(&alone).unwrap()).await;
    assert_eq!((status, events), (StatusCode::OK, serde_json::json!([{ "type": "admin_applied" }])));
}

#[tokio::test]
async fn engine_admin_refuses_a_rotation_naming_an_ml_dsa_key_before_the_log_records_an_id() {
    let node = Node::classical("cli-pair-rotation").await;
    let url = format!("https://{}", node.serve().await);
    let dir = scratch_dir("cli-pair-rotation-passphrase");
    fs::create_dir_all(&dir).unwrap();
    let passphrase = dir.join("passphrase");
    fs::write(&passphrase, format!("{}\n", crate::test_support::DEV_PQ_PASSPHRASE)).unwrap();
    let file = std::path::Path::new(DEV_CONFIG).with_file_name("dev-operator-pq.json");
    let (file, passphrase) = (file.to_str().unwrap(), passphrase.to_str().unwrap());
    let next = "0x5555555555555555555555555555555555555555";
    let rest = ["rotate-operator", next, "--new-pq-key-file", file, "--new-pq-passphrase-file", passphrase];
    let key = crate::test_support::dev_operator_env();
    let err = admin::run_with_clock(node.args(&url, &rest), key, || NOW).await.unwrap_err();
    assert!(format!("{err:#}").contains("records no ML-DSA-65 key id for the operator yet"), "{err:#}");
    assert!(admin_entries(&node.entries()).is_empty());
}
