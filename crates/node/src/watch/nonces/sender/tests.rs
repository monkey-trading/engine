//! These tests cover the sender against a fake chain. A transaction that may still be pending holds back every new
//! call until the chain passes its nonce, and pages the sender's alert after ten minutes. A stored transaction is sent
//! again every `RESEND_MS`, and signed again at higher fees once the chain's price passes its fee cap. A mined one
//! whose receipt a reorganisation took away is sent again. A gap below the stored nonces is filled with a transfer,
//! and a broadcast that every provider rejects holds nothing.

use std::collections::BTreeMap;
use std::sync::Mutex;

use alloy::consensus::TxEnvelope;
use alloy::eips::Decodable2718;
use alloy::primitives::{B256, keccak256};

use super::*;
use crate::test_support::{capture_alerts_and_resolutions, scratch_dir};
use crate::watch::nonces::RESEND_MS;

/// The contract the tests call.
const TO: Address = Address::repeat_byte(0xc0);
/// The agreed block of every poll.
const AT: BlockRef = BlockRef { number: 7, hash: B256::ZERO };
/// The tests' sender's name in its logs, and its alert.
const NAMED: (&str, &str) = ("the tests' sender", "test_held");

/// A fake chain: the nonce mined at every agreed block, the transactions a provider took, the receipts, and the sends
/// that no provider answers or that every provider rejects.
struct Chain {
    mined: Mutex<u64>,
    /// Each transaction a provider took, in order, its resends included.
    taken: Mutex<Vec<Bytes>>,
    /// Whether each transaction, by hash, landed. A transaction with no entry has no receipt.
    receipts: Mutex<BTreeMap<B256, bool>>,
    /// How many of the next sends no provider answers. Such a transaction is not mined until `mine` is called.
    unanswered: Mutex<u32>,
    /// The transactions whose broadcast went unanswered, which `mine` mines.
    mempool: Mutex<Vec<Bytes>>,
    rejects: Mutex<bool>,
    fees: Mutex<(u128, u128)>,
}

impl Chain {
    fn new() -> Self {
        Self {
            mined: Mutex::new(0),
            taken: Mutex::new(Vec::new()),
            receipts: Mutex::new(BTreeMap::new()),
            unanswered: Mutex::new(0),
            mempool: Mutex::new(Vec::new()),
            rejects: Mutex::new(false),
            fees: Mutex::new((10, 1)),
        }
    }

    /// Mines every transaction whose broadcast went unanswered: each lands, and the mined nonce passes it.
    fn mine(&self) {
        for raw in std::mem::take(&mut *self.mempool.lock().unwrap()) {
            self.land(&raw);
        }
    }

    /// Lands `raw`: its receipt shows it landed, and the mined nonce passes its nonce.
    fn land(&self, raw: &Bytes) {
        let nonce = nonce_of(raw);
        self.receipts.lock().unwrap().insert(keccak256(raw), true);
        let mut mined = self.mined.lock().unwrap();
        *mined = (*mined).max(nonce + 1);
    }
}

/// Returns the nonce that `raw` was signed at.
fn nonce_of(raw: &Bytes) -> u64 {
    let TxEnvelope::Eip1559(signed) = TxEnvelope::decode_2718(&mut raw.as_ref()).unwrap() else { panic!("1559") };
    signed.tx().nonce
}

/// Returns the fee cap that `raw` pays.
fn fee_cap_of(raw: &Bytes) -> u128 {
    let TxEnvelope::Eip1559(signed) = TxEnvelope::decode_2718(&mut raw.as_ref()).unwrap() else { panic!("1559") };
    signed.tx().max_fee_per_gas
}

impl AvailabilityChain for Chain {
    fn vault(&self) -> Address {
        Address::ZERO
    }

    async fn view(&self, _: BlockRef, _: &'static str, _: Address, _: Bytes) -> anyhow::Result<Bytes> {
        anyhow::bail!("the sender reads no view")
    }

