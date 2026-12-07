//! The operator's ML-DSA-65 key at a node: a config naming it activates `V108`, recording its id beside the config's
//! own address once no rotation is pending, in the activation's batch, later for a successor, ahead of a benchmark
//! hold, and where votes govern only right before the vote's activation; a config naming none stops at `V107`. A start
//! refuses another id for the address the log records, other than a pending rotation's, and a log past `V107` under
//! a config naming none, writing nothing.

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
            Command::Admin(AdminCommand::SetOperatorPqKey { address: operator.address, pq_key_id }),
            Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST }),
        ]
    );
    let engine = replay(&entries).unwrap().engine;
    assert_eq!(engine.protocol_version(), ProtocolVersion::LATEST);
    assert_eq!(engine.operator().copied(), Some(operator));
}

#[test]
fn a_start_refuses_another_ml_dsa_key_or_none_for_the_address_the_log_records() {
    let dir = scratch_dir("pq-key-mismatch");
    let operator = dev_config().operator().unwrap();
    recover_as(&dir, operator).unwrap().activate_protocol().unwrap();
    let written = log_entries(&dir).len();
    // Another ML-DSA-65 key id, or none, for the key the log records.
    let other = Operator { pq_key_id: Some(B256::repeat_byte(0x99)), ..operator };
    for config in [other, Operator { pq_key_id: None, ..operator }] {
        let err = recover_as(&dir, config).err().expect("another ML-DSA-65 key, or none");
        assert!(format!("{err:#}").contains("the log records operator"), "{err:#}");
    }
    assert_eq!(log_entries(&dir).len(), written);
}

#[test]
fn after_a_rotation_a_start_takes_no_other_ml_dsa_key_for_the_recorded_address_but_a_pending_rotations() {
    let dir = scratch_dir("pq-key-rotated");
    let clock = Arc::new(TestClock::at(START));
    let operator = dev_config().operator().unwrap();
    let mut seq = recover_on(&dir, operator, &clock).unwrap();
    seq.activate_protocol().unwrap();
    // The operator rotates to the next key's pair, which applies once its notice has run.
    let next_key = SigningKey::from_slice(&[INSTALLED_SEED; 32]).unwrap();
    let next = Operator { address: address(INSTALLED_SEED), pq_key_id: Some(twin_id(&next_key)), ..operator };
    let rotation = AdminCommand::RotateOperator { address: next.address, pq_key_id: next.pq_key_id };
    assert_eq!(outcome(&mut seq, &clock, RECORDED_SEED, rotation), Event::AdminApplied);
    clock.advance(Duration::from_millis(NOTICE_MS as u64 + 1_000));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    let reduce_only = AdminCommand::SetReduceOnly { market: None, reduce_only: true };
    assert_eq!(outcome(&mut seq, &clock, INSTALLED_SEED, reduce_only), Event::AdminApplied);
    assert_eq!(seq.engine.operator(), Some(&next));
    seq.flush().unwrap();
    drop(seq);

    // A rotated log takes a config naming a key it rotated away from, but not another ML-DSA-65 key for the
    // address it records.
    drop(recover_on(&dir, operator, &clock).expect("the key the log rotated away from"));
    // That key with no ML-DSA-65 key is refused all the same: the log's version signs with one.
    let err = recover_on(&dir, Operator { pq_key_id: None, ..operator }, &clock).err().expect("no ML-DSA-65 key");
    assert!(format!("{err:#}").contains("names no operator.pq_public_key"), "{err:#}");
    let other = Operator { pq_key_id: Some(B256::repeat_byte(0x99)), ..next };
    let err = recover_on(&dir, other, &clock).err().expect("another ML-DSA-65 key for the recorded address");
    assert!(format!("{err:#}").contains("the log records operator"), "{err:#}");
    // A rotation of the ML-DSA-65 key alone names the config's pair the successor, and no other.
    let mut seq = recover_on(&dir, next, &clock).unwrap();
    let successor = Operator { pq_key_id: Some(twin_id(&SigningKey::from_slice(&[0x66; 32]).unwrap())), ..next };
    let rotation = AdminCommand::RotateOperator { address: next.address, pq_key_id: successor.pq_key_id };
    assert_eq!(outcome(&mut seq, &clock, INSTALLED_SEED, rotation), Event::AdminApplied);
    seq.flush().unwrap();
    drop(seq);
    drop(recover_on(&dir, successor, &clock).expect("the pending rotation's pair"));
    let err = recover_on(&dir, other, &clock).err().expect("a pair no rotation names");
    assert!(format!("{err:#}").contains("the log records operator"), "{err:#}");

    // So does a rotation to another address, after the earlier one: its successor's config names its key.
    let mut seq = recover_on(&dir, next, &clock).unwrap();
    let third_key = SigningKey::from_slice(&[0x77; 32]).unwrap();
    let third = Operator { address: address(0x77), pq_key_id: Some(twin_id(&third_key)), ..next };
    let rotation = AdminCommand::RotateOperator { address: third.address, pq_key_id: third.pq_key_id };
    assert_eq!(outcome(&mut seq, &clock, INSTALLED_SEED, rotation), Event::AdminApplied);
    seq.flush().unwrap();
    drop(seq);
    drop(recover_on(&dir, third, &clock).expect("the pending rotation's successor"));
    let err = recover_on(&dir, Operator { pq_key_id: Some(B256::repeat_byte(0x99)), ..third }, &clock).err();
    assert!(format!("{:#}", err.expect("another key for the successor")).contains("the log records operator"));
}

