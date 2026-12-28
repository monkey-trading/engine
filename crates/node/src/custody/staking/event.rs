//! The events the staking mirror reads, and the mirror command each carries.

use alloy::primitives::{B256, Bytes};
use engine_core::command::{AdminCommand, Command};
use engine_core::election::{RegistryElection, RegistryInstallation};
use engine_core::emissions::TokenUnits;
use engine_core::governance::PassedProposal;
use engine_core::inputs::{InputSource, MirroredInput};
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
    /// From `V110`, `amount` MONKEY base units of `account`'s stake and pending unstake the dispute contract
    /// `slasher` slashed for `recipient`, `unstaking` of it from the pending unstake and `bond` from the self-bond.
    Slashed { account: AccountId, amount: u128, slasher: AccountId, recipient: AccountId, unstaking: u128, bond: u128 },
    /// The registry turned rotation on or off, cancelling an election not yet in effect or not.
    RotationChanged { enabled: bool, election_cancelled: bool },
    /// The registry elected `candidate`, whose admin key pair, `admin_key` and the ML-DSA-65 key `admin_pq_key_id`,
    /// takes effect at `effective_at` milliseconds, on `release`.
    Elected {
        epoch: u64,
        candidate: AccountId,
        admin_key: AccountId,
        admin_pq_key_id: B256,
        release: B256,
        effective_at: Millis,
    },
    /// The timelock installed `candidate`, whose admin key pair, `admin_key` and the ML-DSA-65 key
    /// `admin_pq_key_id`, takes effect seven days after the mirror is logged, on `release`.
    Installed { candidate: AccountId, admin_key: AccountId, admin_pq_key_id: B256, release: B256 },
    /// The schedule adopted rotation set `set` at `epoch`'s close, taking effect at `effective_at`
    /// milliseconds, each member with its admin key pair.
    RotationSetAdopted { set: u32, epoch: u64, effective_at: Millis, quorum: bool, members: Vec<SetMember> },
    /// The schedule named `candidate`, under `admin_key`, for `turn`, on `release` in `generation`.
    TurnAssigned {
        turn: u64,
        set: u32,
        position: u16,
        reason: TurnReason,
        candidate: AccountId,
        admin_key: AccountId,
        release: B256,
        generation: u64,
    },
    /// The vote contract passed `proposal` by `set`'s vote, `yes_weight` of `total_weight`, whose command
    /// `bytes` hash to `command_hash` and are the canonical JSON of `command`, or of no admin command when it is
    /// `None`.
    ProposalPassed {
        proposal: u64,
        set: u32,
        fast: bool,
        yes_weight: u128,
        total_weight: u128,
        command_hash: B256,
        command: Option<Box<AdminCommand>>,
        bytes: Bytes,
    },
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
    /// engine advances the authenticated mirrored-through frontier. With `input`, the event's place in its
    /// source's count, which a log that counts the source names, it carries the event's every field, so the
    /// engine rebuilds the record its contract counts; without, as a log that counts nothing reads it.
    pub(super) fn command(&self, input: Option<MirroredInput>) -> Command {
        let (block, chain_ref) = (self.block, self.chain_ref());
        let counted = input.is_some();
        match self.kind.clone() {
            StakingEventKind::Staked { account, amount } => {
                Command::Stake { account, amount: TokenUnits(amount), block, chain_ref, input }
            }
            StakingEventKind::UnstakeCompleted { account, amount } => {
                Command::Unstake { account, amount: TokenUnits(amount), block, chain_ref, input }
            }
            StakingEventKind::Slashed { account, amount, slasher, recipient, unstaking, bond } => {
                Command::Slash(StakeSlash {
                    account,
                    amount: TokenUnits(amount),
                    block,
                    chain_ref,
                    slasher: counted.then_some(slasher),
                    recipient: counted.then_some(recipient),
                    unstaking: counted.then_some(TokenUnits(unstaking)),
                    bond: counted.then_some(TokenUnits(bond)),
                    input,
                })
            }
            StakingEventKind::RotationChanged { enabled, election_cancelled } => {
                Command::SwitchRotation { enabled, election_cancelled, block, chain_ref, input }
            }
            StakingEventKind::Elected { epoch, candidate, admin_key, admin_pq_key_id, release, effective_at } => {
                Command::ElectOperator(RegistryElection {
                    epoch,
                    candidate,
                    admin_key,
                    admin_pq_key_id: Some(admin_pq_key_id),
                    effective_at,
                    block,
                    chain_ref,
                    release: counted.then_some(release),
                    input,
                })
            }
            StakingEventKind::Installed { candidate, admin_key, admin_pq_key_id, release } => {
                Command::InstallOperator(RegistryInstallation {
                    candidate,
                    admin_key,
                    admin_pq_key_id: Some(admin_pq_key_id),
                    block,
                    chain_ref,
                    release: counted.then_some(release),
                    input,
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
                    input,
                })
            }
            StakingEventKind::TurnAssigned {
                turn,
                set,
                position,
                reason,
                candidate,
                admin_key,
                release,
                generation,
            } => Command::AssignTurn(RegistryTurn {
                turn,
                set,
                position,
                reason,
                candidate,
                admin_key,
                block,
                chain_ref,
                release: counted.then_some(release),
                generation: counted.then_some(generation),
                input,
            }),
            StakingEventKind::ProposalPassed {
                proposal,
                set,
                fast,
                yes_weight,
                total_weight,
                command_hash,
                command,
                bytes,
            } => {
                let command = command.map(|command| *command);
                // The record hashes the bytes: a command that decodes rebuilds them from its canonical JSON.
                let command_bytes = (counted && command.is_none()).then_some(bytes);
                Command::PassProposal(Box::new(PassedProposal {
                    proposal,
                    fast,
                    command_hash,
                    command,
                    block,
                    chain_ref,
                    set: counted.then_some(set),
                    yes_weight: counted.then_some(TokenUnits(yes_weight)),
                    total_weight: counted.then_some(TokenUnits(total_weight)),
                    command_bytes,
                    input,
                }))
            }
            StakingEventKind::FaultProven { member, turn, position, signer_epoch, seq } => {
                Command::ProveFault(ProvenFault { member, turn, position, signer_epoch, seq, block, chain_ref, input })
            }
        }
    }
}

impl StakingEventKind {
    /// The contract that emits and counts this event.
    pub(crate) fn source(&self) -> InputSource {
        match self {
            StakingEventKind::Staked { .. }
            | StakingEventKind::UnstakeCompleted { .. }
            | StakingEventKind::Slashed { .. } => InputSource::Staking,
            StakingEventKind::RotationChanged { .. }
            | StakingEventKind::Elected { .. }
            | StakingEventKind::Installed { .. } => InputSource::Registry,
            StakingEventKind::RotationSetAdopted { .. } | StakingEventKind::TurnAssigned { .. } => {
                InputSource::Schedule
            }
            StakingEventKind::ProposalPassed { .. } => InputSource::Vote,
            StakingEventKind::FaultProven { .. } => InputSource::FaultProof,
        }
    }
}
