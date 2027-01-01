//! The watcher's responder account against a fake chain. Each call's nonce is the chain's, voted at an agreed block no
//! older than the block the last call landed in. A reverted call takes its nonce. A call that has not landed holds the
//! next until it lands or counts as dropped, and a dropped call's nonce is used again, as is one a reorganisation undid.

use std::collections::{BTreeMap, VecDeque};

use alloy::consensus::{Transaction, TxEnvelope};
use alloy::eips::Decodable2718;
use alloy::primitives::U256;
use k256::ecdsa::SigningKey;

use super::*;
use crate::custody::BlockRef;
use crate::vote::chain::Committers;
use crate::watch::availability::chain::AvailabilityChain;

const CONTRACT: Address = Address::repeat_byte(0xaa);

/// The fake chain. It answers the agreed blocks in turn, the last one again once it runs out. It holds the account's
/// mined nonce from each block on, the receipt of every call sent, whether every provider refuses a send, and the
/// nonce of each transaction sent.
#[derive(Default)]
struct Fake {
    agreed: Mutex<VecDeque<u64>>,
    mined: Mutex<BTreeMap<u64, u64>>,
    receipt: Mutex<Option<(bool, u64)>>,
    refuses: Mutex<bool>,
    nonces: Mutex<Vec<u64>>,
}

impl Fake {
    /// Sets the agreed blocks to answer next, the account's mined nonce from each block on, and every call's receipt.
    fn set(&self, agreed: &[u64], mined: &[(u64, u64)], receipt: Option<(bool, u64)>) {
        *self.agreed.lock().unwrap() = agreed.iter().copied().collect();
        self.mined.lock().unwrap().extend(mined.iter().copied());
        *self.receipt.lock().unwrap() = receipt;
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
        let mined = self.mined.lock().unwrap();
        Ok(mined.range(..=at.number).next_back().map_or(0, |(_, nonce)| *nonce))
    }

    async fn fees(&self) -> anyhow::Result<(u128, u128)> {
        Ok((10, 1))
    }

