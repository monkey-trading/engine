//! Each mirrored command's event rebuilt as its contract records it: the event's topic0, the block the command names,
//! and `abi.encode` of every field in the event's declared order, from the command's fields. A field the command
//! keeps in milliseconds is whole seconds on chain, and a missing ML-DSA-65 key id is zero, as the registry emits it
//! for an admin key it does not pair.

use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use alloy_sol_types::SolValue;

use crate::command::Command;
use crate::election::{RegistryElection, RegistryInstallation};
use crate::emissions::TokenUnits;
use crate::governance::PassedProposal;
use crate::inputs::{InputRecord, InputSource, MirroredInput};
use crate::operator_faults::ProvenFault;
use crate::staking::StakeSlash;
use crate::turns::{RegistryRotationSet, RegistryTurn, TurnReason};
use crate::types::{AccountId, Millis};

/// A mirrored event's record with its fields owned, as a command rebuilds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedRecord {
    pub kind: B256,
    pub block: u64,
    pub time: u64,
    pub fields: Vec<u8>,
}

impl OwnedRecord {
    /// The record, its fields borrowed.
    pub fn as_record(&self) -> InputRecord<'_> {
        InputRecord { kind: self.kind, block: self.block, time: self.time, fields: &self.fields }
    }
}

impl Command {
    /// The counted source of the event a mirrored command carries, the input it names for it and its chain
    /// reference; `None` for a command that mirrors no event a contract counts.
    pub fn mirrored_input(&self) -> Option<(InputSource, Option<MirroredInput>, &str)> {
        Some(match self {
            Command::Stake { input, chain_ref, .. } | Command::Unstake { input, chain_ref, .. } => {
                (InputSource::Staking, *input, chain_ref)
            }
            Command::Slash(slash) => (InputSource::Staking, slash.input, &slash.chain_ref),
            Command::SwitchRotation { input, chain_ref, .. } => (InputSource::Registry, *input, chain_ref),
            Command::ElectOperator(election) => (InputSource::Registry, election.input, &election.chain_ref),
            Command::InstallOperator(installation) => {
                (InputSource::Registry, installation.input, &installation.chain_ref)
            }
            Command::AdoptRotationSet(adoption) => (InputSource::Schedule, adoption.input, &adoption.chain_ref),
            Command::AssignTurn(assignment) => (InputSource::Schedule, assignment.input, &assignment.chain_ref),
            Command::PassProposal(passed) => (InputSource::Vote, passed.input, &passed.chain_ref),
            Command::ProveFault(fault) => (InputSource::FaultProof, fault.input, &fault.chain_ref),
            _ => return None,
        })
    }

    /// The block a mirrored command names its event from.
    pub(crate) fn mirrored_block(&self) -> Option<u64> {
        Some(match self {
            Command::Stake { block, .. } | Command::Unstake { block, .. } | Command::SwitchRotation { block, .. } => {
                *block
            }
            Command::Slash(slash) => slash.block,
            Command::ElectOperator(election) => election.block,
            Command::InstallOperator(installation) => installation.block,
            Command::AdoptRotationSet(adoption) => adoption.block,
            Command::AssignTurn(assignment) => assignment.block,
            Command::PassProposal(passed) => passed.block,
            Command::ProveFault(fault) => fault.block,
            _ => return None,
        })
    }

