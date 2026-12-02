//! The sub-account factory read through the custody quorum: the factory's implementation and the address it derives
//! for the probe, at the final block, from providers serving the configured chain and token.

use alloy::primitives::{Address, Bytes};
use alloy::sol_types::SolValue;
use engine_core::types::AccountId;

use crate::custody::chain::BlockLink;
use crate::custody::evm::{BlockRef, Finality, StakingEvent, VaultDeposit, VaultIdentity, VaultReader};
use crate::custody::quorum::Quorum;
use crate::custody::sub_accounts::read_on;
use crate::custody::tests::fakes::{CHAIN_ID, FakeChain, USDC_TOKEN};

const FACTORY: AccountId = AccountId([0x0f; 20]);
const IMPLEMENTATION: Address = Address::repeat_byte(0x1e);
const PROBED: Address = Address::repeat_byte(0x2d);

/// A provider over a fake chain whose factory answers `implementation()` and `subAccountAddress(..)`, or reverts
/// every call when `reverts` is set.
#[derive(Clone)]
struct Provider {
    chain: FakeChain,
    reverts: bool,
}

impl VaultReader for Provider {
    async fn identity(&self) -> anyhow::Result<VaultIdentity> {
        self.chain.identity().await
    }

    async fn finality(&self) -> anyhow::Result<Finality> {
        self.chain.finality().await
    }

    async fn headers(&self, from: u64, to: u64) -> anyhow::Result<Vec<BlockLink>> {
        self.chain.headers(from, to).await
    }

    async fn deposits(&self, from: u64, to: u64) -> anyhow::Result<Vec<VaultDeposit>> {
        self.chain.deposits(from, to).await
    }

    async fn deposit_count(&self, at: BlockRef) -> anyhow::Result<u64> {
        self.chain.deposit_count(at).await
    }

    async fn staking_events(&self, from: u64, to: BlockRef) -> anyhow::Result<Vec<StakingEvent>> {
        self.chain.staking_events(from, to).await
    }

    async fn contract_call(&self, _at: BlockRef, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        anyhow::ensure!(!self.reverts && to == Address::from(FACTORY.0), "execution reverted");
        // `implementation()` takes no arguments; `subAccountAddress(address,uint256)` takes two words.
        let answer = if data.len() == 4 { IMPLEMENTATION } else { PROBED };
        Ok(answer.abi_encode().into())
    }
}

/// A quorum of three providers over fake chains final at block 5.
fn quorum(reverts: bool) -> Quorum<Provider> {
    let providers = (0..3)
        .map(|i| {
            let chain = FakeChain::default();
            {
                let mut state = chain.0.lock().unwrap();
                state.head = 5;
                state.final_block = Some(5);
            }
            (format!("p{i}"), Provider { chain, reverts })
        })
        .collect();
    Quorum::new(providers).unwrap()
}

#[tokio::test]
async fn the_factory_is_read_at_the_final_block() {
    let reading = read_on(&quorum(false), FACTORY, (CHAIN_ID, USDC_TOKEN)).await.unwrap();
    assert_eq!(reading.implementation, AccountId(IMPLEMENTATION.into()));
    assert_eq!(reading.probe, AccountId(PROBED.into()));
}

#[tokio::test]
async fn a_factory_with_no_code_or_providers_of_another_chain_are_refused() {
    let error = read_on(&quorum(true), FACTORY, (CHAIN_ID, USDC_TOKEN)).await.unwrap_err();
    assert!(format!("{error:#}").contains("reading the sub-account factory"), "{error:#}");
    let error = read_on(&quorum(false), FACTORY, (CHAIN_ID + 1, USDC_TOKEN)).await.unwrap_err();
    assert!(format!("{error:#}").contains("not the configured chain"), "{error:#}");
}
