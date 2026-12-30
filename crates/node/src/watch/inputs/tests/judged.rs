//! The input judgment over a scripted chain: a fault found at a block not yet final ends at the final judgment once the
//! chain no longer shows it, its posting held until then; a checkpoint posted again at its seq and root with another
//! stamp or signer epoch is judged afresh on them; a restart pages the faults kept open again; and a posting whose
//! counters the copy does not hold pages and does not settle.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use alloy::primitives::{Address, B256, Bytes, U256, address};
use alloy::sol_types::{SolCall, SolValue};
use engine_core::types::AccountId;

use super::{COUNTER, LAG, checkpoint, counter};
use crate::checkpoints::store::StoredCheckpoint;
use crate::custody::{BlockRef, Observed, PostedCheckpoint};
use crate::test_support::{capture_alerts_and_resolutions, scratch_dir};
use crate::watch::chain::{HeadVerdict, WatchChain};
use crate::watch::inputs::abi::{epochStruckCall, inputCountCall, inputHashAtCall, inputTimeAtCall, sourceOfCall};
use crate::watch::inputs::rules::{Counted, Kind, Proof};
use crate::watch::inputs::{Capture, Inputs};

const INPUT_PROOF: Address = address!("0x00000000000000000000000000000000000000f1");
const DEPLOYMENT: (u64, Address) = (31_337, address!("0x00000000000000000000000000000000000000ba"));

/// A chain whose vault source, the one source the input proof resolves, counts what a test sets, and whose store keeps
/// what a test sets.
#[derive(Default)]
struct Judging {
    count: Mutex<u64>,
    hashes: Mutex<BTreeMap<u64, B256>>,
    times: Mutex<BTreeMap<u64, u64>>,
    stored: Mutex<BTreeMap<u64, StoredCheckpoint>>,
    /// Whether every read fails, as when no majority of the providers answers.
    unreadable: Mutex<bool>,
}

impl Judging {
    /// The vault source counting `count` events, the hash after each of `hashes`' counts `byte` repeated, and each of
    /// `times`' events emitted at its time.
    fn counts(&self, count: u64, hashes: &[(u64, u8)], times: &[(u64, u64)]) {
        *self.count.lock().unwrap() = count;
        *self.hashes.lock().unwrap() = hashes.iter().map(|(n, byte)| (*n, B256::repeat_byte(*byte))).collect();
        *self.times.lock().unwrap() = times.iter().copied().collect();
    }

    /// The store keeping `checkpoint` at its seq.
    fn holds(&self, checkpoint: &Counted) {
        let stored = StoredCheckpoint {
            inputs: checkpoint.inputs,
            signer: address!("0x0000000000000000000000000000000000000001"),
            epoch: checkpoint.epoch,
            turn: checkpoint.turn,
            position: checkpoint.position,
            stamp: checkpoint.stamp,
            ..StoredCheckpoint::absent()
        };
        self.stored.lock().unwrap().insert(checkpoint.seq, stored);
    }
}

impl WatchChain for Judging {
    async fn observe(&self) -> anyhow::Result<Observed> {
        unreachable!("the judgment is handed its agreed block")
    }

    async fn checkpoints(&self, _: u64, _: u64, _: BlockRef) -> anyhow::Result<(Vec<PostedCheckpoint>, BlockRef)> {
        unreachable!("the judgment walks no events")
    }

    async fn header(&self, _: u64) -> anyhow::Result<BlockRef> {
        unreachable!("the judgment reads no header")
    }

    async fn signers(&self, _: BlockRef, _: u64) -> anyhow::Result<BTreeSet<AccountId>> {
        unreachable!("the judgment reads no signer")
    }

    async fn stored(&self, _: BlockRef, seq: u64) -> anyhow::Result<StoredCheckpoint> {
        Ok(self.stored.lock().unwrap().get(&seq).cloned().unwrap_or_else(StoredCheckpoint::absent))
    }