    async fn send(&self, raw: &Bytes) -> anyhow::Result<()> {
        let sent = TxEnvelope::decode_2718(&mut raw.as_ref())?;
        self.nonces.lock().unwrap().push(sent.nonce());
        anyhow::ensure!(!*self.refuses.lock().unwrap(), "every provider refused the transaction");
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

fn sending() -> AccountSending<Fake> {
    let key = SigningKey::from_slice(&[0x5a; 32]).expect("a key");
    AccountSending::new(Account::from_key(key, 31_337), Fake::default())
}

impl AccountSending<Fake> {
    fn nonces(&self) -> Vec<u64> {
        self.chain.nonces.lock().unwrap().clone()
    }
}

#[tokio::test(start_paused = true)]
async fn a_call_after_one_that_landed_takes_the_next_nonce() {
    let sender = sending();
    sender.chain.set(&[9], &[(0, 0)], Some((true, 10)));
    assert_eq!(sender.send(CONTRACT, vec![1]).await.unwrap(), 10);
    // The agreed block trails the one the first call landed in for two reads.
    sender.chain.set(&[9, 9, 10], &[(10, 1)], Some((true, 11)));
    sender.send(CONTRACT, vec![2]).await.unwrap();
    assert_eq!(sender.nonces(), [0, 1], "voted at no block before the last call's");
}

#[tokio::test(start_paused = true)]
async fn a_reverted_call_takes_its_nonce() {
    let sender = sending();
    sender.chain.set(&[9], &[(0, 0)], Some((false, 10)));
    let reverted = sender.send(CONTRACT, vec![1]).await.unwrap_err().to_string();
    assert!(reverted.contains("reverted"), "{reverted}");
    sender.chain.set(&[9, 11], &[(10, 1)], Some((true, 12)));
    sender.send(CONTRACT, vec![2]).await.unwrap();
    assert_eq!(sender.nonces(), [0, 1], "the next call goes out past the reverted one");
}

#[tokio::test(start_paused = true)]
async fn a_dropped_call_and_one_a_reorganisation_undid_leave_their_nonce_to_be_used_again() {
    let sender = sending();
    sender.chain.set(&[9], &[(0, 0)], None);
    let waited = sender.send(CONTRACT, vec![1]).await.unwrap_err().to_string();
    assert!(waited.contains("has not landed"), "{waited}");
    let pending = sender.settle().await.unwrap_err().to_string();
    assert!(pending.contains("still pending"), "{pending}");
    tokio::time::advance(PENDING_LIMIT).await;
    assert_eq!(sender.settle().await.unwrap(), None, "dropped");
    // Nothing was mined, so the next call goes out at the same nonce.
    sender.chain.set(&[9], &[], Some((true, 10)));
    sender.send(CONTRACT, vec![2]).await.unwrap();
    // A reorganisation then undoes that call: from block 11 the chain's nonce is 0 again, and the next call uses it.
    sender.chain.set(&[11], &[(10, 1), (11, 0)], Some((true, 12)));
    sender.send(CONTRACT, vec![3]).await.unwrap();
    assert_eq!(sender.nonces(), [0, 0, 0]);
}

#[tokio::test(start_paused = true)]
async fn a_call_every_provider_refused_holds_the_next_only_for_a_calls_wait() {
    let sender = sending();
    sender.chain.set(&[9], &[(0, 0)], None);
    *sender.chain.refuses.lock().unwrap() = true;
    let refused = sender.send(CONTRACT, vec![1]).await.unwrap_err().to_string();
    assert!(refused.contains("refused"), "{refused}");
    // A provider may have taken it though every answer failed, so it waits as a pending call, for a call's wait.
    assert!(sender.settle().await.is_err(), "held while it may still land");
    tokio::time::advance(RECEIPT_WAIT).await;
    assert_eq!(sender.settle().await.unwrap(), None, "dropped after a call's wait");
    // A call a provider took though its answer failed is settled at its block once it lands.
    *sender.chain.refuses.lock().unwrap() = false;
    let _ = sender.send(CONTRACT, vec![2]).await.unwrap_err();
    sender.chain.set(&[13], &[], Some((true, 14)));
    assert_eq!(sender.settle().await.unwrap(), Some(14), "landed late");
}

/// The sender notes each publication's outcome for the watcher's status. Publications that fail one after another fail
/// the responder's check once they have failed for `FAILING_AFTER`, and a publication that lands ends the failure.
#[tokio::test(start_paused = true)]
async fn the_sender_tells_the_status_whether_its_publications_land() {
    let sender = sending();
    let failing = |sender: &AccountSending<Fake>| sender.health.failing(Instant::now());
    assert_eq!(failing(&sender), None, "nothing sent yet");
    sender.chain.set(&[9], &[(0, 0)], Some((true, 10)));
    *sender.chain.refuses.lock().unwrap() = true;
    sender.send(CONTRACT, vec![1]).await.unwrap_err();
    assert_eq!(failing(&sender), None, "one failure is no failing check yet");
    tokio::time::advance(FAILING_AFTER).await;
    let why = failing(&sender).expect("failed for the whole time");
    assert!(why.contains("none has landed") && why.contains("every provider refused"), "{why}");
    *sender.chain.refuses.lock().unwrap() = false;
    sender.send(CONTRACT, vec![2]).await.unwrap();
    assert_eq!(failing(&sender), None, "a publication that landed ends the failure");
    // The failure counts from the first of those that follow one another, whatever failed the later ones.
    *sender.chain.refuses.lock().unwrap() = true;
    sender.chain.set(&[11], &[(10, 1)], Some((true, 12)));
    sender.send(CONTRACT, vec![3]).await.unwrap_err();
    tokio::time::advance(FAILING_AFTER / 2).await;
    sender.send(CONTRACT, vec![4]).await.unwrap_err();
    assert_eq!(failing(&sender), None, "half the time since the first failure");
    tokio::time::advance(FAILING_AFTER / 2).await;
    assert!(failing(&sender).is_some_and(|why| why.contains("the last landed at")), "{:?}", failing(&sender));
}
