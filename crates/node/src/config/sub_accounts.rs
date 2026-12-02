//! `[custody.sub_accounts]`, from `V94`: the sub-account factory the node records in the log once `V98` is in
//! force (`SUB_ACCOUNTS_FROM`), after the custody quorum has read it (`custody::sub_accounts`), so the engine
//! derives each sub-account's address.

use crate::config::NodeConfig;

impl NodeConfig {
    /// The sub-account factory the config names, which the node records once `V98` is in force.
    pub fn sub_account_factory(&self) -> Option<engine_core::sub_accounts::SubAccountFactory> {
        self.custody.sub_accounts
    }
}