    async fn head_verdict(
        &self,
        _: BlockRef,
        _: (u64, (u64, B256)),
        _: Option<&engine_wire::PqPublicKey>,
    ) -> anyhow::Result<HeadVerdict> {
        unreachable!("the judgment checks no head")
    }

    async fn view(&self, _: BlockRef, _: &'static str, _: Address, data: Bytes) -> anyhow::Result<Bytes> {
        anyhow::ensure!(!*self.unreadable.lock().unwrap(), "no majority of the providers answered");
        if let Ok(call) = sourceOfCall::abi_decode(&data) {
            return Ok((if call.source == 0 { COUNTER } else { Address::ZERO }).abi_encode().into());
        }
        if let Ok(call) = inputHashAtCall::abi_decode(&data) {
            let n = call.n.saturating_to::<u64>();
            return Ok(self.hashes.lock().unwrap().get(&n).copied().unwrap_or_default().abi_encode().into());
        }
        if let Ok(call) = inputTimeAtCall::abi_decode(&data) {
            let n = call.n.saturating_to::<u64>();
            return Ok(self.times.lock().unwrap().get(&n).copied().unwrap_or_default().abi_encode().into());
        }
        if epochStruckCall::abi_decode(&data).is_ok() {
            return Ok(false.abi_encode().into());
        }
        anyhow::bail!("an unscripted read: {data}")
    }

    async fn view_or_revert(
        &self,
        _: BlockRef,
        _: &'static str,
        to: Address,
        data: Bytes,
    ) -> anyhow::Result<Option<Bytes>> {
        assert_eq!((to, data), (COUNTER, Bytes::from(inputCountCall {}.abi_encode())), "only the count is read so");
        Ok(Some(U256::from(*self.count.lock().unwrap()).abi_encode().into()))
    }
}

/// The agreed block 20, final.
fn observed() -> Observed {
    let at = BlockRef { number: 20, hash: B256::repeat_byte(20) };
    Observed { at, time: 0, signer: AccountId([1; 20]), epoch: 2, latest: None, head: None, finalized: Some(at) }
}

/// A judgment with nothing held, in a directory named for `test`.
fn judgment(test: &str) -> Inputs {
    let dir = scratch_dir(test);
    std::fs::create_dir_all(&dir).unwrap();
    Inputs::open(&dir, DEPLOYMENT, INPUT_PROOF, LAG).unwrap()
}

/// The faults open, by seq, signer epoch, stamp and kind.
fn faults(inputs: &Inputs) -> Vec<(u64, u64, u64, Kind)> {
    let faults = inputs.faults();
    faults
        .iter()
        .map(|fault| (fault.checkpoint.seq, fault.checkpoint.epoch, fault.checkpoint.stamp, fault.kind()))
        .collect()
}

#[tokio::test]
async fn a_fault_found_before_its_block_is_final_ends_at_the_final_judgment_and_holds_its_posting_until_then() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let chain = Judging::default();
    // The checkpoint counts three of the vault's events, and the vault two: a count past the contract's.
    let held = checkpoint(10, (2, 7, 1), 10_000, (counter(3, 7), counter(0, 0)));
    let posting = (held.seq, held.root);
    chain.counts(2, &[(2, 5)], &[]);
    chain.holds(&held);
    let mut inputs = judgment("watch-inputs-judged-final");
    inputs.take(posting, Capture::Held(Box::new(held.clone())), false);
    inputs.judge(&chain, &observed(), |_| false).await;
    assert!(inputs.pending(&posting), "judged at a block not yet final, it does not settle");
    assert_eq!(faults(&inputs), [(10, 2, held.stamp, Kind::Mismatch)]);
    inputs.page(&chain, &observed()).await;
    let paged = alerts.try_recv().expect("the fault pages");
    assert_eq!((paged["alert"].as_str(), paged["seq"].as_str()), ("watch_inputs_false", "10"));
    assert_eq!((paged["source"].as_str(), paged["kind"].as_str()), ("vault", "mismatch"));

    // A reorganisation of the vault: the final block shows its third event, whose hash is the checkpoint's.
    chain.counts(3, &[(3, 7)], &[]);
    inputs.judge(&chain, &observed(), |_| true).await;
    assert!(faults(&inputs).is_empty(), "the final judgment no longer finds it");
    let ended = resolved.try_recv().expect("the fault ends");
    assert_eq!((ended["alert_resolved"].as_str(), ended["seq"].as_str()), ("watch_inputs_false", "10"));
    assert!(!inputs.pending(&posting), "judged once final, it settles");
    assert!(inputs.done.contains(&posting), "and is done with");
}

