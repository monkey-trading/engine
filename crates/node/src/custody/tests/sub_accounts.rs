//! The sub-account factory read through the custody quorum: the factory's implementation and the address it derives
//! for the probe, at the final block, from providers serving the configured chain and token.

use alloy::primitives::{Address, Bytes};
use alloy::sol_types::SolValue;
use engine_core::types::AccountId;
use std::sync::{Arc, Mutex};

use crate::custody::chain::BlockLink;
use crate::custody::evm::{BlockRef, Finality, StakingEvent, VaultDeposit, VaultIdentity, VaultReader};
use crate::custody::quorum::Quorum;
use crate::custody::sub_accounts::read_on;
use crate::custody::tests::fakes::{CHAIN_ID, FakeChain, USDC_TOKEN};

const FACTORY: AccountId = AccountId([0x0f; 20]);
const IMPLEMENTATION: Address = Address::repeat_byte(0x1e);
const PROBED: Address = Address::repeat_byte(0x2d);

/// The final block's number, below the head the fake chains report.
const FINAL_BLOCK: u64 = 5;

/// A provider over a fake chain whose factory answers `implementation()` and `subAccountAddress(..)`, or reverts
/// every call when `reverts` is set, and records the block each call runs at.
#[derive(Clone)]
struct Provider {
    chain: FakeChain,
    reverts: bool,
    called_at: Arc<Mutex<Vec<BlockRef>>>,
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

    async fn contract_call(&self, at: BlockRef, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        self.called_at.lock().unwrap().push(at);
        anyhow::ensure!(!self.reverts && to == Address::from(FACTORY.0), "execution reverted");
        // `implementation()` takes no arguments; `subAccountAddress(address,uint256)` takes two words.
        let answer = if data.len() == 4 { IMPLEMENTATION } else { PROBED };
        Ok(answer.abi_encode().into())
    }
}

/// A quorum of three providers over fake chains final at `FINAL_BLOCK`, whose heads are past it, and the blocks
/// their calls ran at.
fn quorum(reverts: bool) -> (Quorum<Provider>, Arc<Mutex<Vec<BlockRef>>>) {
    let called_at = Arc::new(Mutex::new(Vec::new()));
    let providers = (0..3)
        .map(|i| {
            let chain = FakeChain::default();
            {
                let mut state = chain.0.lock().unwrap();
                state.head = FINAL_BLOCK + 4;
                state.final_block = Some(FINAL_BLOCK);
            }
            (format!("p{i}"), Provider { chain, reverts, called_at: called_at.clone() })
        })
        .collect();
    (Quorum::new(providers).unwrap(), called_at)
}

#[tokio::test]
async fn the_factory_is_read_at_the_final_block() {
    let (quorum, called_at) = quorum(false);
    let reading = read_on(&quorum, FACTORY, (CHAIN_ID, USDC_TOKEN)).await.unwrap();
    assert_eq!(reading.implementation, AccountId(IMPLEMENTATION.into()));
    assert_eq!(reading.probe, AccountId(PROBED.into()));
    // Both calls ran at the final block, by number and hash, though the head is past it.
    let calls = called_at.lock().unwrap().clone();
    assert!(calls.len() >= 2, "{calls:?}");
    let finality = quorum.finality().await.unwrap();
    let tagged = finality.tagged.expect("a final block");
    assert!(finality.head > tagged.number, "the head is past the final block");
    assert_eq!(tagged.number, FINAL_BLOCK);
    assert!(calls.iter().all(|at| *at == tagged), "{calls:?} against {tagged:?}");
}

#[tokio::test]
async fn a_factory_with_no_code_or_providers_of_another_chain_are_refused() {
    let error = read_on(&quorum(true).0, FACTORY, (CHAIN_ID, USDC_TOKEN)).await.unwrap_err();
    assert!(format!("{error:#}").contains("reading the sub-account factory"), "{error:#}");
    let error = read_on(&quorum(false).0, FACTORY, (CHAIN_ID + 1, USDC_TOKEN)).await.unwrap_err();
    assert!(format!("{error:#}").contains("not the configured chain"), "{error:#}");
}
