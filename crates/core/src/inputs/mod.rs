//! The events the engine mirrors from chain, each counted and hashed by the contract that emits it
//! (`contracts/src/InputRecords.sol`, which holds the definition), in six sources, in this order: the vault's deposits
//! (`Deposited`, `HouseDeposited` and `SurplusBooked`, one for each deposit id, the n-th for id n − 1), `Staking`'s
//! stakes (`Staked`, `UnstakeCompleted` and `Slashed`), the operator registry's elections (`RotationChanged`,
//! `Elected` and `OperatorInstalled`), the schedule's sets and turns (`RotationSetAdopted` and `TurnAssigned`), the
//! vote contract's passed proposals (`ProposalPassed`) and the fault proof contract's faults (`FaultProven`).
//!
//! The n-th event's record is its kind, the event's topic0, then the block number and the timestamp of its emission
//! as 32-byte big-endian words, then `abi.encode` of the event's fields, indexed ones included, in their declared
//! order. A contract's running hash is zero before any event and `keccak256(hash_{n-1} ‖ keccak256(record_n))` after
//! the n-th. The vectors in `tests/fixtures/input_records.json`, which the contracts' tests share, hold both sides to
//! it.
//!
//! From `V121` the engine keeps, for each source the node's `InitInputCounters` names, the count and running hash of
//! the events its log has consumed (`count`): each mirrored command names its event's index in its contract's count
//! and its block's timestamp, and only the next index applies, so a gap, a repeat or another order changes nothing.
//! The vault's counter moves as the finalised custody frontier passes each deposit id (`vault`). The counters are part
//! of the remaining-state leaf, so the state root commits them once `InitInputCounters` records them. The inputs digest
//! commits every counter: `keccak256("engine.inputs.v1" ‖ count ‖ hash ‖ …)`, each count a big-endian `uint64` and an
//! uncounted source's count and hash zero, or zero while no counters are recorded. A checkpoint signs it, and a
//! proof against a contract's own count, hash and emission times strikes one that commits otherwise.
//! `Engine::inputs_digest` returns the digest that a checkpoint signs.

use std::fmt;

use alloy_primitives::{B256, U256, keccak256};
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::protocol::ProtocolVersion;

mod count;
mod records;
mod vault;
pub use records::OwnedRecord;
pub(crate) use vault::admits_vault_count;
pub use vault::{ReceiptEvent, vault_record};

/// The inputs digest's domain tag.
const DIGEST_TAG: &[u8; 16] = b"engine.inputs.v1";

/// One mirrored event as its contract records it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputRecord<'a> {
    /// The event's topic0, `keccak256` of its signature.
    pub kind: B256,
    /// The number of the block that emitted it, as the chain's logs carry it.
    pub block: u64,
    /// The timestamp, in seconds, of the block that emitted it.
    pub time: u64,
    /// `abi.encode` of the event's fields, indexed ones included, in their declared order.
    pub fields: &'a [u8],
}

/// A contract whose events the engine mirrors and counts, in the digest's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InputSource {
    Vault,
    Staking,
    Registry,
    Schedule,
    Vote,
    FaultProof,
}

/// A contract's count of the events it emitted and their running hash, as far as a log has consumed them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct InputCounter {
    pub count: u64,
    pub hash: B256,
}

/// The counter of each source the log counts; a source left out counts nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct InputCounters {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault: Option<InputCounter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staking: Option<InputCounter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<InputCounter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<InputCounter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vote: Option<InputCounter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault_proof: Option<InputCounter>,
}

/// The index of a mirrored event in its contract's count, from 1, and the timestamp in seconds of the block that
/// emitted it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct MirroredInput {
    pub index: u64,
    pub time: u64,
}

/// The counters a log starts from, as the custody quorum read each counted source's count and hash at the finalised
/// `block`, the vault's at the finalised custody frontier's deposit count.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct InputCountersInit {
    pub block: u64,
    pub block_hash: B256,
    pub counters: InputCounters,
}

