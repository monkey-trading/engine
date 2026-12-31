//! The price vote a scenario's vault names among its dispute contracts: `PriceVote` over the vault and its bond escrow,
//! with the contract's shortest commit and reveal periods, a minute each, which the scenario warps past, and the
//! deployment's quorum, slash, rule bounds and first rule set (`[price_vote]` in `ops/runbooks/production-deployment.toml`).
//! The price vote holds the deployment's share of a slashed self-bond for the member's appeal.

use alloy::primitives::Address;
use alloy::rpc::client::RpcClient;
use alloy::sol_types::SolValue;

use crate::checkpoints::scenario::deploy as deploy_artifact;

/// The commit and the reveal periods: a minute each, the least the contract takes.
pub(in crate::custody::tests::election_scenario) const PERIOD_SECS: u64 = 60;
/// The quorum: 20% of the total weight.
const QUORUM_BPS: u16 = 2_000;
/// The share of its counted weight a losing voter loses: 10%.
pub(in crate::custody::tests::election_scenario) const SLASH_BPS: u16 = 1_000;
/// The bounds every rule set keeps: a window of 1 to 300 seconds and tolerances up to 500 bps.
const BOUNDS: (u32, u32, u16) = (1, 300, 500);
/// The first rule set: 30 seconds either side of a quote's time, and each asset class's tolerance in the engine's
/// `AssetClass` order, crypto's 15 bps last.
const RULES: (u32, [u16; 8]) = (30, [5, 10, 10, 10, 10, 10, 10, 15]);

/// Deploys the price vote over `vault` and its bond escrow `escrow`, from `from`, and returns its address.
pub(super) async fn deploy(provider: &RpcClient, from: Address, (vault, escrow): (Address, Address)) -> Address {
    let terms = (PERIOD_SECS, PERIOD_SECS, QUORUM_BPS, SLASH_BPS);
    let args = (vault, escrow, terms, BOUNDS, RULES, super::BOND_BURN_BPS).abi_encode_params();
    deploy_artifact(provider, from, "PriceVote.sol/PriceVote.json", &args).await
}
