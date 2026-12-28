//! What the input counter tests share: a log at the latest version with staking, the vote and fault proof contracts
//! recorded and a scan completed through `FRONTIER`, and each source's mirrored commands naming their inputs.

use alloy_primitives::B256;
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::election::{RegistryElection, RegistryInstallation};
use engine_core::emissions::TokenUnits;
use engine_core::event::Event;
use engine_core::governance::{GovernanceConfig, PassedProposal, command_hash};
use engine_core::inputs::{InputCounter, InputCounters, InputCountersInit, InputSource, MirroredInput};
use engine_core::operator_faults::{FaultProofConfig, Penalty, ProvenFault};
use engine_core::protocol::ProtocolVersion;
use engine_core::staking::StakeSlash;
use engine_core::turns::{RegistryRotationSet, RegistryTurn, SetMember, TurnReason};
use engine_core::types::{AccountId, Millis};

use crate::common::Harness;
use crate::common::close_spread::{ceilings, install_expect};
use crate::common::micro::copy;

pub const DAY_MS: Millis = 24 * 60 * 60 * 1000;
/// The block the fixture's scan completes through, and the counters are read at.
pub const FRONTIER: u64 = 10;
/// The vote and fault proof contracts the fixture records.
pub const VOTE: AccountId = AccountId([0x70; 20]);
pub const FAULT_PROOF: AccountId = AccountId([0x71; 20]);
/// The time every fixture event's block was emitted at, in seconds.
pub const EVENT_TIME: u64 = 1_800_000_000;

/// The latest version over `Harness::v37`'s staking, with the ceilings installed, the vote and fault proof contracts
/// recorded, and a scan completed through `FRONTIER`. No counter is recorded.
pub fn harness() -> Harness {
    let mut h = unscanned(ProtocolVersion::LATEST);
    progress(&mut h, FRONTIER);
    h
}

/// `harness` at `version`, with no scan completed.
pub fn unscanned(version: ProtocolVersion) -> Harness {
    let mut h = Harness::v37();
    install_expect(&mut h, ceilings());
    h.admin(AdminCommand::ActivateProtocol { version });
    h.admin(AdminCommand::SetGovernance(GovernanceConfig { vote: VOTE, restriction_ttl_ms: DAY_MS }));
    let penalty = Penalty { initial_bps: 5_000, decay_ms: DAY_MS };
    h.admin(AdminCommand::SetFaultProof(FaultProofConfig { contract: FAULT_PROOF, penalty }));
    h
}

/// `harness` with every source counted from zero at `FRONTIER`.
pub fn counted_harness() -> Harness {
    let mut h = harness();
    assert_eq!(init(&mut h, every(InputCounter::default())), [Event::AdminApplied]);
    h
}

/// The hash of block `block` in the fixture.
pub fn block_hash(block: u64) -> B256 {
    B256::left_padding_from(&(block + 1).to_be_bytes())
}

/// The staking mirror completes a scan through `block`, stamped now.
pub fn progress(h: &mut Harness, block: u64) -> Vec<Event> {
    let block_time = Some(h.ts);
    let cmd = Command::StakingProgress { block, block_hash: block_hash(block), block_time, named_turn: None };
    let events = h.cmd(cmd);
    assert!(events.is_empty(), "{events:?}");
    events
}

/// Every source counted at `counter`.
pub fn every(counter: InputCounter) -> InputCounters {
    let counter = Some(counter);
    InputCounters {
        vault: counter,
        staking: counter,
        registry: counter,
        schedule: counter,
        vote: counter,
        fault_proof: counter,
    }
}

/// The node's `InitInputCounters` of `counters`, read at `FRONTIER`.
pub fn init(h: &mut Harness, counters: InputCounters) -> Vec<Event> {
    init_at(h, FRONTIER, block_hash(FRONTIER), counters)
}

