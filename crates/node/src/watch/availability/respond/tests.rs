//! The watcher's responder account against a fake chain. A call's nonce is voted at an agreed block no older than the
//! block the last call landed in. A call that has not landed holds the next until it lands or counts as dropped. A
//! reverted call takes its nonce.

use std::collections::VecDeque;

use alloy::primitives::U256;
use k256::ecdsa::SigningKey;

use super::*;
use crate::custody::BlockRef;
use crate::vote::chain::Committers;
use crate::watch::availability::chain::AvailabilityChain;

const CONTRACT: Address = Address::repeat_byte(0xaa);

/// The fake chain: the agreed blocks it answers in turn, the last one again once it runs out, the receipt of every
/// call sent, and the blocks the nonces were voted at.
#[derive(Default)]
struct Fake {
    agreed: Mutex<VecDeque<u64>>,
    receipt: Mutex<Option<(bool, u64)>>,
    voted_at: Mutex<Vec<u64>>,
    sent: Mutex<usize>,
}

impl Fake {
    fn answering(agreed: &[u64], receipt: Option<(bool, u64)>) -> Self {
        Self { agreed: Mutex::new(agreed.iter().copied().collect()), receipt: Mutex::new(receipt), ..Self::default() }
    }
}

impl AvailabilityChain for Fake {
    fn vault(&self) -> Address {
        Address::repeat_byte(0x11)
    }

    async fn view(&self, _: BlockRef, _: &'static str, _: Address, _: Bytes) -> anyhow::Result<Bytes> {
        unreachable!("the responder's sender makes no view call")
    }

    async fn published_calls(&self, _: Address, _: u64, _: (u64, u64, u64)) -> anyhow::Result<Vec<Vec<Bytes>>> {
        unreachable!("the responder's sender reads no publication")
    }

    async fn estimate(&self, _: Address, to: Address, _: Bytes) -> anyhow::Result<Option<u64>> {
        assert_eq!(to, CONTRACT);
        Ok(Some(100_000))
    }

    async fn nonce(&self, at: BlockRef, _: Address) -> anyhow::Result<u64> {
        self.voted_at.lock().unwrap().push(at.number);
        Ok(0)
    }

    async fn fees(&self) -> anyhow::Result<(u128, u128)> {
        Ok((10, 1))
    }

    async fn send(&self, _: &Bytes) -> anyhow::Result<()> {
        *self.sent.lock().unwrap() += 1;
        Ok(())
    }

    async fn landed(&self, _: B256) -> anyhow::Result<Option<(bool, u64)>> {
        Ok(*self.receipt.lock().unwrap())
    }
}

impl VoteChain for Fake {
    async fn agreed(&self) -> anyhow::Result<(BlockRef, u64)> {
        let mut agreed = self.agreed.lock().unwrap();
        let number = if agreed.len() > 1 { agreed.pop_front() } else { agreed.front().copied() };
        let number = number.expect("an agreed block");
        Ok((BlockRef { number, hash: B256::from(U256::from(number)) }, 1_000))
    }

    async fn finalized(&self) -> anyhow::Result<Option<BlockRef>> {
        unreachable!("the responder's sender reads no final block")
    }

    async fn balance(&self, _: BlockRef, _: Address) -> anyhow::Result<U256> {
        unreachable!("the responder's sender reads no balance")
    }

    async fn committers(&self, _: Address, _: u64, _: (u64, u64, u64)) -> anyhow::Result<Committers> {
        unreachable!("the responder's sender reads no vote")
    }
}

fn sending(fake: Fake) -> AccountSending<Fake> {
    let key = SigningKey::from_slice(&[0x5a; 32]).expect("a key");
    AccountSending::new(Account::from_key(key, 31_337), fake)
}

#[tokio::test(start_paused = true)]
async fn a_call_after_one_that_landed_votes_its_nonce_at_a_block_past_it() {
    let sender = sending(Fake::answering(&[9], Some((true, 10))));
    assert_eq!(sender.send(CONTRACT, vec![1]).await.unwrap(), 10);
    // The agreed block trails the one the first call landed in for two reads.
    *sender.chain.agreed.lock().unwrap() = [9, 9, 10].into();
    sender.send(CONTRACT, vec![2]).await.unwrap();
    assert_eq!(*sender.chain.voted_at.lock().unwrap(), [9, 10], "voted at no block before the last call's");
}

#[tokio::test(start_paused = true)]
async fn a_reverted_call_takes_its_nonce() {
    let sender = sending(Fake::answering(&[9], Some((false, 10))));
    let reverted = sender.send(CONTRACT, vec![1]).await.unwrap_err().to_string();
    assert!(reverted.contains("reverted"), "{reverted}");
    *sender.chain.agreed.lock().unwrap() = [9, 11].into();
    *sender.chain.receipt.lock().unwrap() = Some((true, 12));
    sender.send(CONTRACT, vec![2]).await.unwrap();
    assert_eq!(*sender.chain.voted_at.lock().unwrap(), [9, 11], "the next nonce is voted past the reverted call");
}

#[tokio::test(start_paused = true)]
async fn a_call_that_has_not_landed_holds_the_next_until_it_lands_or_counts_as_dropped() {
    let sender = sending(Fake::answering(&[9], None));
    let waited = sender.send(CONTRACT, vec![1]).await.unwrap_err().to_string();
    assert!(waited.contains("has not landed"), "{waited}");
    let pending = sender.settle().await.unwrap_err().to_string();
    assert!(pending.contains("still pending"), "{pending}");
    // Dropped once it has waited out the limit: no nonce was taken, so the next call votes the chain's own.
    tokio::time::advance(PENDING_LIMIT).await;
    assert_eq!(sender.settle().await.unwrap(), None, "dropped");
    assert_eq!(sender.settle().await.unwrap(), None, "nothing pending");
    // A call that lands late is settled at its block, and the next nonce is voted past it.
    let _ = sender.send(CONTRACT, vec![2]).await.unwrap_err();
    *sender.chain.receipt.lock().unwrap() = Some((true, 14));
    assert_eq!(sender.settle().await.unwrap(), Some(14), "landed late");
    *sender.chain.agreed.lock().unwrap() = [13, 14].into();
    sender.send(CONTRACT, vec![3]).await.unwrap();
    assert_eq!(*sender.chain.voted_at.lock().unwrap(), [9, 9, 14], "voted past the late call's block");
}
