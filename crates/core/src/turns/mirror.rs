//! The schedule's events as the node mirrors them.

use serde::{Deserialize, Serialize};

use crate::eip712::B256;
use crate::inputs::MirroredInput;
use crate::turns::{SetMember, TurnReason};
use crate::types::{AccountId, Millis};

/// The schedule's finalised `RotationSetAdopted` event, as the node mirrors it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RegistryRotationSet {
    pub set: u32,
    pub epoch: u64,
    /// When it takes effect on chain, in milliseconds.
    pub effective_at: Millis,
    /// Whether the close reached its quorum, so the snapshot replaced the set.
    pub quorum: bool,
    pub members: Vec<SetMember>,
    /// The finalised Ethereum block the event was mirrored from.
    pub block: u64,
    /// `<tx hash>:<log index>`, credited once.
    pub chain_ref: String,
    /// From `V121`, its event's index in the schedule's count and its block's time (`inputs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<MirroredInput>,
}

/// The schedule's finalised `TurnAssigned` event, as the node mirrors it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RegistryTurn {
    pub turn: u64,
    pub set: u32,
    pub position: u16,
    pub reason: TurnReason,
    pub candidate: AccountId,
    pub admin_key: AccountId,
    /// The finalised Ethereum block the event was mirrored from.
    pub block: u64,
    /// `<tx hash>:<log index>`, credited once.
    pub chain_ref: String,
    /// From `V121`, the release and generation the event names, which its record holds (`inputs`); each left out of
    /// the encoding while absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<B256>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    /// From `V121`, its event's index in the schedule's count and its block's time (`inputs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<MirroredInput>,
}
