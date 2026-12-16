//! The events the staking mirror reads, and the mirror command each carries.

use alloy::primitives::B256;
use engine_core::command::{AdminCommand, Command};
use engine_core::election::{RegistryElection, RegistryInstallation};
use engine_core::emissions::TokenUnits;
use engine_core::governance::PassedProposal;
use engine_core::operator_faults::ProvenFault;
use engine_core::staking::StakeSlash;
use engine_core::turns::{RegistryRotationSet, RegistryTurn, SetMember, TurnReason};
use engine_core::types::{AccountId, Millis};

/// One mirrorable event: from the staking contract, a stake, an unstake the cooldown has passed or a slash;
/// from the operator registry, a rotation switch or an election; from its schedule, a set or a turn;
/// from the vote contract, a passed proposal; from the fault proof contract, a proven fault.
#[derive(Clone, Debug, PartialEq)]
pub struct StakingEvent {
    pub block: u64,
    pub block_hash: B256,
    pub tx_hash: B256,
    pub log_index: u64,
    pub kind: StakingEventKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StakingEventKind {
    /// `amount` MONKEY base units staked by `account`.
    Staked { account: AccountId, amount: u128 },
    /// `amount` MONKEY base units returned to `account` after the cooldown.
    UnstakeCompleted { account: AccountId, amount: u128 },
    /// From `V110`, `amount` MONKEY base units of `account`'s stake and pending unstake a dispute contract slashed.
    Slashed { account: AccountId, amount: u128 },
    /// The registry turned rotation on or off, cancelling an election not yet in effect or not.
    RotationChanged { enabled: bool, election_cancelled: bool },
    /// The registry elected `candidate`, whose admin key pair, `admin_key` and the ML-DSA-65 key `admin_pq_key_id`,
    /// takes effect at `effective_at` milliseconds.
    Elected { epoch: u64, candidate: AccountId, admin_key: AccountId, admin_pq_key_id: B256, effective_at: Millis },
    /// The timelock installed `candidate`, whose admin key pair, `admin_key` and the ML-DSA-65 key
    /// `admin_pq_key_id`, takes effect seven days after the mirror is logged.
    Installed { candidate: AccountId, admin_key: AccountId, admin_pq_key_id: B256 },
    /// The schedule adopted rotation set `set` at `epoch`'s close, taking effect at `effective_at`
    /// milliseconds, each member with its admin key pair.
    RotationSetAdopted { set: u32, epoch: u64, effective_at: Millis, quorum: bool, members: Vec<SetMember> },
    /// The schedule named `candidate`, under `admin_key`, for `turn`.
    TurnAssigned { turn: u64, set: u32, position: u16, reason: TurnReason, candidate: AccountId, admin_key: AccountId },
    /// The vote contract passed `proposal`, whose command bytes hash to `command_hash` and are the
    /// canonical JSON of `command`, or of no admin command when it is `None`.
    ProposalPassed { proposal: u64, fast: bool, command_hash: B256, command: Option<Box<AdminCommand>> },
    /// The fault proof contract proved that `member`'s enclave signed two heads of `turn`'s assignment
    /// at `position` under `signer_epoch` that disagree at `seq`.
    FaultProven { member: AccountId, turn: u64, position: u16, signer_epoch: u64, seq: u64 },
}

impl StakingEvent {
    /// The engine's reference for this event: `<tx hash>:<log index>`, like a deposit's.
    pub fn chain_ref(&self) -> String {
        format!("{}:{}", self.tx_hash, self.log_index)
    }

    /// The mirror command this event carries, naming the finalised block it was read from so the
    /// engine advances the authenticated mirrored-through frontier.
    pub(super) fn command(&self) -> Command {
        let (block, chain_ref) = (self.block, self.chain_ref());
        match self.kind.clone() {
            StakingEventKind::Staked { account, amount } => {
                Command::Stake { account, amount: TokenUnits(amount), block, chain_ref }
            }
            StakingEventKind::UnstakeCompleted { account, amount } => {
                Command::Unstake { account, amount: TokenUnits(amount), block, chain_ref }
            }
            StakingEventKind::Slashed { account, amount } => {
                Command::Slash(StakeSlash { account, amount: TokenUnits(amount), block, chain_ref })
            }
            StakingEventKind::RotationChanged { enabled, election_cancelled } => {
                Command::SwitchRotation { enabled, election_cancelled, block, chain_ref }
            }
            StakingEventKind::Elected { epoch, candidate, admin_key, admin_pq_key_id, effective_at } => {
                Command::ElectOperator(RegistryElection {
                    epoch,
                    candidate,
                    admin_key,
                    admin_pq_key_id: Some(admin_pq_key_id),
                    effective_at,
                    block,
                    chain_ref,
                })
            }
            StakingEventKind::Installed { candidate, admin_key, admin_pq_key_id } => {
                Command::InstallOperator(RegistryInstallation {
                    candidate,
                    admin_key,
                    admin_pq_key_id: Some(admin_pq_key_id),
                    block,
                    chain_ref,
                })
            }
            StakingEventKind::RotationSetAdopted { set, epoch, effective_at, quorum, members } => {
                Command::AdoptRotationSet(RegistryRotationSet {
                    set,
                    epoch,
                    effective_at,
                    quorum,
                    members,
                    block,
                    chain_ref,
                })
            }
            StakingEventKind::TurnAssigned { turn, set, position, reason, candidate, admin_key } => {
                Command::AssignTurn(RegistryTurn {
                    turn,
                    set,
                    position,
                    reason,
                    candidate,
                    admin_key,
                    block,
                    chain_ref,
                })
            }
            StakingEventKind::ProposalPassed { proposal, fast, command_hash, command } => {
                let command = command.map(|command| *command);
                Command::PassProposal(Box::new(PassedProposal {
                    proposal,
                    fast,
                    command_hash,
                    command,
                    block,
                    chain_ref,
                }))
            }
            StakingEventKind::FaultProven { member, turn, position, signer_epoch, seq } => {
                Command::ProveFault(ProvenFault { member, turn, position, signer_epoch, seq, block, chain_ref })
            }
        }
    }
}
