//! The operator's ML-DSA-65 key at a start: a node whose config names it activates `V108`, recording its id in the
//! activation's batch on a log that recorded the operator without it, a node whose config names none stops at
//! `V107`, and a start refuses a log recording another id, or past `V107` under a config naming none, writing
//! nothing.

use super::*;

#[test]
fn a_classical_log_records_the_configs_ml_dsa_key_id_with_the_activation_that_needs_it() {
    let dir = scratch_dir("pq-key-activation");
    let operator = dev_config().operator().unwrap();
    let pq_key_id = operator.pq_key_id.expect("the dev config names the operator's ML-DSA-65 key");
    // A start under a config naming no ML-DSA-65 key stops at the version before the hybrid key.
    let classical = Operator { pq_key_id: None, ..operator };
    recover_as(&dir, classical).unwrap().activate_protocol().unwrap();
    let engine = replay(&log_entries(&dir)).unwrap().engine;
    assert_eq!(engine.protocol_version(), ProtocolVersion::V107);
    assert_eq!(engine.operator().copied(), Some(classical));
    let written = commands(&log_entries(&dir)).len();

    // The next start, naming the key, records its id and activates `V108` at the next seqs.
    recover_as(&dir, operator).unwrap().activate_protocol().unwrap();
    let entries = log_entries(&dir);
    let cmds = commands(&entries);
    assert_eq!(
        cmds[written..],
        [
            Command::Admin(AdminCommand::SetOperatorPqKey { pq_key_id }),
            Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST }),
        ]
    );
    let engine = replay(&entries).unwrap().engine;
    assert_eq!(engine.protocol_version(), ProtocolVersion::LATEST);
    assert_eq!(engine.operator().copied(), Some(operator));
}

#[test]
fn a_start_refuses_a_log_recording_another_ml_dsa_key_or_one_past_v107_under_a_config_naming_none() {
    let dir = scratch_dir("pq-key-mismatch");
    let operator = dev_config().operator().unwrap();
    let mut seq = recover_as(&dir, operator).unwrap();
    seq.activate_protocol().unwrap();
    // The operator signs a rotation to the next key's pair, which names it the successor.
    let next_key = SigningKey::from_slice(&[0x55; 32]).unwrap();
    let next = eip712::address(next_key.verifying_key());
    let pq_key_id = Some(crate::admin::PqKey::twin(&next_key).public_key().key_id());
    let key = SigningKey::from_slice(&[RECORDED_SEED; 32]).unwrap();
    let rotation = AdminCommand::RotateOperator { address: next, pq_key_id };
    let nonce = seq.engine.next_request_nonce(operator.address);
    let signed = sign(&key, &operator, rotation, nonce, seq.engine.now() + 60_000);
    let events = seq.sequence(Command::SignedAdmin(Box::new(signed))).unwrap().expect("admitted");
    assert_eq!(events.last(), Some(&Event::AdminApplied), "{events:?}");
    seq.flush().unwrap();
    drop(seq);
    let written = log_entries(&dir).len();

    // Another ML-DSA-65 key id, or none, for the key the log records.
    let other = Operator { pq_key_id: Some(B256::repeat_byte(0x99)), ..operator };
    for config in [other, Operator { pq_key_id: None, ..operator }] {
        let err = recover_as(&dir, config).err().expect("another ML-DSA-65 key, or none");
        assert!(format!("{err:#}").contains("the log records operator"), "{err:#}");
    }
    // The successor's address with no ML-DSA-65 key, which the log's version needs to sign anything.
    let err = recover_as(&dir, Operator { address: next, pq_key_id: None, ..operator }).err().expect("no key");
    assert!(format!("{err:#}").contains("names no operator.pq_public_key"), "{err:#}");
    assert_eq!(log_entries(&dir).len(), written);
}

// ── Helpers ──

/// A sequencer recovered from the log in `dir` with signed requests, under `operator`, with trusted time admitting
/// stamps on the system clock.
/// Error cases:
/// - recovery fails (see `Sequencer::recover`)
fn recover_as(dir: &Path, operator: Operator) -> anyhow::Result<Sequencer> {
    let (stream, _) = broadcast::channel(16);
    let (manifest, _) = watch::channel(Manifest::default());
    let cfg = SequencerConfig { client_auth: signed(31_337), operator, ..sequencer_config(dir, manifest) };
    let mut seq = Sequencer::recover(cfg, Arc::new(EnclaveKey::test_key()), stream, mpsc::unbounded_channel().0)?;
    seq.trust(trusted_now())?;
    Ok(seq)
}
