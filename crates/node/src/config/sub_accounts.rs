//! `[custody.sub_accounts]`, from `V94`: the sub-account factory the node records in the log once, after the
//! custody quorum has read it (`custody::sub_accounts`), so the engine derives each sub-account's address.

use anyhow::bail;

use crate::config::NodeConfig;

impl NodeConfig {
    /// The sub-account factory the config names, which the node records once `V94` is in force.
    pub fn sub_account_factory(&self) -> Option<engine_core::sub_accounts::SubAccountFactory> {
        self.custody.sub_accounts
    }

    /// Refuses, in a production build, a config that names a sub-account factory: sub-accounts stay off for
    /// customers until the owner's standing moves onto the owner (#1431), so no production log records one
    /// and the engine refuses every opening there.
    /// Error cases:
    /// - `production` and `[custody.sub_accounts]` is present
    pub(crate) fn refuse_sub_accounts(&self, production: bool) -> anyhow::Result<()> {
        if production && self.custody.sub_accounts.is_some() {
            bail!("a production build takes no [custody.sub_accounts]: sub-accounts are not open to customers yet");
        }
        Ok(())
    }
}
