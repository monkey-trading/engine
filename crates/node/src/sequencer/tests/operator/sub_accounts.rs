//! Sub-accounts from `V94`: the config's sub-account factory recorded once, a log recording another or a config
//! naming none refused, and a passed activation of `V94` followed by the record.

use super::*;

use engine_core::governance::{GovernanceConfig, PassedProposal, command_hash};
use engine_core::sub_accounts::SubAccountFactory;

fn factory(byte: u8) -> SubAccountFactory {
    SubAccountFactory { factory: AccountId([byte; 20]), init_code_hash: B256::repeat_byte(byte) }
}

fn governance() -> GovernanceConfig {
    GovernanceConfig { vote: AccountId([0x5f; 20]), restriction_ttl_ms: 3_600_000 }
}

#[test]
fn the_config_factory_is_recorded_once_and_another_or_none_is_refused() {
    let (dir, clock) = staked_log("sub-accounts-recorded", Some(FRONTIER));
    let activate = |factory| {
        let mut seq = recover_with(&dir, clock.clone(), factory)?;
        seq.activate_protocol()?;
        seq.trust(sample_around(clock.as_ref()))
    };
    activate(Some(factory(0x41))).unwrap();
    let recorded = commands(&log_entries(&dir));
    assert_eq!(recorded.last(), Some(&Command::Admin(AdminCommand::SetSubAccountFactory(factory(0x41)))));
    activate(Some(factory(0x41))).unwrap();
    assert_eq!(commands(&log_entries(&dir)).len(), recorded.len(), "recorded once");
    for other in [Some(factory(0x42)), None] {
        let error = activate(other).unwrap_err();
        assert!(format!("{error:#}").contains("the log records sub-account factory"), "{error:#}");
    }
    assert_eq!(commands(&log_entries(&dir)).len(), recorded.len(), "nothing written");
}

#[test]
fn a_passed_activation_of_v94_is_followed_by_the_factory() {
    let dir = scratch_dir("sub-accounts-voted");
    let clock = Arc::new(TestClock::at(START));
    let mut seq = recover_with(&dir, clock.clone(), Some(factory(0x41))).unwrap();
    // Under a version before `V65`, rotation's switch alone lets votes govern, so only a vote activates `V94`.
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
    let switch =
        Command::SwitchRotation { enabled: true, election_cancelled: false, block: 11, chain_ref: "0x01:0".into() };
    seq.sequence(switch).unwrap().expect("admitted");
    let recorded = seq.sequence(Command::Admin(AdminCommand::SetGovernance(governance()))).unwrap();
    assert_eq!(recorded.expect("admitted").last(), Some(&Event::AdminApplied));
    // The start's own activation queues `V94`, which waits for a vote, and the factory, which waits for `V94`.
    seq.flush().unwrap();
    let before = commands(&log_entries(&dir)).len();
    seq.activate_protocol().unwrap();
    seq.flush().unwrap();
    assert_eq!(commands(&log_entries(&dir)).len(), before, "the start sequences neither");
    assert_eq!(seq.engine.sub_account_factory(), None, "nothing recorded before V94");
    let passed = |proposal: u64, command: AdminCommand, block: u64| PassedProposal {
        proposal,
        fast: false,
        command_hash: command_hash(&command),
        command: Some(command),
        block,
        chain_ref: format!("0x{proposal:02x}:0"),
    };
    let activate = AdminCommand::ActivateProtocol { version: ProtocolVersion::V94 };
    let events = seq.sequence(Command::PassProposal(Box::new(passed(3, activate, 12)))).unwrap().expect("admitted");
    let Some(Event::ProposalScheduled { applies_at, .. }) = events.last().cloned() else { panic!("{events:?}") };
    clock.advance(Duration::from_millis((applies_at - clock.now_ms()) as u64));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    seq.flush().unwrap();
    let written = commands(&log_entries(&dir));
    let applied = written.iter().position(|cmd| matches!(cmd, Command::ApplyProposal(voted) if voted.proposal == 3));
    let applied = applied.expect("the activation is sequenced");
    let record = Command::Admin(AdminCommand::SetSubAccountFactory(factory(0x41)));
    assert_eq!(written[applied + 1..], [record, Command::Tick], "recorded after it, once");
    assert_eq!(seq.engine.sub_account_factory(), Some(factory(0x41)));
}

/// Recovers the log in `dir` under the dev config's operator, with the vote contract and the sub-account factory
/// `factory`.
/// Error cases:
/// - recovery fails (see `Sequencer::recover`)
fn recover_with(dir: &Path, clock: Arc<TestClock>, factory: Option<SubAccountFactory>) -> anyhow::Result<Sequencer> {
    let genesis = finished_genesis(&log_entries(dir));
    let (manifest, _) = watch::channel(Manifest::default());
    let operator = dev_config().operator().unwrap();
    let base = sequencer_config(dir, manifest);
    let cfg = SequencerConfig {
        clock,
        genesis,
        operator,
        governance: Some(governance()),
        sub_account_factory: factory,
        ..base
    };
    Sequencer::recover(cfg, Arc::new(EnclaveKey::test_key()), broadcast::channel(16).0, mpsc::unbounded_channel().0)
}