// A successor whose config names its pair starts while an address-only rotation to it is pending: no id is recorded
// beside the key in effect, and the log stays at `V107` until the rotation gives the successor's address the key,
// when the node records its id and activates `V108`.
#[test]
fn a_successor_records_its_ml_dsa_key_only_once_a_rotation_gives_it_the_key() {
    let dir = scratch_dir("pq-key-successor");
    let clock = Arc::new(TestClock::at(START));
    let classical = Operator { pq_key_id: None, ..dev_config().operator().unwrap() };
    let mut seq = recover_on(&dir, classical, &clock).unwrap();
    seq.activate_protocol().unwrap();
    let next_key = SigningKey::from_slice(&[INSTALLED_SEED; 32]).unwrap();
    let rotation = AdminCommand::RotateOperator { address: address(INSTALLED_SEED), pq_key_id: None };
    assert_eq!(outcome(&mut seq, &clock, RECORDED_SEED, rotation), Event::AdminApplied);
    seq.flush().unwrap();
    drop(seq);

    let successor = Operator { address: address(INSTALLED_SEED), pq_key_id: Some(twin_id(&next_key)), ..classical };
    let mut seq = recover_on(&dir, successor, &clock).unwrap();
    seq.activate_protocol().unwrap();
    assert_eq!(seq.engine.protocol_version(), ProtocolVersion::V107);
    assert_eq!(seq.engine.operator(), Some(&classical));
    clock.advance(Duration::from_millis(NOTICE_MS as u64 + 1_000));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    for _ in 0..2 {
        seq.sequence(Command::Tick).unwrap().expect("admitted");
    }
    assert_eq!(seq.engine.protocol_version(), ProtocolVersion::LATEST);
    assert_eq!(seq.engine.operator(), Some(&successor));
}

// Where votes govern the activation, a node naming the key records nothing in its own activation: it records the
// id right before the passed vote's `V108` applies, in the same step.
#[test]
fn where_votes_govern_the_id_is_recorded_right_before_the_votes_activation() {
    let dir = scratch_dir("pq-key-voted");
    let clock = Arc::new(TestClock::at(START));
    let classical = Operator { pq_key_id: None, ..dev_config().operator().unwrap() };
    let mut seq = recover_voting(&dir, &clock, classical);
    seq.activate_protocol_at(ProtocolVersion::V63).unwrap();
    let mut genesis = dev_config().genesis;
    genesis.benchmarks.clear();
    let start_ms = START;
    genesis.staking =
        Some(StakingConfig { liquidity_floor: Fixed::from_int(1), epoch_ms: 86_400_000, start_ms, cooldown_ms: 1 });
    seq.genesis(&genesis).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    let block_hash = B256::repeat_byte(1);
    let progress = Command::StakingProgress { block: 10, block_hash, block_time: Some(FRONTIER), named_turn: None };
    seq.sequence(progress).unwrap().expect("admitted");
    let switch =
        Command::SwitchRotation { enabled: true, election_cancelled: false, block: 11, chain_ref: "0x01:0".into() };
    seq.sequence(switch).unwrap().expect("admitted");
    seq.sequence(Command::Admin(AdminCommand::SetGovernance(super::sub_accounts::governance()))).unwrap();
    // Under a version before `V65`, rotation's switch alone lets votes govern, so only a vote activates `V107`; a
    // rotation set in effect lets them govern after it.
    seq.flush().unwrap();
    seq.activate_protocol().unwrap();
    super::sub_accounts::pass_activation(&dir, &clock, &mut seq, 3, ProtocolVersion::V107);
    let now = seq.engine.now();
    super::governance::adopt_set(&mut seq, now);
    seq.flush().unwrap();
    drop(seq);

    let operator = dev_config().operator().unwrap();
    let mut seq = recover_voting(&dir, &clock, operator);
    seq.trust(sample_around(clock.as_ref())).unwrap();
    let before = commands(&log_entries(&dir)).len();
    seq.activate_protocol().unwrap();
    seq.flush().unwrap();
    assert_eq!(commands(&log_entries(&dir)).len(), before, "the start records nothing while votes govern");
    super::sub_accounts::pass_activation(&dir, &clock, &mut seq, 4, ProtocolVersion::V108);
    let written = commands(&log_entries(&dir));
    let applied = written.iter().position(|cmd| matches!(cmd, Command::ApplyProposal(voted) if voted.proposal == 4));
    let pq_key_id = operator.pq_key_id.expect("the dev config names the key");
    let record = Command::Admin(AdminCommand::SetOperatorPqKey { address: operator.address, pq_key_id });
    assert_eq!(written[applied.expect("the vote's activation") - 1], record);
    assert_eq!(seq.engine.operator(), Some(&operator));
}