    async fn published_calls(&self, _: Address, _: u64, _: (u64, u64, u64)) -> anyhow::Result<Vec<Vec<Bytes>>> {
        anyhow::bail!("the sender reads no publication")
    }

    async fn estimate(&self, _: Address, _: Address, _: Bytes) -> anyhow::Result<Option<u64>> {
        Ok(Some(50_000))
    }

    async fn nonce(&self, at: BlockRef, _: Address) -> anyhow::Result<u64> {
        assert_eq!(at, AT);
        Ok(*self.mined.lock().unwrap())
    }

    async fn fees(&self) -> anyhow::Result<(u128, u128)> {
        Ok(*self.fees.lock().unwrap())
    }

    async fn send(&self, raw: &Bytes) -> anyhow::Result<()> {
        if *self.rejects.lock().unwrap() {
            return Err(BroadcastRefused("nonce too low".to_owned()).into());
        }
        self.taken.lock().unwrap().push(raw.clone());
        let mut unanswered = self.unanswered.lock().unwrap();
        if *unanswered > 0 {
            *unanswered -= 1;
            self.mempool.lock().unwrap().push(raw.clone());
            anyhow::bail!("no provider answered the broadcast");
        }
        drop(unanswered);
        // A transaction a provider answers for is mined at once, unless an earlier one waits in the mempool.
        if self.mempool.lock().unwrap().is_empty() {
            self.land(raw);
        } else {
            self.mempool.lock().unwrap().push(raw.clone());
        }
        Ok(())
    }

    async fn landed(&self, hash: B256) -> anyhow::Result<Option<(bool, u64)>> {
        Ok(self.receipts.lock().unwrap().get(&hash).map(|landed| (*landed, AT.number + 1)))
    }
}

/// A sender of the tests' account whose transactions the scratch directory `name` stores.
fn sender(name: &str) -> (Sender, std::path::PathBuf) {
    let dir = scratch_dir(name);
    std::fs::create_dir_all(&dir).unwrap();
    let account = Account::from_key(k256::ecdsa::SigningKey::from_slice(&[0x42; 32]).unwrap(), 31_337);
    (Sender::open(account, (&dir, "nonces.json"), NAMED, (31_337, TO)).unwrap(), dir)
}

/// Calls `TO` from `sender` at the agreed block `AT`, with no wait for a receipt.
async fn call(sender: &mut Sender, chain: &Chain) -> Result<u64, Failed> {
    sender.call(chain, (AT, 0), TO, Bytes::from_static(&[1, 2, 3]), Duration::ZERO).await
}

/// A call whose broadcast no provider answers may still be pending. Until the chain passes its nonce, no new call is
/// signed, a restart included. Then the next call is signed at the nonce after it.
#[tokio::test]
async fn an_unanswered_broadcast_holds_back_the_next_call_until_the_chain_passes_its_nonce() {
    let chain = Chain::new();
    let (mut sender, dir) = sender("nonces-sender-unanswered");
    *chain.unanswered.lock().unwrap() = 1;
    let Err(Failed::Unsent(e)) = call(&mut sender, &chain).await else { panic!("an unanswered broadcast") };
    assert!(e.is::<crate::watch::availability::account::Unbroadcast>(), "{e:#}");
    assert_eq!(sender.pending(), Some(0));
    let Err(Failed::Unsent(e)) = call(&mut sender, &chain).await else { panic!("a held call") };
    assert!(e.is::<Held>(), "{e:#}");
    assert_eq!(chain.taken.lock().unwrap().len(), 1, "nothing new is signed over the pending transaction");
    assert!(sender.tend(&chain, (AT, 0)).await.unwrap(), "the chain has not passed it");
    let account = Account::from_key(k256::ecdsa::SigningKey::from_slice(&[0x42; 32]).unwrap(), 31_337);
    let mut reopened = Sender::open(account, (&dir, "nonces.json"), NAMED, (31_337, TO)).unwrap();
    assert_eq!(reopened.pending(), Some(0), "a restart keeps it");
    chain.mine();
    assert!(!reopened.tend(&chain, (AT, 0)).await.unwrap(), "the chain passed it");
    assert_eq!(reopened.pending(), None);
    call(&mut reopened, &chain).await.unwrap();
    let taken = chain.taken.lock().unwrap();
    assert_eq!((taken.len(), nonce_of(&taken[1])), (2, 1), "the next call is signed at the next nonce");
}