/// The node's `InitInputCounters` of `counters`, read at `block`.
pub fn init_at(h: &mut Harness, block: u64, block_hash: B256, counters: InputCounters) -> Vec<Event> {
    h.cmd(Command::Admin(AdminCommand::InitInputCounters(InputCountersInit { block, block_hash, counters })))
}

/// `source`'s counter, which the log must count.
pub fn counter(h: &Harness, source: InputSource) -> InputCounter {
    h.engine.input_counters().and_then(|counters| counters.get(source)).expect("the source is counted")
}

/// The input naming event `index`, emitted at `EVENT_TIME`.
pub fn at(index: u64) -> Option<MirroredInput> {
    Some(MirroredInput { index, time: EVENT_TIME })
}

/// The next index of `source`'s counter.
pub fn next(h: &Harness, source: InputSource) -> Option<MirroredInput> {
    at(counter(h, source).count + 1)
}

/// Applies `cmd`, which must move its source's counter over its record.
pub fn counted(h: &mut Harness, cmd: Command) -> Vec<Event> {
    let (source, input, _) = cmd.mirrored_input().expect("a mirrored command");
    let record = cmd.input_record(input.expect("an input").time).expect("a record");
    let expected = counter(h, source).chain(&record.as_record()).expect("a count that advances");
    let events = h.cmd(cmd);
    assert_eq!(counter(h, source), expected, "{events:?}");
    events
}

/// Applies `cmd`, which must be refused as `MirroredInputRefused` and change nothing: the root is that of a command
/// refused before it acts, a malformed scan frontier, at the same seq and time. Returns the refusal's reason.
pub fn refused(h: &mut Harness, cmd: Command) -> String {
    let mut nothing = copy(&h.engine);
    let noop = Command::StakingProgress { block: u64::MAX, block_hash: B256::ZERO, block_time: None, named_turn: None };
    let events = nothing.apply(&Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: noop }).expect("in sequence");
    assert!(matches!(events[..], [Event::AdminRejected { .. }]), "{events:?}");
    let events = h.cmd(cmd);
    assert_eq!(h.engine.state_root(), nothing.state_root(), "a refused input changes nothing: {events:?}");
    match &events[..] {
        [Event::MirroredInputRefused { reason, .. }] => reason.clone(),
        _ => panic!("{events:?}"),
    }
}

/// The block a mirror names: one past the frontier, numbered by the log's length.
pub fn block(h: &Harness) -> u64 {
    FRONTIER + 1 + h.log.len() as u64
}

/// A mirrored `Staked` of `amount` for `account`.
pub fn stake(h: &Harness, account: AccountId, amount: u128, input: Option<MirroredInput>) -> Command {
    let chain_ref = format!("0xstake:{}", h.log.len());
    Command::Stake { account, amount: TokenUnits(amount), block: block(h), chain_ref, input }
}

/// A mirrored `UnstakeCompleted` of `amount` for `account`.
pub fn unstake(h: &Harness, account: AccountId, amount: u128, input: Option<MirroredInput>) -> Command {
    let chain_ref = format!("0xunstake:{}", h.log.len());
    Command::Unstake { account, amount: TokenUnits(amount), block: block(h), chain_ref, input }
}

/// A mirrored `Slashed` of `amount` from `account`, with every field of the event.
pub fn slash(h: &Harness, account: AccountId, amount: u128, input: Option<MirroredInput>) -> StakeSlash {
    StakeSlash {
        account,
        amount: TokenUnits(amount),
        block: block(h),
        chain_ref: format!("0xslash:{}", h.log.len()),
        slasher: Some(AccountId([0x5a; 20])),
        recipient: Some(AccountId([0x5b; 20])),
        unstaking: Some(TokenUnits(amount / 2)),
        bond: Some(TokenUnits(0)),
        input,
    }
}

/// A mirrored `RotationChanged`.
pub fn switch(h: &Harness, enabled: bool, input: Option<MirroredInput>) -> Command {
    let chain_ref = format!("0xrotation:{}", h.log.len());
    Command::SwitchRotation { enabled, election_cancelled: false, block: block(h), chain_ref, input }
}