/// A judgment whose read of the input proof's sources fails judges nothing and fails the status's `input_proof` check,
/// until a read succeeds.
#[tokio::test]
async fn a_failed_read_of_the_sources_fails_the_check_until_a_read_succeeds() {
    let chain = Judging::default();
    let held = checkpoint(10, (2, 7, 1), 10_000, (counter(2, 5), counter(0, 0)));
    chain.counts(2, &[(2, 5)], &[]);
    chain.holds(&held);
    let mut inputs = judgment("watch-inputs-judged-unread");
    inputs.take((held.seq, held.root), Capture::Held(Box::new(held.clone())), false);
    assert_eq!(inputs.failing(), None);
    *chain.unreadable.lock().unwrap() = true;
    inputs.judge(&chain, &observed(), |_| false).await;
    assert!(inputs.failing().is_some_and(|why| why.contains("sources could not be read")), "{:?}", inputs.failing());
    *chain.unreadable.lock().unwrap() = false;
    inputs.judge(&chain, &observed(), |_| false).await;
    assert_eq!(inputs.failing(), None, "a read that succeeds clears it");
}

#[tokio::test]
async fn a_checkpoint_posted_again_at_its_seq_and_root_with_another_stamp_is_judged_afresh_on_it() {
    let chain = Judging::default();
    // The vault's fourth event, which the checkpoint does not count, was emitted at `emitted`.
    let emitted = 6_000;
    chain.counts(4, &[(3, 7)], &[(4, emitted)]);
    // Stamped the allowed lag after it, the checkpoint is not stale.
    let first = checkpoint(10, (2, 7, 1), emitted + LAG, (counter(3, 7), counter(0, 0)));
    let posting = (first.seq, first.root);
    let mut inputs = judgment("watch-inputs-judged-stamp");
    inputs.take(posting, Capture::Held(Box::new(first.clone())), false);
    inputs.judge(&chain, &observed(), |_| false).await;
    assert!(faults(&inputs).is_empty(), "in time");

    // A reorganisation posts it again at its seq and root, stamped a second later: stale.
    let later = checkpoint(10, (2, 7, 1), emitted + LAG + 1, (counter(3, 7), counter(0, 0)));
    inputs.take(posting, Capture::Held(Box::new(later.clone())), true);
    assert!(inputs.pending(&posting), "the posting is held again, to be judged on its new fields");
    inputs.judge(&chain, &observed(), |_| true).await;
    assert_eq!(faults(&inputs), [(10, 2, later.stamp, Kind::Stale)]);
    assert_eq!(inputs.faults()[0].proof, Proof::Stale { index: 4 });
    assert!(!inputs.pending(&posting));
}

