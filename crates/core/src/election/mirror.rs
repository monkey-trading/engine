//! Crediting a registry mirror: why one cannot apply, and its record under its chain reference.

use crate::engine::Engine;
use crate::protocol::ProtocolVersion;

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
