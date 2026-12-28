//! Sub-accounts from `V94`: the config's sub-account factory recorded once, a log recording another or a config
//! naming none refused, and the record waiting through a passed activation of `V94` for `V98`, from which a
//! sub-account's standing is its owner's, whether the node or a passed vote activates it.

use super::*;

use engine_core::governance::{GovernanceConfig, PassedProposal, command_hash};
use engine_core::sub_accounts::SubAccountFactory;

fn factory(byte: u8) -> SubAccountFactory {
    SubAccountFactory { factory: AccountId([byte; 20]), init_code_hash: B256::repeat_byte(byte) }
}

pub(super) fn governance() -> GovernanceConfig {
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
fn the_factory_waits_through_a_passed_activation_of_v94_for_the_nodes_activation_of_the_latest_version() {
    let (dir, _clock, mut seq) = voted_v94("sub-accounts-voted");
    // From `V65` no vote governs without a rotation set, so the node's own activation brings the latest
    // version, and the factory after it.
    seq.activate_protocol().unwrap();
    seq.flush().unwrap();
    let written = commands(&log_entries(&dir));
    let version = crate::sequencer::required::latest_for(seq.operator);
    let activated = Command::Admin(AdminCommand::ActivateProtocol { version });
    let record = Command::Admin(AdminCommand::SetSubAccountFactory(factory(0x41)));
    assert_eq!(written[written.len() - 2..], [activated, record], "recorded after it, once");
    assert_eq!(seq.engine.sub_account_factory(), Some(factory(0x41)));
}

#[test]
fn while_votes_govern_a_passed_activation_of_v98_is_followed_by_the_factory() {
    let (dir, clock, mut seq) = voted_v94("sub-accounts-voted-v98");
    // A rotation set in effect lets votes govern from `V65`: the node's activation waits for a vote.
    let now = seq.engine.now();
    super::governance::adopt_set(&mut seq, now);
    seq.activate_protocol().unwrap();
    seq.flush().unwrap();
    assert_eq!(seq.engine.protocol_version(), ProtocolVersion::V94);
    assert_eq!(seq.engine.sub_account_factory(), None);
    let after = pass_activation(&dir, &clock, &mut seq, 4, ProtocolVersion::V98);
    let record = Command::Admin(AdminCommand::SetSubAccountFactory(factory(0x41)));
    assert_eq!(after, [record, Command::Tick], "recorded after it, once");
    assert_eq!(seq.engine.sub_account_factory(), Some(factory(0x41)));
}

/// A fresh log under the dev config with the factory `factory(0x41)` configured, at `V63` with rotation's switch on,
/// so that votes govern, and a passed vote's `V94` applied, after which nothing is recorded.
fn voted_v94(name: &str) -> (PathBuf, Arc<TestClock>, Sequencer) {
    let dir = scratch_dir(name);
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
    // The start's own activation queues the latest version's, which waits for a vote, and the factory, which waits
    // for its version.
    seq.flush().unwrap();
    let before = commands(&log_entries(&dir)).len();
    seq.activate_protocol().unwrap();
    seq.flush().unwrap();
    assert_eq!(commands(&log_entries(&dir)).len(), before, "the start sequences neither");
    assert_eq!(seq.engine.sub_account_factory(), None, "nothing recorded before V94");
    let after = pass_activation(&dir, &clock, &mut seq, 3, ProtocolVersion::V94);
    assert_eq!(after, [Command::Tick], "nothing recorded under V94");
    assert_eq!(seq.engine.sub_account_factory(), None);
    (dir, clock, seq)
}

/// Passes `proposal`, activating `version`, and applies it at the first command past its notice; the commands the
/// log holds after it.
pub(super) fn pass_activation(
    dir: &Path,
    clock: &Arc<TestClock>,
    seq: &mut Sequencer,
    proposal: u64,
    version: ProtocolVersion,
) -> Vec<Command> {
    let activate = AdminCommand::ActivateProtocol { version };
    let passed = PassedProposal {
        proposal,
        fast: false,
        command_hash: command_hash(&activate),
        command: Some(activate),
        block: 11 + proposal,
        chain_ref: format!("0x{proposal:02x}:0"),
        set: None,
        yes_weight: None,
        total_weight: None,
        command_bytes: None,
        input: None,
    };
    let events = seq.sequence(Command::PassProposal(Box::new(passed))).unwrap().expect("admitted");
    let Some(Event::ProposalScheduled { applies_at, .. }) = events.last().cloned() else { panic!("{events:?}") };
    clock.advance(Duration::from_millis((applies_at - clock.now_ms()) as u64));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    seq.flush().unwrap();
    assert_eq!(seq.engine.protocol_version(), version);
    let written = commands(&log_entries(dir));
    let applied =
        written.iter().position(|cmd| matches!(cmd, Command::ApplyProposal(voted) if voted.proposal == proposal));
    written[applied.expect("the activation is sequenced") + 1..].to_vec()
}

/// Recovers the log in `dir` under the dev config's ECDSA key alone, with the vote contract and the sub-account factory
/// `factory`.
/// Error cases:
/// - recovery fails (see `Sequencer::recover`)
fn recover_with(dir: &Path, clock: Arc<TestClock>, factory: Option<SubAccountFactory>) -> anyhow::Result<Sequencer> {
    let genesis = finished_genesis(&log_entries(dir));
    let (manifest, _) = watch::channel(Manifest::default());
    let operator = crate::test_support::classical_dev_operator();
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
