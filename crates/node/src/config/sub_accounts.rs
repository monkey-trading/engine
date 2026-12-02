//! `[custody.sub_accounts]`, from `V94`: the sub-account factory the node records in the log once `V98` is in
//! force (`SUB_ACCOUNTS_FROM`), after the custody quorum has read it (`custody::sub_accounts`), so the engine
//! derives each sub-account's address, and the runtime code its factory and their implementation must run.

use engine_core::eip712::B256;
use engine_core::sub_accounts::SubAccountFactory;
use engine_core::types::AccountId;
use serde::Deserialize;

use crate::config::NodeConfig;

/// `[custody.sub_accounts]`: the factory, the init-code hash of its clones, and the keccak-256 of the runtime code
/// the factory and its implementation run, which `contracts/test/fixtures/sub_account_code.json` holds for the
/// contracts in this tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubAccountsSection {
    pub factory: AccountId,
    pub init_code_hash: B256,
    pub factory_code_hash: B256,
    pub implementation_code_hash: B256,
}

impl SubAccountsSection {
    /// The factory the engine records.
    pub fn recorded(&self) -> SubAccountFactory {
        SubAccountFactory { factory: self.factory, init_code_hash: self.init_code_hash }
    }
}

impl NodeConfig {
    /// The sub-account factory the config names, which the node records once `V98` is in force.
    pub fn sub_account_factory(&self) -> Option<SubAccountFactory> {
        self.custody.sub_accounts.as_ref().map(SubAccountsSection::recorded)
    }
}