// A node upgraded to a config naming the key, starting over an unpaid rollover, holds the id and the activation
// behind the benchmark hold with every other command: the id applies with a catch-up that would pay the rollover
// before the snapshot. The snapshot, signed with the ECDSA key alone as the log records no id yet, pays it and ends
// the hold, and the id and the activation follow, in order.
#[test]
fn an_upgrade_over_an_unpaid_rollover_records_the_hybrid_key_only_after_its_benchmark_hold() {
    let (dir, clock) = staked_log("pq-key-over-rollover", Some(FRONTIER));
    let operator = dev_config().operator().unwrap();
    let mut seq = recover_installed(&dir, clock.clone(), operator, None).unwrap();
    let next = seq.engine.next_rollover().expect("a rollover is scheduled");
    clock.advance(Duration::from_millis(u64::try_from(next - clock.now_ms()).unwrap_or(0)));
    seq.wait_for_benchmarks().unwrap();
    seq.activate_protocol().unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq.sequence(Command::Tick).unwrap();
    assert!(seq.benchmark_sync, "the rollover waits for a snapshot");
    assert_eq!(seq.engine.protocol_version(), ProtocolVersion::V107, "the id and the activation wait behind the hold");
    assert_eq!(seq.engine.next_rollover(), Some(next), "no rollover is paid before the snapshot");

    let classical = Operator { pq_key_id: None, ..operator };
    let state = seq.engine.benchmark_state();
    let as_of = seq.engine.benchmark_date(clock.now_ms());
    let batch = AdminCommand::SetBenchmarkRates(BenchmarkBatch { as_of, checked: state.required, rates: Vec::new() });
    let key = SigningKey::from_slice(&[RECORDED_SEED; 32]).unwrap();
    let nonce = seq.engine.next_request_nonce(operator.address);
    let snapshot = sign(&key, &classical, batch, nonce, clock.now_ms() + 60_000);
    let events = seq.sequence(Command::SignedAdmin(Box::new(snapshot))).unwrap().expect("admitted");
    assert!(events.contains(&Event::AdminApplied), "{events:?}");
    assert!(!seq.benchmark_sync);
    assert_eq!(seq.engine.protocol_version(), ProtocolVersion::LATEST);
    assert_eq!(seq.engine.operator(), Some(&operator));
    seq.flush().unwrap();
    let written = commands(&log_entries(&dir));
    let at = written.iter().position(|cmd| matches!(cmd, Command::Admin(AdminCommand::SetOperatorPqKey { .. })));
    let at = at.expect("the id is recorded");
    assert!(matches!(written[at + 1], Command::Admin(AdminCommand::ActivateProtocol { .. })), "{:?}", &written[at..]);
}

// ── Helpers ──

/// A sequencer recovered from the log in `dir` with signed requests, under `operator`, stamping on `clock`, with
/// trusted time.
/// Error cases:
/// - recovery fails (see `Sequencer::recover`)
fn recover_on(dir: &Path, operator: Operator, clock: &Arc<TestClock>) -> anyhow::Result<Sequencer> {
    let (stream, _) = broadcast::channel(16);
    let (manifest, _) = watch::channel(Manifest::default());
    let base = sequencer_config(dir, manifest);
    let cfg = SequencerConfig { client_auth: signed(31_337), operator, clock: clock.clone(), ..base };
    let mut seq = Sequencer::recover(cfg, Arc::new(EnclaveKey::test_key()), stream, mpsc::unbounded_channel().0)?;
    seq.trust(sample_around(clock.as_ref()))?;
    Ok(seq)
}

/// A sequencer recovered from the log in `dir` under `operator` and the vote contract, stamping on `clock`.
fn recover_voting(dir: &Path, clock: &Arc<TestClock>, operator: Operator) -> Sequencer {
    let (manifest, _) = watch::channel(Manifest::default());
    let genesis = finished_genesis(&log_entries(dir));
    let governance = Some(super::sub_accounts::governance());
    let cfg =
        SequencerConfig { clock: clock.clone(), genesis, operator, governance, ..sequencer_config(dir, manifest) };
    Sequencer::recover(cfg, Arc::new(EnclaveKey::test_key()), broadcast::channel(16).0, mpsc::unbounded_channel().0)
        .unwrap()
}

/// The outcome of `command` as `seed`'s key signs it, with its twin ML-DSA-65 key under the log's operator.
fn outcome(seq: &mut Sequencer, clock: &TestClock, seed: u8, command: AdminCommand) -> Event {
    let events = seq.sequence(signed_by(seq, clock, seed, command)).unwrap().expect("admitted");
    events.last().cloned().expect("an outcome")
}

/// The id of the ML-DSA-65 key whose seed is `key`'s scalar, as the tests' operators hold it.
fn twin_id(key: &SigningKey) -> B256 {
    crate::admin::PqKey::twin(key).public_key().key_id()
}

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