/// A call that lands takes its nonce and holds back nothing, and the next call is signed above it while the agreed
/// block does not show it mined yet.
#[tokio::test]
async fn a_landed_call_holds_back_nothing_and_the_next_is_signed_above_it() {
    let chain = Chain::new();
    let (mut sender, _dir) = sender("nonces-sender-landed");
    call(&mut sender, &chain).await.unwrap();
    assert_eq!(sender.pending(), None);
    *chain.mined.lock().unwrap() = 0;
    call(&mut sender, &chain).await.unwrap();
    let taken = chain.taken.lock().unwrap();
    assert_eq!(taken.iter().map(nonce_of).collect::<Vec<_>>(), [0, 1], "above the stored transaction's nonce");
}

/// A broadcast that every provider rejects holds no nonce, so it holds back nothing.
#[tokio::test]
async fn a_broadcast_every_provider_rejects_holds_nothing() {
    let chain = Chain::new();
    let (mut sender, _dir) = sender("nonces-sender-rejected");
    *chain.rejects.lock().unwrap() = true;
    let Err(Failed::Unsent(e)) = call(&mut sender, &chain).await else { panic!("a rejected broadcast") };
    assert!(e.is::<BroadcastRefused>(), "{e:#}");
    assert_eq!(sender.pending(), None);
    assert!(!sender.tend(&chain, (AT, 0)).await.unwrap());
}

/// A transaction that may still be pending is sent again every `RESEND_MS`, and signed again at its nonce at higher
/// fees once the chain's price passes its fee cap.
#[tokio::test(start_paused = true)]
async fn a_pending_transaction_is_sent_again_and_signed_again_at_higher_fees() {
    let chain = Chain::new();
    let (mut sender, _dir) = sender("nonces-sender-resent");
    *chain.unanswered.lock().unwrap() = 1;
    let _ = call(&mut sender, &chain).await;
    assert!(sender.tend(&chain, (AT, 0)).await.unwrap());
    assert_eq!(chain.taken.lock().unwrap().len(), 1, "not due again until `RESEND_MS` has passed");
    tokio::time::advance(Duration::from_millis(u64::try_from(RESEND_MS).unwrap())).await;
    assert!(sender.tend(&chain, (AT, 0)).await.unwrap());
    let first = chain.taken.lock().unwrap()[0].clone();
    assert_eq!(chain.taken.lock().unwrap()[1], first, "sent again as it is");
    *chain.fees.lock().unwrap() = (1_000, 1);
    tokio::time::advance(Duration::from_millis(u64::try_from(RESEND_MS).unwrap())).await;
    assert!(sender.tend(&chain, (AT, 0)).await.unwrap());
    let resigned = chain.taken.lock().unwrap()[2].clone();
    assert_eq!(nonce_of(&resigned), 0, "at its nonce");
    assert!(fee_cap_of(&resigned) > fee_cap_of(&first), "at higher fees");
    assert_eq!(sender.nonces.kept()[0].sent.raw, resigned, "the replacement is stored");
}

