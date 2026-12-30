//! The dispute contracts a scenario's vault names beside its fault proof: its holds, a bond escrow at the interim bonds,
//! the `Availability` contract over them with a short deadline the scenario warps past, `LogHeads` for the vault, whose
//! read agrees the block the node's responder reads at, and, for a scenario that votes on prices, a `PriceVote` over the
//! same escrow (`chain::price_vote`). The vault's terms name the holds' address and its dispute contracts the
//! availability contract's and the price vote's, so each is planned at the deployer's nonce before the vault deploys.

use alloy::primitives::{Address, U256};
use alloy::rpc::client::RpcClient;
use alloy::sol_types::SolValue;

use crate::checkpoints::scenario::deploy;

/// The availability bond, 5,000 USDC, as the interim value has it.
pub(in crate::custody::tests::election_scenario) const BOND: u64 = 5_000_000_000;
/// The scenario's deadline: thirty minutes, past a ten-minute window, which it warps past.
pub(in crate::custody::tests::election_scenario) const DEADLINE_SECS: u64 = 1_800;
/// The publisher's gas rate, the interim value.
const GAS_RATE: u64 = 64;

/// The dispute contracts a scenario's vault names beside its fault proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::custody::tests::election_scenario) enum Disputes {
    /// None: the vault names no holds.
    FaultProof,
    /// The holds, the escrow, the availability contract and the log heads.
    Availability,
    /// Those, and a price vote over the same escrow.
    PriceVote,
}

/// The availability contracts, and the price vote where planned, as deployed.
#[derive(Clone, Copy, Debug)]
pub(in crate::custody::tests::election_scenario) struct Deployed {
    pub holds: Address,
    pub escrow: Address,
    pub availability: Address,
    pub log_heads: Address,
    pub price_vote: Option<Address>,
}

/// Where the deployer puts each contract: the vault at its nonce `n + 1`, then the holds, the escrow, the availability
/// contract and the log heads at `n + 2` to `n + 5`, and the price vote at `n + 6`; nothing for a chain without them.
pub(super) struct Plan {
    pub holds: Address,
    availability: Option<Address>,
    price_vote: Option<Address>,
}

impl Plan {
    /// The plan of `disputes` for a deployer `from`, `nonce` its deployment nonce right before the vault's.
    pub(super) fn at(disputes: Disputes, from: Address, nonce: u64) -> Self {
        match disputes {
            Disputes::FaultProof => Self { holds: Address::ZERO, availability: None, price_vote: None },
            Disputes::Availability | Disputes::PriceVote => Self {
                holds: from.create(nonce + 2),
                availability: Some(from.create(nonce + 4)),
                price_vote: (disputes == Disputes::PriceVote).then(|| from.create(nonce + 6)),
            },
        }
    }

    /// The vault's dispute contracts: `fault_proof`, and the availability contract and the price vote when planned.
    pub(super) fn disputes(&self, fault_proof: Address) -> Vec<Address> {
        std::iter::once(fault_proof).chain(self.availability).chain(self.price_vote).collect()
    }

    /// Deploys the planned contracts right after `vault`, over `usdc`.
    pub(super) async fn deploy(
        &self,
        provider: &RpcClient,
        from: Address,
        (vault, usdc): (Address, Address),
    ) -> Option<Deployed> {
        let planned = self.availability?;
        let holds = deploy(provider, from, "CheckpointHolds.sol/CheckpointHolds.json", &vault.abi_encode()).await;
        assert_eq!(holds, self.holds, "the holds the vault's store names");
        let bonds = (U256::from(BOND), U256::from(5 * BOND), U256::from(5 * BOND));
        let escrow_args =
            (usdc, vault, bonds.0, bonds.1, bonds.2, U256::from(2_000), U256::from(8), U256::from(30 * 86_400));
        let escrow = deploy(provider, from, "BondEscrow.sol/BondEscrow.json", &escrow_args.abi_encode_params()).await;
        let args = (vault, escrow, DEADLINE_SECS, U256::from(GAS_RATE), super::BOND_BURN_BPS).abi_encode_params();
        let availability = deploy(provider, from, "Availability.sol/Availability.json", &args).await;
        assert_eq!(availability, planned, "the availability contract the vault names");
        let log_heads = deploy(provider, from, "LogHeads.sol/LogHeads.json", &vault.abi_encode()).await;
        let price_vote = match self.price_vote {
            Some(planned) => {
                let price_vote = super::price_vote::deploy(provider, from, (vault, escrow)).await;
                assert_eq!(price_vote, planned, "the price vote the vault names");
                Some(price_vote)
            }
            None => None,
        };
        Some(Deployed { holds, escrow, availability, log_heads, price_vote })
    }
}