/// A mirrored `Elected` of `candidate` at `epoch`, in effect a week from now.
pub fn elect(h: &Harness, epoch: u64, candidate: AccountId, input: Option<MirroredInput>) -> Command {
    Command::ElectOperator(RegistryElection {
        epoch,
        candidate,
        admin_key: AccountId([0xe0; 20]),
        admin_pq_key_id: None,
        effective_at: (h.ts / 1_000 + 7 * DAY_MS / 1_000) * 1_000,
        block: block(h),
        chain_ref: format!("0xelect:{}", h.log.len()),
        release: Some(B256::repeat_byte(0xe1)),
        input,
    })
}

/// A mirrored `OperatorInstalled` of `candidate`.
pub fn install(h: &Harness, candidate: AccountId, input: Option<MirroredInput>) -> Command {
    Command::InstallOperator(RegistryInstallation {
        candidate,
        admin_key: AccountId([0xe2; 20]),
        admin_pq_key_id: Some(B256::repeat_byte(0xe3)),
        block: block(h),
        chain_ref: format!("0xinstall:{}", h.log.len()),
        release: Some(B256::repeat_byte(0xe4)),
        input,
    })
}

/// A mirrored `RotationSetAdopted` of set `set` naming two members, in effect now.
pub fn adopt(h: &Harness, set: u32, input: Option<MirroredInput>) -> Command {
    let member = |n: u8| SetMember {
        candidate: AccountId([0xc0 + n; 20]),
        admin_key: AccountId([0xd0 + n; 20]),
        admin_pq_key_id: Some(B256::repeat_byte(0xa0 + n)),
        weight: TokenUnits(1_000 * u128::from(n)),
    };
    Command::AdoptRotationSet(RegistryRotationSet {
        set,
        epoch: u64::from(set),
        effective_at: h.ts / 1_000 * 1_000,
        quorum: true,
        members: vec![member(1), member(2)],
        block: block(h),
        chain_ref: format!("0xset:{}", h.log.len()),
        input,
    })
}

/// A mirrored `TurnAssigned` of `turn` from set `set` to its first member.
pub fn assign(h: &Harness, turn: u64, set: u32, input: Option<MirroredInput>) -> Command {
    Command::AssignTurn(RegistryTurn {
        turn,
        set,
        position: 0,
        reason: TurnReason::Draw,
        candidate: AccountId([0xc1; 20]),
        admin_key: AccountId([0xd1; 20]),
        block: block(h),
        chain_ref: format!("0xturn:{}", h.log.len()),
        release: Some(B256::repeat_byte(0xf1)),
        generation: Some(3),
        input,
    })
}

/// A mirrored `ProposalPassed` of `proposal`, a normal vote to make every market reduce-only.
pub fn pass(h: &Harness, proposal: u64, input: Option<MirroredInput>) -> Command {
    let command = AdminCommand::SetReduceOnly { market: None, reduce_only: true };
    Command::PassProposal(Box::new(PassedProposal {
        proposal,
        fast: false,
        command_hash: command_hash(&command),
        command: Some(command),
        block: block(h),
        chain_ref: format!("0xvote:{}", h.log.len()),
        set: Some(1),
        yes_weight: Some(TokenUnits(2_000)),
        total_weight: Some(TokenUnits(3_000)),
        command_bytes: None,
        input,
    }))
}

/// A mirrored `FaultProven` naming `member`.
pub fn fault(h: &Harness, member: AccountId, input: Option<MirroredInput>) -> Command {
    Command::ProveFault(ProvenFault {
        member,
        turn: 20_000,
        position: 1,
        signer_epoch: 2,
        seq: 1_234,
        block: block(h),
        chain_ref: format!("0xfault:{}", h.log.len()),
        input,
    })
}
