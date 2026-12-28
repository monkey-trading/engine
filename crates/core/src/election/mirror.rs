//! The registry's events as the node mirrors them, and crediting one: why one cannot apply, and its record under its
//! chain reference.

use serde::{Deserialize, Serialize};

use crate::eip712::B256;
use crate::engine::Engine;
use crate::inputs::MirroredInput;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, Millis};

/// The registry's finalised `Elected` event, as the node mirrors it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RegistryElection {
    pub epoch: u64,
    pub candidate: AccountId,
    pub admin_key: AccountId,
    /// The id of the admin key's ML-DSA-65 key, which the event carries for a registry that pairs its admin keys;
    /// set aside before `V111`, and left out of the encoding while absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_pq_key_id: Option<B256>,
    /// The registry's effective time, in milliseconds.
    pub effective_at: Millis,
    /// The finalised Ethereum block the event was mirrored from.
    pub block: u64,
    /// `<tx hash>:<log index>`, credited once.
    pub chain_ref: String,
    /// From `V121`, the release the event names, which its record holds (`inputs`); left out of the encoding while
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<B256>,
    /// From `V121`, its event's index in the registry's count and its block's time (`inputs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<MirroredInput>,
}

/// The registry's finalised `OperatorInstalled` event, as the node mirrors it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RegistryInstallation {
    pub candidate: AccountId,
    pub admin_key: AccountId,
    /// The id of the admin key's ML-DSA-65 key, which the event carries for a registry that pairs its admin keys;
    /// set aside before `V111`, and left out of the encoding while absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_pq_key_id: Option<B256>,
    /// The finalised Ethereum block the event was mirrored from.
    pub block: u64,
    /// `<tx hash>:<log index>`, credited once.
    pub chain_ref: String,
    /// From `V121`, the release the event names, which its record holds (`inputs`); left out of the encoding while
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<B256>,
    /// From `V121`, its event's index in the registry's count and its block's time (`inputs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<MirroredInput>,
}

impl Engine {
    /// Why a registry mirror under `chain_ref`, from `block`, cannot apply, if it cannot: from `V92` a block at
    /// or below the carried frontier among the reasons, and from `V93` any block while a carried genesis's stakes
    /// are mirrored again.
    pub(crate) fn registry_mirror_refusal(&self, chain_ref: &str, block: u64) -> Option<String> {
        if self.protocol_version < ProtocolVersion::V37 {
            Some(format!("operator elections need protocol {:?}", ProtocolVersion::V37))
        } else if self.staking.is_none() {
            Some("staking is not initialised".into())
        } else if self.staking_refs.contains(chain_ref) {
            Some(format!("chain reference {chain_ref} is already mirrored"))
        } else if self.remirroring() {
            // From `V93` the blocks a carried genesis mirrors again are the source's, whose registry state it left.
            Some("no registry event mirrors while the carried stakes are mirrored again".into())
        } else {
            self.carried_frontier_covering(block)
                .map(|through| format!("block {block} is at or below the carried staking frontier at block {through}"))
        }
    }

    /// Credits a registry mirror once under `chain_ref`, advancing the staking mirror's frontier to
    /// `block`.
    pub(crate) fn credit_registry_mirror(&mut self, chain_ref: &str, block: u64) {
        self.staking_refs.insert(chain_ref.to_owned());
        // Checked by `registry_mirror_refusal`.
        let staking = self.staking.as_mut().expect("staking is initialised");
        staking.mirrored_through = Some(staking.mirrored_through.map_or(block, |frontier| frontier.max(block)));
    }
}