#[tokio::test]
async fn a_checkpoint_posted_again_under_another_signer_epoch_is_judged_on_it_and_the_earlier_epochs_fault_ends() {
    let (_guard, _alerts, mut resolved) = capture_alerts_and_resolutions();
    let chain = Judging::default();
    chain.counts(2, &[(2, 5)], &[]);
    let first = checkpoint(10, (2, 7, 1), 10_000, (counter(3, 7), counter(0, 0)));
    let posting = (first.seq, first.root);
    let mut inputs = judgment("watch-inputs-judged-epoch");
    inputs.take(posting, Capture::Held(Box::new(first.clone())), false);
    inputs.judge(&chain, &observed(), |_| false).await;
    assert_eq!(faults(&inputs), [(10, 2, first.stamp, Kind::Mismatch)]);

    let moved = Counted { epoch: 3, ..first.clone() };
    inputs.take(posting, Capture::Held(Box::new(moved.clone())), false);
    inputs.judge(&chain, &observed(), |_| false).await;
    assert_eq!(faults(&inputs), [(10, 3, first.stamp, Kind::Mismatch)], "the fault names the epoch now posted");
    let ended = resolved.try_recv().expect("the earlier epoch's fault ends");
    assert_eq!((ended["alert_resolved"].as_str(), ended["epoch"].as_str()), ("watch_inputs_false", "2"));
    assert!(
        inputs.earlier(&Counted { seq: 11, ..first.clone() }).is_none(),
        "the replaced snapshot pairs with nothing"
    );
    assert_eq!(inputs.earlier(&Counted { seq: 11, ..moved }).map(|earlier| earlier.epoch), Some(3));
}

#[tokio::test]
async fn a_restart_pages_the_faults_kept_open_again_for_its_own_deployment_only() {
    let chain = Judging::default();
    chain.counts(2, &[(2, 5)], &[]);
    let held = checkpoint(10, (2, 7, 1), 10_000, (counter(3, 7), counter(0, 0)));
    chain.holds(&held);
    let dir = scratch_dir("watch-inputs-judged-restart");
    std::fs::create_dir_all(&dir).unwrap();
    let mut first = Inputs::open(&dir, DEPLOYMENT, INPUT_PROOF, LAG).unwrap();
    first.take((held.seq, held.root), Capture::Held(Box::new(held.clone())), false);
    first.judge(&chain, &observed(), |_| false).await;
    first.save().unwrap();
    let kept = first.faults();
    assert_eq!(kept.len(), 1);
    drop(first);

    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let mut restarted = Inputs::open(&dir, DEPLOYMENT, INPUT_PROOF, LAG).unwrap();
    assert_eq!(restarted.faults(), kept, "the faults open are read back");
    restarted.page(&chain, &observed()).await;
    let paged = alerts.try_recv().expect("the restart pages the fault again");
    assert_eq!((paged["alert"].as_str(), paged["seq"].as_str()), ("watch_inputs_false", "10"));
    let other = Inputs::open(&dir, (1, DEPLOYMENT.1), INPUT_PROOF, LAG).unwrap();
    assert!(other.faults().is_empty(), "another deployment's faults are not taken");
}

#[tokio::test]
async fn a_posting_whose_counters_the_copy_does_not_hold_pages_and_does_not_settle_until_they_are_judged() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let chain = Judging::default();
    let mut inputs = judgment("watch-inputs-judged-unheld");
    let held = checkpoint(10, (2, 7, 1), 10_000, (counter(0, 0), counter(0, 0)));
    let posting = (held.seq, held.root);
    inputs.take(posting, Capture::Unheld, true);
    assert!(inputs.pending(&posting), "a posting whose counters cannot be judged does not settle");
    inputs.page(&chain, &observed()).await;
    let paged = alerts.try_recv().expect("it pages");
    assert_eq!((paged["alert"].as_str(), paged["seq"].as_str()), ("watch_inputs_unjudged", "10"));
    inputs.take(posting, Capture::Held(Box::new(held)), true);
    let ended = resolved.try_recv().expect("the episode ends once the counters are held");
    assert_eq!((ended["alert_resolved"].as_str(), ended["seq"].as_str()), ("watch_inputs_unjudged", "10"));
    inputs.judge(&chain, &observed(), |_| true).await;
    assert!(!inputs.pending(&posting));
}