impl InputRecord<'_> {
    /// The record's bytes: the kind, the block and the time as words, then the fields.
    pub fn encode(&self) -> Vec<u8> {
        [self.kind.as_slice(), &U256::from(self.block).to_be_bytes::<32>(), &U256::from(self.time).to_be_bytes::<32>()]
            .concat()
            .into_iter()
            .chain(self.fields.iter().copied())
            .collect()
    }

    /// The contract's running hash after this record, from `previous`, its hash before it.
    pub fn chain(&self, previous: B256) -> B256 {
        keccak256([previous.as_slice(), keccak256(self.encode()).as_slice()].concat())
    }
}

impl InputSource {
    /// Every source, in the digest's order.
    pub const ALL: [InputSource; 6] = [
        InputSource::Vault,
        InputSource::Staking,
        InputSource::Registry,
        InputSource::Schedule,
        InputSource::Vote,
        InputSource::FaultProof,
    ];

    /// Whether a carried genesis's stakes, mirrored again, hold this source's events until they are (`remirror`).
    fn held_by_remirror(self) -> bool {
        matches!(self, InputSource::Registry | InputSource::Schedule | InputSource::Vote | InputSource::FaultProof)
    }
}

impl fmt::Display for InputSource {
    /// The contract, in words.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            InputSource::Vault => "vault",
            InputSource::Staking => "staking contract",
            InputSource::Registry => "operator registry",
            InputSource::Schedule => "operator schedule",
            InputSource::Vote => "vote contract",
            InputSource::FaultProof => "fault proof contract",
        })
    }
}

impl InputCounter {
    /// The counter after `record`, the next event; `None` at a count of `u64::MAX`, which cannot advance.
    pub fn chain(self, record: &InputRecord<'_>) -> Option<InputCounter> {
        Some(InputCounter { count: self.count.checked_add(1)?, hash: record.chain(self.hash) })
    }
}

impl InputCounters {
    /// `source`'s counter, or `None` while the log does not count it.
    pub fn get(&self, source: InputSource) -> Option<InputCounter> {
        match source {
            InputSource::Vault => self.vault,
            InputSource::Staking => self.staking,
            InputSource::Registry => self.registry,
            InputSource::Schedule => self.schedule,
            InputSource::Vote => self.vote,
            InputSource::FaultProof => self.fault_proof,
        }
    }

    /// Sets `source`'s counter, `None` leaving the source uncounted.
    pub fn set(&mut self, source: InputSource, counter: Option<InputCounter>) {
        let slot = match source {
            InputSource::Vault => &mut self.vault,
            InputSource::Staking => &mut self.staking,
            InputSource::Registry => &mut self.registry,
            InputSource::Schedule => &mut self.schedule,
            InputSource::Vote => &mut self.vote,
            InputSource::FaultProof => &mut self.fault_proof,
        };
        *slot = counter;
    }

    /// The inputs digest: `keccak256` of the tag, then each source's count as a big-endian `uint64` and its hash, in
    /// order, an uncounted source's both zero.
    pub fn digest(&self) -> B256 {
        let mut bytes = DIGEST_TAG.to_vec();
        for counter in InputSource::ALL.map(|source| self.get(source).unwrap_or_default()) {
            bytes.extend_from_slice(&counter.count.to_be_bytes());
            bytes.extend_from_slice(counter.hash.as_slice());
        }
        keccak256(bytes)
    }
}

impl Engine {
    /// From `V121`, the counters of the sources the log counts, once `InitInputCounters` has recorded them.
    pub fn input_counters(&self) -> Option<&InputCounters> {
        self.input_counters.as_ref()
    }

    /// The inputs digest a checkpoint signs: zero while no counters are recorded.
    pub fn inputs_digest(&self) -> B256 {
        self.input_counters.as_ref().map_or(B256::ZERO, InputCounters::digest)
    }

    /// `source`'s counter, while the log counts it.
    pub(crate) fn input_counter(&self, source: InputSource) -> Option<InputCounter> {
        let counters = self.input_counters.as_ref().filter(|_| self.protocol_version >= ProtocolVersion::V121)?;
        counters.get(source)
    }
}
