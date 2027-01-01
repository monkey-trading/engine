//! These tests cover the node's record that a log accepts deposits only as custody receipts. Under vault custody the
//! node records `RequireDepositReceipts` right before the activation that reads it, once, whether the activation is the
//! node's own or a passed vote's. A node whose operator specifies no ML-DSA-65 key activates no such version and
//! records nothing. Under mock custody the node records nothing. Over an unpaid rollover, the record and its activation
//! wait behind the benchmark hold. A start rejects, writing nothing, a log whose record does not match the config's
//! custody.

use super::sub_accounts::{governance, pass_activation};
use super::*;

/// The record the node sends under vault custody.
fn record() -> Command {
    Command::Admin(AdminCommand::RequireDepositReceipts)
}

/// Recovers the log in `dir` under `operator`, with the vault's custody when `vault` is true and the mock's otherwise,
/// trusting the time now.
/// Error cases:
/// - recovery fails (see `Sequencer::recover`)
fn recover_under(dir: &Path, operator: Operator, vault: bool) -> anyhow::Result<Sequencer> {
    let (stream, _) = broadcast::channel(16);
    let (manifest, _) = watch::channel(Manifest::default());
    let cfg = SequencerConfig {
        client_auth: signed(31_337),
        operator,
        vault_custody: vault,
        ..sequencer_config(dir, manifest)
    };
    let mut seq = Sequencer::recover(cfg, Arc::new(EnclaveKey::test_key()), stream, mpsc::unbounded_channel().0)?;
    seq.trust(trusted_now())?;
    Ok(seq)
}

/// The dev config's operator, which specifies its ML-DSA-65 key.
fn operator() -> Operator {
    dev_config().operator().expect("the dev operator parses")
}

#[test]
fn under_vault_custody_a_start_records_the_rule_right_before_the_activation_once() {
    let dir = scratch_dir("deposit-receipts-vault");
    recover_under(&dir, operator(), true).unwrap().activate_protocol().unwrap();
    let cmds = commands(&log_entries(&dir));
    let at = cmds.iter().position(|cmd| *cmd == record()).expect("the record is written");
    let latest = |cmd: &Command| {
        matches!(
            cmd,
            Command::Admin(
                AdminCommand::ActivateProtocol { version } | AdminCommand::ActivateCustodyFinality { version, .. }
            ) if *version == ProtocolVersion::LATEST
        )
    };
    assert!(cmds.get(at + 1).is_some_and(latest), "{cmds:?}");
    let engine = replay(&log_entries(&dir)).unwrap().engine;
    assert!(engine.records_deposit_receipts_required());
    assert_eq!(engine.protocol_version(), ProtocolVersion::LATEST);
    recover_under(&dir, operator(), true).unwrap().activate_protocol().unwrap();
    assert_eq!(commands(&log_entries(&dir)), cmds, "recorded once");
}

#[test]
fn under_mock_custody_or_without_the_operators_ml_dsa_key_a_start_records_nothing() {
    let classical = Operator { pq_key_id: None, ..operator() };
    for (name, operator, vault, version) in [
        ("deposit-receipts-mock", operator(), false, ProtocolVersion::LATEST),
        ("deposit-receipts-classical", classical, true, ProtocolVersion::V107),
    ] {
        let dir = scratch_dir(name);
        recover_under(&dir, operator, vault).unwrap().activate_protocol().unwrap();
        assert!(!commands(&log_entries(&dir)).contains(&record()), "{name}");
        let engine = replay(&log_entries(&dir)).unwrap().engine;
        assert!(!engine.records_deposit_receipts_required(), "{name}");
        assert_eq!(engine.protocol_version(), version, "{name}");
    }
}

#[test]
fn where_votes_govern_the_record_goes_right_before_the_votes_activation() {
    let (dir, clock, mut seq) = voted("deposit-receipts-voted");
    let before = commands(&log_entries(&dir)).len();
    seq.activate_protocol().unwrap();
    seq.flush().unwrap();
    assert_eq!(commands(&log_entries(&dir)).len(), before, "the start sequences neither the record nor the activation");
    assert!(!seq.engine.records_deposit_receipts_required());
    pass_activation(&dir, &clock, &mut seq, 3, ProtocolVersion::LATEST);
    let cmds = commands(&log_entries(&dir));
    let applied = cmds.iter().position(|cmd| matches!(cmd, Command::ApplyProposal(voted) if voted.proposal == 3));
    let applied = applied.expect("the vote's activation is sequenced");
    assert_eq!(cmds[applied - 1], record(), "the record goes right before the vote's activation");
    assert_eq!(cmds.iter().filter(|cmd| **cmd == record()).count(), 1);
    assert!(seq.engine.records_deposit_receipts_required());
}

#[test]
fn a_start_refuses_a_log_whose_record_does_not_match_the_configs_custody() {
    for (vault, refusal) in [
        (true, "the log requires custody receipts for deposits, but the config's custody is the mock"),
        (false, "without requiring custody receipts for deposits, but the config's custody is the vault's"),
    ] {
        let dir = scratch_dir(&format!("deposit-receipts-mismatch-{vault}"));
        recover_under(&dir, operator(), vault).unwrap().activate_protocol().unwrap();
        let written = log_entries(&dir).len();
        let error = recover_under(&dir, operator(), !vault).err().expect("the other custody is refused");
        assert!(format!("{error:#}").contains(refusal), "{error:#}");
        assert_eq!(log_entries(&dir).len(), written, "nothing written");
    }
}

