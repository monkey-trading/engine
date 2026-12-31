//! The checkpoint store's interval cap read through the custody quorum at the final block: a cap the providers agree
//! on, no cap when they agree the store reverts `maxInterval()`, and a read that fails tried again, never read as no
//! cap.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use alloy::primitives::{Address, Bytes};
use alloy::sol_types::SolCall;

use crate::checkpoints::store::maxIntervalCall;
use crate::custody::chain::BlockLink;
use crate::custody::evm::{BlockRef, Finality, StakingEvent, VaultDeposit, VaultIdentity, VaultReader};
use crate::custody::quorum::Quorum;
use crate::custody::store_cap::{read_on, retrying};
use crate::custody::tests::fakes::{CHAIN_ID, FakeChain, USDC_TOKEN};

const STORE: Address = Address::repeat_byte(0x5c);
const FINAL_BLOCK: u64 = 5;
const CAP: u64 = 1 << 20;
const CONFIGURED: (u64, Address) = (CHAIN_ID, USDC_TOKEN);

/// A provider over a fake chain whose store answers `cap`, or reverts when `None`, once `failures` of its calls have
/// failed; it records the blocks its calls run at.
#[derive(Clone)]
struct Provider {
    chain: FakeChain,
    cap: Option<u64>,
    failures: Arc<AtomicUsize>,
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

    async fn deposits(&self, _: u64, _: u64) -> anyhow::Result<Vec<VaultDeposit>> {
        unreachable!("the cap's read reads no deposits")
    }

    async fn deposit_count(&self, _: BlockRef) -> anyhow::Result<u64> {
        unreachable!("the cap's read reads no deposit count")
    }

    async fn staking_events(&self, _: u64, _: BlockRef) -> anyhow::Result<Vec<StakingEvent>> {
        unreachable!("the cap's read reads no events")
    }

    async fn contract_call(&self, _: BlockRef, _: Address, _: Bytes) -> anyhow::Result<Bytes> {
        unreachable!("the cap is read as a call that may revert")
    }

    async fn contract_call_or_revert(&self, at: BlockRef, to: Address, data: Bytes) -> anyhow::Result<Option<Bytes>> {
        assert_eq!((to, &data[..4]), (STORE, &maxIntervalCall::SELECTOR[..]));
        let failed = self.failures.try_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1));
        anyhow::ensure!(failed.is_err(), "the provider's transport failed");
        self.called_at.lock().unwrap().push(at);
        Ok(self.cap.map(|cap| maxIntervalCall::abi_encode_returns(&cap).into()))
    }
}

#[tokio::test]
async fn the_cap_is_read_at_the_final_block() {
    let (quorum, called_at) = quorum([Some(CAP); 3], 0);
    assert_eq!(read_on(&quorum, STORE, CONFIGURED).await.unwrap(), Some(CAP));
    let tagged = quorum.finality().await.unwrap().tagged.expect("a final block");
    assert!(called_at.lock().unwrap().iter().all(|at| *at == tagged));
}

/// The alpha's store, deployed before the cap, has no `maxInterval()`: the providers agreeing it reverts reads as no
/// cap, while one provider reverting cannot take the cap away, nor one answering give a store with none a cap.
#[tokio::test]
async fn an_agreed_revert_reads_as_no_cap_and_one_provider_is_outvoted() {
    assert_eq!(read_on(&quorum([None; 3], 0).0, STORE, CONFIGURED).await.unwrap(), None);
    assert_eq!(read_on(&quorum([None, None, Some(CAP)], 0).0, STORE, CONFIGURED).await.unwrap(), None);
    assert_eq!(read_on(&quorum([None, Some(CAP), Some(CAP)], 0).0, STORE, CONFIGURED).await.unwrap(), Some(CAP));
}

/// A transport failure is no revert: the read fails, and is tried again until it succeeds, never read as no cap; a
/// read that never succeeds fails the start.
#[tokio::test(start_paused = true)]
async fn a_failed_read_is_tried_again_and_never_read_as_no_cap() {
    let (failing, _) = quorum([Some(CAP); 3], 6);
    assert!(read_on(&failing, STORE, CONFIGURED).await.is_err(), "no answers, no quorum");
    let attempts = AtomicUsize::new(0);
    let read = || {
        attempts.fetch_add(1, Ordering::SeqCst);
        read_on(&failing, STORE, CONFIGURED)
    };
    let cap = retrying(read, Duration::from_secs(1), Duration::from_secs(60)).await.unwrap();
    assert_eq!(cap, Some(CAP));
    assert_eq!(attempts.load(Ordering::SeqCst), 2, "read again after its providers failed");

    let (down, _) = quorum([None; 3], usize::MAX);
    let never = retrying(|| read_on(&down, STORE, CONFIGURED), Duration::from_secs(1), Duration::from_secs(10));
    assert!(never.await.is_err(), "a read that never succeeds is no cap");
}

// ── Helpers ──

/// A quorum of three providers over fake chains final at `FINAL_BLOCK`, the `i`th answering `caps[i]` once `failures`
/// of the calls across them have failed, and the blocks their answered calls ran at.
fn quorum(caps: [Option<u64>; 3], failures: usize) -> (Quorum<Provider>, Arc<Mutex<Vec<BlockRef>>>) {
    let called_at = Arc::new(Mutex::new(Vec::new()));
    let failures = Arc::new(AtomicUsize::new(failures));
    let providers = caps
        .into_iter()
        .enumerate()
        .map(|(i, cap)| {
            let chain = FakeChain::default();
            {
                let mut state = chain.0.lock().unwrap();
                state.head = FINAL_BLOCK + 4;
                state.final_block = Some(FINAL_BLOCK);
            }
            let provider = Provider { chain, cap, failures: failures.clone(), called_at: called_at.clone() };
            (format!("p{i}"), provider)
        })
        .collect();
    (Quorum::new(providers).unwrap(), called_at)
}
