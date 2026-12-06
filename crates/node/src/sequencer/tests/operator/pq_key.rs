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
    let written = log_entries(&dir).len();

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
    recover_as(&dir, operator).unwrap().activate_protocol().unwrap();
    let written = log_entries(&dir).len();
    let other = Operator { pq_key_id: Some(B256::repeat_byte(0x99)), ..operator };
    let err = recover_as(&dir, other).err().expect("another ML-DSA-65 key");
    assert!(format!("{err:#}").contains("the log records operator"), "{err:#}");
    let err = recover_as(&dir, Operator { pq_key_id: None, ..operator }).err().expect("no ML-DSA-65 key");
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