    /// The record of the event a mirrored command carries, emitted at `time` in seconds, as its contract records it.
    /// Error cases:
    /// - a command that mirrors no counted event
    /// - a field of the event the command leaves out: a slash's slasher, recipient, unstaking or bond, an election's,
    ///   installation's or turn's release, a turn's generation, or a passed proposal's set or weights, or its bytes
    ///   where its command does not decode, which it names only then
    /// - an effective time that is not a whole number of seconds from zero
    pub fn input_record(&self, time: u64) -> Result<OwnedRecord, String> {
        let (signature, block, fields) = match self {
            Command::Stake { account, amount, block, .. } => {
                ("Staked(address,uint256)", *block, (address(*account), units(*amount)).abi_encode_params())
            }
            Command::Unstake { account, amount, block, .. } => {
                ("UnstakeCompleted(address,uint256)", *block, (address(*account), units(*amount)).abi_encode_params())
            }
            Command::Slash(slash) => {
                ("Slashed(address,address,address,uint256,uint256,uint256)", slash.block, slashed(slash)?)
            }
            Command::SwitchRotation { enabled, election_cancelled, block, .. } => {
                ("RotationChanged(bool,bool)", *block, (*enabled, *election_cancelled).abi_encode_params())
            }
            Command::ElectOperator(election) => {
                ("Elected(uint64,address,address,bytes32,bytes32,uint64)", election.block, elected(election)?)
            }
            Command::InstallOperator(installation) => {
                ("OperatorInstalled(address,address,bytes32,bytes32)", installation.block, installed(installation)?)
            }
            Command::AdoptRotationSet(adoption) => (
                "RotationSetAdopted(uint32,uint64,uint64,bool,address[],address[],bytes32[],uint256[])",
                adoption.block,
                adopted(adoption)?,
            ),
            Command::AssignTurn(assignment) => (
                "TurnAssigned(uint64,uint32,uint16,uint8,address,address,bytes32,uint64)",
                assignment.block,
                assigned(assignment)?,
            ),
            Command::PassProposal(passed) => {
                ("ProposalPassed(uint256,uint32,bool,uint256,uint256,bytes32,bytes)", passed.block, proposal(passed)?)
            }
            Command::ProveFault(fault) => {
                ("FaultProven(address,uint64,uint16,uint64,uint64)", fault.block, proven(fault))
            }
            _ => return Err("the command mirrors no counted event".into()),
        };
        Ok(OwnedRecord { kind: keccak256(signature), block, time, fields })
    }
}

/// `abi.encode` of a staking contract's `Slashed`.
/// Error cases:
/// - a slash leaving out its slasher, recipient, unstaking or bond
fn slashed(slash: &StakeSlash) -> Result<Vec<u8>, String> {
    let StakeSlash { account, amount, slasher, recipient, unstaking, bond, .. } = *slash;
    let (Some(slasher), Some(recipient), Some(unstaking), Some(bond)) = (slasher, recipient, unstaking, bond) else {
        return Err("a counted slash names its slasher, recipient, unstaking and bond".into());
    };
    let fields = (address(account), address(slasher), address(recipient), units(amount), units(unstaking), units(bond));
    Ok(fields.abi_encode_params())
}

/// `abi.encode` of the registry's `Elected`.
/// Error cases:
/// - an election leaving out its release, or an effective time that is not whole seconds
fn elected(election: &RegistryElection) -> Result<Vec<u8>, String> {
    let release = election.release.ok_or("a counted election names its release")?;
    let pq_key_id = election.admin_pq_key_id.unwrap_or_default();
    let effective_at = seconds(election.effective_at)?;
    let (epoch, candidate, admin_key) = (election.epoch, address(election.candidate), address(election.admin_key));
    Ok((epoch, candidate, admin_key, pq_key_id, release, effective_at).abi_encode_params())
}

/// `abi.encode` of the registry's `OperatorInstalled`.
/// Error cases:
/// - an installation leaving out its release
fn installed(installation: &RegistryInstallation) -> Result<Vec<u8>, String> {
    let release = installation.release.ok_or("a counted installation names its release")?;
    let pq_key_id = installation.admin_pq_key_id.unwrap_or_default();
    Ok((address(installation.candidate), address(installation.admin_key), release, pq_key_id).abi_encode_params())
}

