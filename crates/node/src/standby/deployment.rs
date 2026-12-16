//! What a follow stint needs of its deployment: the chain and vault its frames are bound to. A node's
//! config gives them, and so does a watcher's, which holds no node config.

use anyhow::Context;
use engine_core::types::AccountId;

use crate::config::NodeConfig;

/// The deployment a follower's frames and heads are bound to.
pub(crate) trait Deployed: Sync {
    /// The chain the vault is on.
    fn chain_id(&self) -> u64;

    /// The vault contract.
    /// Error cases:
    /// - the configured vault does not parse
    fn vault(&self) -> anyhow::Result<AccountId>;

    /// The node's own config, which a rotation-set member's key source reads the chain through; none for a
    /// follower that takes the operator's key by id.
    fn node(&self) -> Option<&NodeConfig>;
}

impl Deployed for NodeConfig {
    /// `custody.chain_id`.
    fn chain_id(&self) -> u64 {
        self.custody.chain_id
    }

    /// `custody.vault`.
    fn vault(&self) -> anyhow::Result<AccountId> {
        self.custody.vault.parse().context("custody.vault")
    }

    /// The config itself.
    fn node(&self) -> Option<&NodeConfig> {
        Some(self)
    }
}

impl<T: Deployed + Send + ?Sized> Deployed for std::sync::Arc<T> {
    /// The shared deployment's chain.
    fn chain_id(&self) -> u64 {
        (**self).chain_id()
    }

    /// The shared deployment's vault.
    fn vault(&self) -> anyhow::Result<AccountId> {
        (**self).vault()
    }

    /// The shared deployment's node config.
    fn node(&self) -> Option<&NodeConfig> {
        (**self).node()
    }
}