/// A gap below the stored nonces, as after a reorganisation undid a released transaction, is filled with a transfer of
/// nothing to the account itself once it has stood for `RESEND_MS`.
#[tokio::test(start_paused = true)]
async fn a_gap_below_the_stored_nonces_is_filled_with_a_transfer() {
    let chain = Chain::new();
    let (mut sender, _dir) = sender("nonces-sender-gap");
    call(&mut sender, &chain).await.unwrap();
    assert!(!sender.tend(&chain, (AT, 0)).await.unwrap(), "the chain passed the first call");
    *chain.unanswered.lock().unwrap() = 1;
    let _ = call(&mut sender, &chain).await;
    // A reorganisation undoes the first call, so nonce 0 lies below the stored nonce 1 and nothing holds it.
    *chain.mined.lock().unwrap() = 0;
    assert!(sender.tend(&chain, (AT, 0)).await.unwrap());
    tokio::time::advance(Duration::from_millis(u64::try_from(RESEND_MS).unwrap())).await;
    assert!(sender.tend(&chain, (AT, 0)).await.unwrap());
    let taken = chain.taken.lock().unwrap();
    let filler = taken.iter().find(|raw| nonce_of(raw) == 0 && **raw != taken[0]).expect("a transfer at nonce 0");
    let TxEnvelope::Eip1559(signed) = TxEnvelope::decode_2718(&mut filler.as_ref()).unwrap() else { panic!("1559") };
    assert_eq!(signed.tx().to.to().copied(), Some(sender.account.address), "a transfer to the account itself");
    assert!(signed.tx().input.is_empty(), "of nothing");
}

/// A landed transaction whose receipt a reorganisation took away, before the agreed block passed its nonce, may be
/// pending again. Once its resend is due, it is sent again and holds back the next call.
#[tokio::test(start_paused = true)]
async fn a_mined_transaction_whose_receipt_is_gone_is_sent_again() {
    let chain = Chain::new();
    let (mut sender, _dir) = sender("nonces-sender-reorged");
    call(&mut sender, &chain).await.unwrap();
    *chain.mined.lock().unwrap() = 0;
    chain.receipts.lock().unwrap().clear();
    assert!(!sender.tend(&chain, (AT, 0)).await.unwrap(), "its receipt is read again only once due");
    tokio::time::advance(Duration::from_millis(u64::try_from(RESEND_MS).unwrap())).await;
    assert!(sender.tend(&chain, (AT, 0)).await.unwrap(), "no receipt shows it mined any more");
    assert_eq!(chain.taken.lock().unwrap().len(), 2, "sent again");
    let Err(Failed::Unsent(e)) = call(&mut sender, &chain).await else { panic!("a held call") };
    assert!(e.is::<Held>(), "{e:#}");
}

/// A transaction that may still be pending pages the sender's alert, once an episode, after it has held the sender
/// back for ten minutes by block time. The alert resolves once the chain passes its nonce, and the first poll of a run
/// resolves an episode that an earlier run left open.
#[tokio::test]
async fn a_long_hold_pages_the_senders_alert_until_the_chain_passes_the_nonce() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let chain = Chain::new();
    let (mut sender, _dir) = sender("nonces-sender-held");
    assert!(!sender.tend(&chain, (AT, 1_000)).await.unwrap());
    assert_eq!(resolved.try_recv().unwrap()["alert_resolved"], "test_held", "an earlier run's episode");
    *chain.unanswered.lock().unwrap() = 1;
    let _ = call(&mut sender, &chain).await;
    sender.tend(&chain, (AT, 1_000)).await.unwrap();
    sender.tend(&chain, (AT, 1_599)).await.unwrap();
    assert!(alerts.try_recv().is_err(), "held for less than ten minutes");
    sender.tend(&chain, (AT, 1_600)).await.unwrap();
    assert_eq!(alerts.try_recv().unwrap()["alert"], "test_held");
    sender.tend(&chain, (AT, 1_700)).await.unwrap();
    assert!(alerts.try_recv().is_err(), "once an episode");
    chain.mine();
    sender.tend(&chain, (AT, 1_800)).await.unwrap();
    assert_eq!(resolved.try_recv().unwrap()["alert_resolved"], "test_held");
}