// A node under vault custody starts over an unpaid rollover on a log below `ProtocolVersion::DEPOSIT_RECEIPTS_FROM`.
// The record runs a catch-up that would pay the rollover before the snapshot, so the record and its activation wait
// behind the benchmark hold with every other command.
#[test]
fn over_an_unpaid_rollover_the_record_and_its_activation_wait_for_the_benchmark_hold() {
    let (dir, clock) = log_at("deposit-receipts-over-rollover", ProtocolVersion::BEFORE_DEPOSIT_RECEIPTS);
    let mut seq = recover_at(&dir, clock.clone()).unwrap();
    let next = seq.engine.next_rollover().expect("a rollover is scheduled");
    clock.advance(Duration::from_millis(u64::try_from(next - clock.now_ms()).unwrap_or(0)));
    seq.wait_for_benchmarks().unwrap();
    seq.activate_protocol().unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq.sequence(Command::Tick).unwrap();
    assert!(seq.benchmark_sync, "the rollover waits for a snapshot");
    assert_eq!(
        seq.engine.protocol_version(),
        ProtocolVersion::BEFORE_DEPOSIT_RECEIPTS,
        "the activation waits behind the hold"
    );
    assert!(!seq.engine.records_deposit_receipts_required(), "and so does the record");
    assert_eq!(seq.engine.next_rollover(), Some(next), "no rollover is paid before the snapshot");
}

/// Writes a fresh log under the dev config and its operator's ML-DSA-65 key. The log is activated to `version` and
/// runs through genesis. Returns its directory and the clock its timestamps run on.
fn log_at(name: &str, version: ProtocolVersion) -> (PathBuf, Arc<TestClock>) {
    let dir = scratch_dir(name);
    let clock = Arc::new(TestClock::at(START));
    let mut seq = recover_at(&dir, clock.clone()).unwrap();
    seq.activates_up_to = Some(version);
    seq.activate_protocol().unwrap();
    let mut genesis = dev_config().genesis;
    genesis.benchmarks.clear();
    seq.genesis(&genesis).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq.flush().unwrap();
    (dir, clock)
}

/// Recovers the log in `dir` under the dev config's operator and the vault's custody, on `clock`.
/// Error cases:
/// - recovery fails (see `Sequencer::recover`)
fn recover_at(dir: &Path, clock: Arc<TestClock>) -> anyhow::Result<Sequencer> {
    let genesis = finished_genesis(&log_entries(dir));
    let (manifest, _) = watch::channel(Manifest::default());
    let cfg = SequencerConfig {
        clock,
        genesis,
        operator: operator(),
        vault_custody: true,
        ..sequencer_config(dir, manifest)
    };
    Sequencer::recover(cfg, Arc::new(EnclaveKey::test_key()), broadcast::channel(16).0, mpsc::unbounded_channel().0)
}

/// Writes a fresh log under the dev config, its operator's ML-DSA-65 key and the vault's custody. The log runs `V63`
/// with rotation's switch on and the vote contract recorded, so only a passed vote activates a later version. Returns
/// its directory, its clock and the sequencer over it.
fn voted(name: &str) -> (PathBuf, Arc<TestClock>, Sequencer) {
    let dir = scratch_dir(name);
    let clock = Arc::new(TestClock::at(START));
    let mut seq = recover_voted(&dir, clock.clone()).unwrap();
    seq.activate_protocol_at(ProtocolVersion::V63).unwrap();
    let mut genesis = dev_config().genesis;
    genesis.benchmarks.clear();
    genesis.staking = Some(StakingConfig {
        liquidity_floor: Fixed::from_int(1),
        epoch_ms: 86_400_000,
        start_ms: START,
        cooldown_ms: 1,
    });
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
    let recorded = seq.sequence(Command::Admin(AdminCommand::SetGovernance(governance()))).unwrap();
    assert_eq!(recorded.expect("admitted").last(), Some(&Event::AdminApplied));
    seq.flush().unwrap();
    (dir, clock, seq)
}

/// Recovers the log in `dir` under the dev config's operator, the vote contract and the vault's custody.
/// Error cases:
/// - recovery fails (see `Sequencer::recover`)
fn recover_voted(dir: &Path, clock: Arc<TestClock>) -> anyhow::Result<Sequencer> {
    let genesis = finished_genesis(&log_entries(dir));
    let (manifest, _) = watch::channel(Manifest::default());
    let cfg = SequencerConfig {
        clock,
        genesis,
        operator: operator(),
        governance: Some(governance()),
        vault_custody: true,
        ..sequencer_config(dir, manifest)
    };
    Sequencer::recover(cfg, Arc::new(EnclaveKey::test_key()), broadcast::channel(16).0, mpsc::unbounded_channel().0)
}
