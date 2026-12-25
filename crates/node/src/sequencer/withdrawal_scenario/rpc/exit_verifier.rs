//! The vault's exit verifier blueprint on the scenario's chain, deployed from an account of its own as the deploy
//! runbook does (`checkpoints::scenario::blueprint_initcode`).

use alloy::primitives::Address;
use serde_json::{Value, json};

use crate::checkpoints::scenario::{blueprint_deployer, blueprint_initcode};
use crate::sequencer::withdrawal_scenario::rpc::Chain;

impl Chain {
    /// Deploys the exit verifier blueprint from an impersonated account, so no deployer's nonces move with it.
    /// Error cases:
    /// - a request fails or the deployment reverts
    pub(super) async fn exit_verifier_blueprint(&self) -> anyhow::Result<Address> {
        let from = blueprint_deployer();
        let _: Value = self.request("anvil_setBalance", json!([from, "0x56bc75e2d63100000"])).await?;
        let _: Value = self.request("anvil_impersonateAccount", json!([from])).await?;
        self.create(from, blueprint_initcode()).await
    }
}
