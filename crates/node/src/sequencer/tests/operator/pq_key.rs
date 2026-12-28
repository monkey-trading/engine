//! The operator's ML-DSA-65 key at a node: a config naming it activates `V108`, recording its id beside the config's
//! own address once no rotation is pending, in the activation's batch, later for a successor, ahead of a benchmark
//! hold, and where votes govern only right before the vote's activation, never at a stamp a handover comes due at;
//! a config naming none stops at `V107`. A start refuses another id for the address the log records, other than a
//! pending rotation's, a log past `V107` under a config naming none, and, under one naming the key, a log that runs
//! daily turns and records no id, writing nothing.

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

    // The next start, naming the key, records its id and activates `V108` at the next seqs, after a `Tick` at the same
    // stamp applies whatever handover is due by then.
    recover_as(&dir, operator).unwrap().activate_protocol().unwrap();
    let entries = log_entries(&dir);
    let cmds = commands(&entries);
    assert_eq!(
        cmds[written..],
        [
            Command::Tick,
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

// Where votes govern the activation and no daily turn can hand the key over, a node naming the key records nothing in
// its own activation: it records the id right before the passed vote's `V108` applies, in the same step. Votes govern
// while a set with members is in effect and a drawn turn names the operator, here one its mirror refused, so they
// govern on once rotation's switch is off, with no turn assigned.
#[test]
fn where_votes_govern_the_id_is_recorded_right_before_the_votes_activation() {
    let (dir, clock) = governed_without_turns("pq-key-voted", |_| Vec::new());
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

// A log at `V107` runs daily turns from sets naming admin addresses alone, which a log recording the id would refuse, and a
// turn coming due at the record's own stamp would move the key first: a start under a config naming the key refuses a
// log that runs them and records no id, naming the runbook's section, and writes nothing; the config naming none starts.
#[test]
fn a_start_naming_the_key_refuses_a_log_that_runs_daily_turns_and_records_no_id() {
    let (dir, clock, _, _) = turn_log("pq-key-daily-turns");
    let written = log_entries(&dir).len();
    let operator = dev_config().operator().unwrap();
    let err = recover_installed(&dir, clock.clone(), operator, None).err().expect("a config naming the key");
    assert!(format!("{err:#}").contains("operator-pq-key.md#name-the-key-in-a-configuration"), "{err:#}");
    assert_eq!(log_entries(&dir).len(), written);
    drop(recover_installed(&dir, clock, Operator { pq_key_id: None, ..operator }, None).expect("a config naming none"));
}

// A node naming the key starts after a gap past the times of two elections: the first names the key in effect, and
// the second, another address, waits behind it, so no rotation is pending, yet the second hands the key over before
// the next command. The `Tick` ahead of the record applies it, so the id is not recorded, and the log stays at `V107`
// under the address the handover gives the key.
#[test]
fn no_id_is_recorded_at_a_stamp_a_waiting_election_hands_the_key_over_at() {
    let (dir, clock, next) = waiting_elections("pq-key-due-election", 60_000);
    let operator = dev_config().operator().unwrap();
    let mut seq = recover_installed(&dir, clock.clone(), operator, None).unwrap();
    assert_eq!(seq.engine.due_key(clock.now_ms()).map(|due| due.address), Some(next), "the second is due");
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq.activate_protocol().unwrap();
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    let classical = crate::test_support::classical_dev_operator();
    assert_eq!(seq.engine.operator(), Some(&Operator { address: next, ..classical }));
    assert_eq!(seq.engine.protocol_version(), ProtocolVersion::V107);
    assert!(!recorded_pq_key(&dir));
}

// The same start with the second election not yet due: no handover is due at the record's stamp, but seating the first
// leaves the second's pending there, which the id may not be recorded beside. The `Tick` ahead of the record seats it,
// so the id is not recorded, the node goes on, and the log stays at `V107` with the second's rotation pending.
#[test]
fn no_id_is_recorded_at_a_stamp_that_leaves_an_elections_rotation_pending() {
    let (dir, clock, next) = waiting_elections("pq-key-pending-election", 86_400_000);
    let operator = dev_config().operator().unwrap();
    let mut seq = recover_installed(&dir, clock.clone(), operator, None).unwrap();
    assert_eq!(seq.engine.due_key(clock.now_ms()), None, "the second is not due");
    assert_eq!(seq.engine.operator_bounds().rotation, None, "no rotation is pending");
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq.activate_protocol().unwrap();
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    assert_eq!(seq.engine.operator_bounds().rotation.map(|rotation| rotation.address), Some(next));
    assert_eq!(seq.engine.protocol_version(), ProtocolVersion::V107);
    assert!(!recorded_pq_key(&dir));
}

// ── Helpers ──

/// A log under the dev config's ECDSA key alone where votes govern with no daily turn running: votes activate `V107`, a
/// set with members is adopted, a turn its mirror refused is drawn, and rotation's switch is turned off. Before the set,
/// with rotation on, the commands `before_set` makes of the time then are mirrored, as elections are only then.
fn governed_without_turns(name: &str, before_set: impl FnOnce(Millis) -> Vec<Command>) -> (PathBuf, Arc<TestClock>) {
    let dir = scratch_dir(name);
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
    let switch = Command::SwitchRotation {
        enabled: true,
        election_cancelled: false,
        block: 11,
        chain_ref: "0x01:0".into(),
        input: None,
    };
    seq.sequence(switch).unwrap().expect("admitted");
    seq.sequence(Command::Admin(AdminCommand::SetGovernance(super::sub_accounts::governance()))).unwrap();
    // Under a version before `V65`, rotation's switch alone lets votes govern, so only a vote activates `V107`; a
    // rotation set in effect lets them govern after it.
    seq.flush().unwrap();
    seq.activate_protocol().unwrap();
    super::sub_accounts::pass_activation(&dir, &clock, &mut seq, 3, ProtocolVersion::V107);
    let now = seq.engine.now();
    for cmd in before_set(now) {
        let events = seq.sequence(cmd).unwrap().expect("admitted");
        assert!(!events.iter().any(|event| matches!(event, Event::ElectionRejected { .. })), "{events:?}");
    }
    super::governance::adopt_set(&mut seq, now);
    let ended = (0..).take_while(|turn| boundary(turn + 1).unwrap() <= now).last().expect("a turn has ended");
    let (candidate, admin_key) = (AccountId([0xc1; 20]), AccountId([0xa1; 20]));
    let (reason, block, chain_ref) = (TurnReason::Draw, 20, "0x14:0".to_owned());
    let late = RegistryTurn {
        turn: ended,
        set: 1,
        position: 0,
        reason,
        candidate,
        admin_key,
        block,
        chain_ref,
        release: None,
        generation: None,
        input: None,
    };
    let events = seq.sequence(Command::AssignTurn(late)).unwrap().expect("admitted");
    assert!(matches!(events.last(), Some(Event::TurnRefused { .. })), "{events:?}");
    let off = Command::SwitchRotation {
        enabled: false,
        election_cancelled: false,
        block: 21,
        chain_ref: "0x15:0".into(),
        input: None,
    };
    seq.sequence(off).unwrap().expect("admitted");
    assert!(!crate::sequencer::turns::runs_daily_turns(&seq.engine));
    seq.flush().unwrap();
    (dir, clock)
}

/// A staked log under the dev config's ECDSA key alone, with rotation on and two elections mirrored, the first naming
/// the key in effect and the second, another address, `second_after` after it and waiting behind it; the staking
/// mirror's frontier past the first's time and the clock two minutes past it: the log's directory, the clock and the
/// second's address.
fn waiting_elections(name: &str, second_after: Millis) -> (PathBuf, Arc<TestClock>, AccountId) {
    let classical = crate::test_support::classical_dev_operator();
    let next = address(INSTALLED_SEED);
    let (dir, clock) = waiting_elections_of(name, classical, [(classical.address, 0), (next, second_after)]);
    (dir, clock, next)
}

/// A staked log recording `recorded`, with rotation on and two elections mirrored, of the `(key, after)` pairs: each
/// naming its key `after` the first's time, the second waiting behind the first; the staking mirror's frontier a minute
/// past the first's time and the clock two minutes past it.
fn waiting_elections_of(
    name: &str,
    recorded: Operator,
    elections: [(AccountId, Millis); 2],
) -> (PathBuf, Arc<TestClock>) {
    let (dir, clock) = staked_log_recording(name, (Some(FRONTIER), None), recorded, |_| {});
    let mut seq = recover_installed(&dir, clock.clone(), recorded, None).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    // Two hours off a staking epoch's end, which the frontier would pass with the elections' times.
    let first_at = clock.now_ms() + NOTICE_MS + 3 * 3_600_000;
    let [(first, _), (second, second_after)] = elections;
    let switch = Command::SwitchRotation {
        enabled: true,
        election_cancelled: false,
        block: 11,
        chain_ref: "0x0a:0".into(),
        input: None,
    };
    for cmd in [switch, elected(1, first, first_at), elected(2, second, first_at + second_after)] {
        let events = seq.sequence(cmd).unwrap().expect("admitted");
        assert!(!events.iter().any(|event| matches!(event, Event::ElectionRejected { .. })), "{events:?}");
    }
    let pending = seq.engine.operator_bounds().rotation.map(|rotation| rotation.address);
    assert_eq!(pending, (first != recorded.address).then_some(first), "the first election's handover is pending");
    clock.advance(Duration::from_millis((first_at + 120_000 - clock.now_ms()) as u64));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    // The frontier passes the staking epochs ended before the first election's time, whose closes a `Tick` takes, and
    // only then the elections' times, so nothing else falls due with them.
    let progress = |block: u64, time| {
        let block_hash = B256::repeat_byte(block as u8);
        Command::StakingProgress { block, block_hash, block_time: Some(time), named_turn: None }
    };
    for cmd in [progress(14, first_at - 1), Command::Tick, progress(15, first_at + 60_000)] {
        seq.sequence(cmd).unwrap().expect("admitted");
    }
    seq.flush().unwrap();
    (dir, clock)
}

/// The registry's election at `epoch` of `admin_key`, taking effect at `effective_at` on chain, as mirrored.
fn elected(epoch: u64, admin_key: AccountId, effective_at: Millis) -> Command {
    let (candidate, chain_ref) = (AccountId([0xc0 + epoch as u8; 20]), format!("0x0e:{epoch}"));
    let block = 11 + epoch;
    Command::ElectOperator(RegistryElection {
        epoch,
        candidate,
        admin_key,
        admin_pq_key_id: None,
        effective_at,
        block,
        chain_ref,
        release: None,
        input: None,
    })
}

/// Whether the log in `dir` records the operator's ML-DSA-65 key id.
fn recorded_pq_key(dir: &Path) -> bool {
    commands(&log_entries(dir)).iter().any(|cmd| matches!(cmd, Command::Admin(AdminCommand::SetOperatorPqKey { .. })))
}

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

mod installed;
mod replies;
mod votes;
