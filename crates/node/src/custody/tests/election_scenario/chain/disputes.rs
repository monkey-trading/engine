//! The dispute contracts the scenarios' vault names at its deployment: a `FaultProof`, and an `InputProof` at the least
//! allowed lag it takes, an hour, which a scenario reaches by moving its node's clock.

use alloy::primitives::{Address, U64};
use alloy::rpc::client::RpcClient;
use alloy::sol_types::SolValue;

use crate::checkpoints::scenario::deploy;

/// The input proof's allowed lag.
pub(in crate::custody::tests::election_scenario) const INPUT_LAG_SECS: u64 = 3_600;
/// The share of a slashed self-bond that every dispute contract the scenarios deploy holds for the member's appeal, or
/// burns where none is appealable, in basis points. It is the deployment's half, set in `[bond_burn]` of
/// `ops/runbooks/production-deployment.toml`.
pub(in crate::custody::tests::election_scenario) const BOND_BURN_BPS: u16 = 5_000;

/// Deploys, from `from`, the fault proof and the input proof over the vault that `from`'s deployment after them makes:
/// that vault's address, the fault proof and the input proof.
pub(super) async fn deploy_disputes(provider: &RpcClient, from: Address) -> (Address, Address, Address) {
    let nonce: U64 = provider.request("eth_getTransactionCount", (from, "pending")).await.unwrap();
    let vault_at = from.create(nonce.to::<u64>() + 2);
    let args = (vault_at, BOND_BURN_BPS).abi_encode_params();
    let fault_proof = deploy(provider, from, "FaultProof.sol/FaultProof.json", &args).await;
    let args = (vault_at, INPUT_LAG_SECS, BOND_BURN_BPS).abi_encode_params();
    let input_proof = deploy(provider, from, "InputProof.sol/InputProof.json", &args).await;
    (vault_at, fault_proof, input_proof)
}