/// `abi.encode` of the schedule's `RotationSetAdopted`, its members' fields as parallel lists.
/// Error cases:
/// - an effective time that is not whole seconds
fn adopted(adoption: &RegistryRotationSet) -> Result<Vec<u8>, String> {
    let members = &adoption.members;
    let candidates: Vec<Address> = members.iter().map(|m| address(m.candidate)).collect();
    let admin_keys: Vec<Address> = members.iter().map(|m| address(m.admin_key)).collect();
    let pq_key_ids: Vec<B256> = members.iter().map(|m| m.admin_pq_key_id.unwrap_or_default()).collect();
    let weights: Vec<U256> = members.iter().map(|m| units(m.weight)).collect();
    let effective_at = seconds(adoption.effective_at)?;
    let head = (adoption.set, adoption.epoch, effective_at, adoption.quorum);
    Ok((head.0, head.1, head.2, head.3, candidates, admin_keys, pq_key_ids, weights).abi_encode_params())
}

/// `abi.encode` of the schedule's `TurnAssigned`, its reason 0 for a draw, 1 for a skip and 2 for a promotion.
/// Error cases:
/// - a turn leaving out its release or generation
fn assigned(assignment: &RegistryTurn) -> Result<Vec<u8>, String> {
    let (Some(release), Some(generation)) = (assignment.release, assignment.generation) else {
        return Err("a counted turn names its release and generation".into());
    };
    // A `uint8` takes a word as a `uint16` does.
    let reason: u16 = match assignment.reason {
        TurnReason::Draw => 0,
        TurnReason::Skip => 1,
        TurnReason::Promotion => 2,
    };
    let RegistryTurn { turn, set, position, candidate, admin_key, .. } = *assignment;
    Ok((turn, set, position, reason, address(candidate), address(admin_key), release, generation).abi_encode_params())
}

/// `abi.encode` of the vote contract's `ProposalPassed`: its bytes are the command's canonical JSON where the command
/// decodes, and the bytes the command names otherwise.
/// Error cases:
/// - a proposal leaving out its set or weights, or naming bytes beside a command, or none without one
fn proposal(passed: &PassedProposal) -> Result<Vec<u8>, String> {
    let (Some(set), Some(yes_weight), Some(total_weight)) = (passed.set, passed.yes_weight, passed.total_weight) else {
        return Err("a counted proposal names its set and weights".into());
    };
    let bytes = match (&passed.command, &passed.command_bytes) {
        // Every admin command serialises: its fields are maps, lists, strings and integers.
        (Some(command), None) => Bytes::from(serde_json::to_vec(command).expect("admin commands serialise")),
        (None, Some(bytes)) => bytes.clone(),
        (Some(_), Some(_)) => return Err("a proposal whose command decodes names no other bytes".into()),
        (None, None) => return Err("a counted proposal whose command does not decode names its bytes".into()),
    };
    let fields =
        (U256::from(passed.proposal), set, passed.fast, units(yes_weight), units(total_weight), passed.command_hash);
    Ok((fields.0, fields.1, fields.2, fields.3, fields.4, fields.5, bytes).abi_encode_params())
}

/// `abi.encode` of the fault proof contract's `FaultProven`.
fn proven(fault: &ProvenFault) -> Vec<u8> {
    (address(fault.member), fault.turn, fault.position, fault.signer_epoch, fault.seq).abi_encode_params()
}

/// An account as an address.
pub(super) fn address(account: AccountId) -> Address {
    Address::from(account.0)
}

/// MONKEY base units as a `uint256`.
fn units(amount: TokenUnits) -> U256 {
    U256::from(amount.0)
}

/// Milliseconds as the whole seconds a contract emits.
/// Error cases:
/// - a negative time, or one that is not a whole number of seconds
fn seconds(ms: Millis) -> Result<u64, String> {
    if ms < 0 || ms % 1_000 != 0 {
        return Err(format!("effective time {ms} is not a whole number of seconds from zero"));
    }
    Ok((ms / 1_000) as u64)
}
