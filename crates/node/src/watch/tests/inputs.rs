//! The input judgment in a watcher's poll, over a real follower's copy: a checkpoint posted after the log head at its
//! seq was replaced, which lets the seq go, is still held and judged once its block is final, on the counters the copy
//! keeps beside its digest. So is one whose entry a gap the copy took from chain lacks, on the digest and counters the
//! gap's edge proved, which the copy also compares the store's digest with.

use std::collections::{BTreeMap, BTreeSet};

use alloy::primitives::{Address, B256, Bytes, U256, address};
use alloy::sol_types::{SolCall, SolValue};
use engine_core::types::AccountId;

use super::copy::{DOMAIN, checkpoints, open, signer};
use super::gap::gapped;
use super::poll::{Scripted, block, config, posted, ticks, watcher};
use crate::checkpoints::store::StoredCheckpoint;
use crate::custody::{BlockRef, Observed, PostedCheckpoint};
use crate::test_support::{TestSequencer, capture_alerts_and_resolutions, scratch_dir};
use crate::watch::chain::{HeadVerdict, WatchChain};
use crate::watch::following::{Deployment, Following};
use crate::watch::inputs::Inputs;
use crate::watch::inputs::abi::{epochStruckCall, inputCountCall, inputHashAtCall, inputTimeAtCall, sourceOfCall};
use crate::watch::inputs::rules::Kind;

const INPUT_PROOF: Address = address!("0x00000000000000000000000000000000000000f1");
const COUNTER: Address = address!("0x00000000000000000000000000000000000000d1");
const LAG: u64 = 3_600;

/// What the vault's counting contract shows: its count, the hash after each count and the time each event was emitted.
#[derive(Default)]
struct Shown {
    count: u64,
    hashes: BTreeMap<u64, B256>,
    times: BTreeMap<u64, u64>,
}

/// `Scripted`, with a store that keeps what a test sets and an input proof that resolves no source, so a judgment
/// reads nothing more and finds nothing; or, with `shown` set, resolves the vault source to a contract that shows it.
struct Counting {
    inner: Scripted,
    stored: BTreeMap<u64, StoredCheckpoint>,
    shown: Option<Shown>,
}

impl WatchChain for Counting {
    async fn observe(&self) -> anyhow::Result<Observed> {
        self.inner.observe().await
    }

    async fn checkpoints(&self, from: u64, to: u64, at: BlockRef) -> anyhow::Result<(Vec<PostedCheckpoint>, BlockRef)> {
        self.inner.checkpoints(from, to, at).await
    }

    async fn header(&self, number: u64) -> anyhow::Result<BlockRef> {
        self.inner.header(number).await
    }

    async fn signers(&self, at: BlockRef, epoch: u64) -> anyhow::Result<BTreeSet<AccountId>> {
        self.inner.signers(at, epoch).await
    }

    async fn stored(&self, _: BlockRef, seq: u64) -> anyhow::Result<StoredCheckpoint> {
        Ok(self.stored.get(&seq).cloned().unwrap_or_else(StoredCheckpoint::absent))
    }

    async fn head_verdict(
        &self,
        at: BlockRef,
        head: (u64, (u64, B256)),
        key: Option<&engine_wire::PqPublicKey>,
    ) -> anyhow::Result<HeadVerdict> {
        self.inner.head_verdict(at, head, key).await
    }

    async fn view(&self, _: BlockRef, _: &'static str, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        if let Ok(call) = sourceOfCall::abi_decode(&data) {
            assert_eq!(to, INPUT_PROOF);
            let source = if call.source == 0 && self.shown.is_some() { COUNTER } else { Address::ZERO };
            return Ok(source.abi_encode().into());
        }
        let shown = self.shown.as_ref().expect("a source is read only where one is shown");
        if let Ok(call) = inputHashAtCall::abi_decode(&data) {
            let hash = shown.hashes.get(&call.n.saturating_to::<u64>()).copied().unwrap_or_default();
            return Ok(hash.abi_encode().into());
        }
        if let Ok(call) = inputTimeAtCall::abi_decode(&data) {
            return Ok(shown
                .times
                .get(&call.n.saturating_to::<u64>())
                .copied()
                .unwrap_or_default()
                .abi_encode()
                .into());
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
        Ok(self.shown.as_ref().map(|shown| U256::from(shown.count).abi_encode().into()))
    }
}

#[tokio::test]
async fn a_checkpoint_posted_after_the_head_at_its_seq_was_replaced_is_held_and_judged_on_the_counters_kept() {
    let (operator, dir) = (scratch_dir("watch-inputs-released-operator"), scratch_dir("watch-inputs-released-data"));
    ticks(&operator, 24).await;
    let (seq, root) = checkpoints(&operator)[0];
    let root = B256::from(root.0);
    let copy = open(&operator);
    let (link, tip) = (copy.replica().link_at(seq).expect("the link").link, copy.replica().last_seq().unwrap());
    let tip_link = copy.replica().link_at(tip).expect("the tip's link").link;
    let digest = copy.replica().inputs_at(seq).expect("the digest at the checkpoint entry");
    drop(copy);
    let mut observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: None,
        head: Some((seq, link)),
        finalized: Some(block(20)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let scripted = Scripted { observed, verdict: None, asked: Default::default(), events: Vec::new() };
    let mut watcher = watcher(&cfg, &operator, Counting { inner: scripted, stored: BTreeMap::new(), shown: None }, 0);
    let deployment = (DOMAIN.chain_id, Address::from(DOMAIN.vault.0));
    watcher.inputs = Some(Inputs::open(&cfg.data_dir, deployment, INPUT_PROOF, 3_600).unwrap());

    // The head at the checkpoint's seq, then one at the tip: no posting names the seq yet, so it is let go.
    watcher.judge(&observed).unwrap();
    observed.head = Some((tip, tip_link));
    watcher.judge(&observed).unwrap();

    // The checkpoint lands in block 5, which is not final yet.
    observed.finalized = Some(block(4));
    watcher.chain.inner.events = vec![posted(seq, root, 5)];
    let record = StoredCheckpoint {
        root,
        inputs: digest,
        signer: Address::from(signer().0),
        epoch: 1,
        ..StoredCheckpoint::absent()
    };
    watcher.chain.stored.insert(seq, record);
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    watcher.read_stored(&observed).await;
    watcher.judge_inputs(&observed).await.unwrap();
    let held = |watcher: &crate::watch::Watcher<'_, Counting>| {
        watcher.inputs.as_ref().expect("the judgment runs").pending(&(seq, root))
    };
    assert!(held(&watcher), "held, on the counters the copy kept past the seq's release");

    // Once its block is final and its record read again, it is judged and lets its posting settle.
    observed.finalized = Some(block(20));
    watcher.read_stored(&observed).await;
    watcher.judge_inputs(&observed).await.unwrap();
    assert!(!held(&watcher), "judged once final");
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    assert!(!paged.iter().any(|alert| alert["alert"].starts_with("watch_inputs")), "{paged:?}");
}

/// The test sequencer's log in `dir`, counting its inputs, the vault's counter moving across two checkpoints; the seqs
/// of the checkpoints (`TestSequencer::count_moving_inputs`).
async fn counted_moving(dir: &std::path::Path) -> (u64, u64) {
    let node = TestSequencer::start(dir, 1024);
    let (_, before, lacked) = node.count_moving_inputs().await;
    node.stop().await;
    (before, lacked)
}

/// On a log that counts its inputs, a checkpoint whose entry a gap the copy took from chain lacks keeps the digest and
/// counters the gap's edge proved once its seq is let go: a record of another digest pages Critical
/// `watch_checkpoint_mismatch` on the inputs, and a record of that digest is held until its block is final and judged
/// then, on those counters.
#[tokio::test]
async fn a_checkpoint_a_gap_lacks_is_compared_and_judged_on_the_proved_inputs_once_its_seq_is_let_go() {
    let (operator, dir) = (scratch_dir("watch-inputs-gap-operator"), scratch_dir("watch-inputs-gap-data"));
    let (before, seq) = counted_moving(&operator).await;
    let (_, root) = checkpoints(&operator).into_iter().find(|(held, _)| *held == seq).expect("the lacked checkpoint");
    let whole = open(&operator).replica().inputs_at(seq).expect("the digest a whole replay holds there");
    assert!(!whole.is_zero(), "the counters are recorded, so the digest is not zero");
    let mut follower = gapped(&operator, "watch-inputs-gap-copy", (before + 1, seq), false);
    let proved = follower.replica().proved(seq).expect("the gap's edge proved the checkpoint");
    assert_eq!(proved.inputs, whole, "the digest a whole replay holds there");
    let counters = open(&operator).replica().counters_at(seq).expect("the counters a whole replay holds there");
    assert_eq!((proved.counters, counters[0].count), (counters, 1), "the vault's counter has counted one deposit");
    follower.release(seq);
    follower.forget_root(seq);
    let held = (follower.replica().inputs_at(seq), follower.replica().counters_at(seq));
    assert_eq!(held, (Some(proved.inputs), Some(proved.counters)), "kept past the seq's release");

    let mut observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((seq, root)),
        head: None,
        finalized: Some(block(4)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let events = vec![posted(seq, root, 5)];
    let scripted = Scripted { observed, verdict: None, asked: Default::default(), events };
    // The vault's contract counts the second deposit too, emitted when the checkpoint was stamped: only the proved
    // counters, one event behind it, agree with it, and a default counter would make the checkpoint stale.
    let emitted = proved.stamp / 1_000;
    let shown = Shown { count: 2, hashes: [(1, counters[0].hash)].into(), times: [(1, emitted), (2, emitted)].into() };
    let chain = Counting { inner: scripted, stored: BTreeMap::new(), shown: Some(shown) };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    let deployment = Deployment { chain_id: DOMAIN.chain_id, vault: DOMAIN.vault };
    watcher.following = Following::over(follower, deployment, cfg.follow.clone());
    let vault = (DOMAIN.chain_id, Address::from(DOMAIN.vault.0));
    watcher.inputs = Some(Inputs::open(&cfg.data_dir, vault, INPUT_PROOF, 3_600).unwrap());
    let record = |inputs: B256| StoredCheckpoint {
        root,
        prefix: proved.prefix,
        stamp: proved.stamp,
        inputs,
        signer: Address::from(signer().0),
        epoch: 1,
        ..StoredCheckpoint::absent()
    };

    // A record of another digest differs on the inputs.
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    watcher.stored.insert((seq, root), record(B256::repeat_byte(0x77)));
    watcher.judge(&observed).unwrap();
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    let mismatch = paged.iter().find(|alert| alert["alert"] == "watch_checkpoint_mismatch").expect("a page");
    assert_eq!(mismatch["field"], "inputs", "{paged:?}");

    // A record of the proved digest is held while its block is not final, and judged once it is.
    watcher.chain.stored.insert(seq, record(proved.inputs));
    watcher.stored.insert((seq, root), record(proved.inputs));
    watcher.judge(&observed).unwrap();
    let ended: Vec<_> = std::iter::from_fn(|| resolved.try_recv().ok()).collect();
    assert!(ended.iter().any(|alert| alert["alert_resolved"] == "watch_checkpoint_mismatch"), "{ended:?}");
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    assert!(paged.iter().any(|alert| alert["alert"] == "watch_checkpoint_unauthenticated"), "{paged:?}");
    watcher.judge_inputs(&observed).await.unwrap();
    let pending = |watcher: &crate::watch::Watcher<'_, Counting>| {
        watcher.inputs.as_ref().expect("the judgment runs").pending(&(seq, root))
    };
    assert!(pending(&watcher), "held on the counters the gap's edge proved");
    observed.finalized = Some(block(20));
    watcher.read_stored(&observed).await;
    watcher.judge_inputs(&observed).await.unwrap();
    assert!(!pending(&watcher), "judged once final");
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    assert!(!paged.iter().any(|alert| alert["alert"].starts_with("watch_inputs")), "{paged:?}");
    assert!(!paged.iter().any(|alert| alert["alert"] == "watch_checkpoint_mismatch"), "{paged:?}");
}

/// A poll of the watcher: the walk, the store's records, the input judgment, then the other judgments.
async fn poll(watcher: &mut crate::watch::Watcher<'_, Counting>, observed: &Observed) {
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    watcher.read_stored(observed).await;
    watcher.judge_inputs(observed).await.unwrap();
    watcher.judge(observed).unwrap();
}

/// A posting whose root the copy does not hold, whose record the store keeps with the copy's inputs digest and stamped
/// in time, replaced by a reorganisation at the same seq, root and digest with a stamp past the allowed lag: the
/// posting is read again at every poll, so its final judgment, which a record read before its block was final cannot
/// make, finds the stale fault.
#[tokio::test]
async fn a_posting_replaced_while_its_root_differs_is_judged_final_on_the_record_read_once_its_block_is_final() {
    let (operator, dir) = (scratch_dir("watch-inputs-replaced-operator"), scratch_dir("watch-inputs-replaced-data"));
    ticks(&operator, 24).await;
    let (seq, _) = checkpoints(&operator)[0];
    let digest = open(&operator).replica().inputs_at(seq).expect("the digest at the checkpoint entry");
    // The root the copy does not hold at the seq, so each poll pages the posting as `watch_root_mismatch`.
    let root = B256::repeat_byte(0x55);
    let emitted = 6_000;
    // The vault's contract counts one event, emitted at that time.
    let shown = Shown { count: 1, times: [(1, emitted)].into(), ..Shown::default() };
    let record = |secs: u64| StoredCheckpoint {
        root,
        inputs: digest,
        signer: Address::from(signer().0),
        epoch: 1,
        stamp: secs * 1_000 + 999,
        ..StoredCheckpoint::absent()
    };
    let mut observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: None,
        head: None,
        finalized: Some(block(4)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let events = vec![posted(seq, root, 5)];
    let scripted = Scripted { observed, verdict: None, asked: Default::default(), events };
    let mut watcher =
        watcher(&cfg, &operator, Counting { inner: scripted, stored: BTreeMap::new(), shown: Some(shown) }, 0);
    let deployment = (DOMAIN.chain_id, Address::from(DOMAIN.vault.0));
    watcher.inputs = Some(Inputs::open(&cfg.data_dir, deployment, INPUT_PROOF, LAG).unwrap());
    let faults = |watcher: &crate::watch::Watcher<'_, Counting>| watcher.inputs.as_ref().unwrap().faults();
    let pending =
        |watcher: &crate::watch::Watcher<'_, Counting>| watcher.inputs.as_ref().unwrap().pending(&(seq, root));

    // Block 5 is not final: the record is in time, so nothing is found, and the root's page does not hold the posting
    // from being judged again.
    watcher.chain.stored.insert(seq, record(emitted + LAG));
    poll(&mut watcher, &observed).await;
    assert!(faults(&watcher).is_empty(), "in time");
    assert!(pending(&watcher), "held until its block is final");

    // A reorganisation replaces it with the same seq, root and digest, stamped a second later. Once its block is final
    // a judgment on the record read before then is not the final one.
    watcher.chain.stored.insert(seq, record(emitted + LAG + 1));
    observed.finalized = Some(block(20));
    watcher.judge_inputs(&observed).await.unwrap();
    assert!(pending(&watcher), "a record read at a block where its posting was not final does not settle it");
    assert!(faults(&watcher).is_empty());

    // The poll reads the record again at the block that shows its posting final.
    poll(&mut watcher, &observed).await;
    let found = faults(&watcher);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!((found[0].kind(), found[0].checkpoint.stamp), (Kind::Stale, (emitted + LAG + 1) * 1_000 + 999));
    assert!(!pending(&watcher), "judged once final");
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    assert!(paged.iter().any(|alert| alert["alert"] == "watch_inputs_false" && alert["kind"] == "stale"), "{paged:?}");
}

/// A posting the input judgment holds on a record read before its block was final is queued to be read again, whatever
/// its root's verdict, and the record read at a poll whose finalized block holds its block's replaces it.
#[tokio::test]
async fn a_posting_held_on_a_record_not_read_final_is_read_again_until_it_is() {
    let (operator, dir) = (scratch_dir("watch-inputs-reread-operator"), scratch_dir("watch-inputs-reread-data"));
    ticks(&operator, 24).await;
    let (seq, _) = checkpoints(&operator)[0];
    let digest = open(&operator).replica().inputs_at(seq).expect("the digest at the checkpoint entry");
    let root = B256::repeat_byte(0x55);
    let record = |stamp| StoredCheckpoint {
        root,
        inputs: digest,
        stamp,
        signer: Address::from(signer().0),
        epoch: 1,
        ..StoredCheckpoint::absent()
    };
    let mut observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: None,
        head: None,
        finalized: Some(block(4)),
    };
    let cfg = config(&dir);
    let (_guard, _alerts, _resolved) = capture_alerts_and_resolutions();
    let scripted = Scripted { observed, verdict: None, asked: Default::default(), events: vec![posted(seq, root, 5)] };
    let mut watcher = watcher(&cfg, &operator, Counting { inner: scripted, stored: BTreeMap::new(), shown: None }, 0);
    let deployment = (DOMAIN.chain_id, Address::from(DOMAIN.vault.0));
    watcher.inputs = Some(Inputs::open(&cfg.data_dir, deployment, INPUT_PROOF, LAG).unwrap());
    watcher.chain.stored.insert(seq, record(1));
    poll(&mut watcher, &observed).await;
    assert_eq!(watcher.stored_final.get(&(seq, root)), Some(&4), "read at a poll whose finalized block is 4");
    assert!(watcher.reread.contains(&(seq, root)), "block 5 is not final there, so the record is read again");

    // Once block 5 is final, the record read at that poll replaces it, and no more is asked.
    watcher.chain.stored.insert(seq, record(2));
    observed.finalized = Some(block(20));
    poll(&mut watcher, &observed).await;
    assert_eq!((watcher.stored[&(seq, root)].stamp, watcher.stored_final.get(&(seq, root))), (2, Some(&20)));
    assert!(!watcher.reread.contains(&(seq, root)), "a record read final is judged on, and read no more");
}

/// A record read before its posting's block was final, showing that the vault holds no checkpoint at the seq, does not
/// end the input judgment once the block is final. The posting replacing it is read and judged.
#[tokio::test]
async fn a_record_of_no_checkpoint_read_before_its_block_was_final_does_not_end_the_judgment() {
    skipped_then_replaced("nothing", |_| StoredCheckpoint::absent()).await;
}

/// A record read before its posting's block was final, holding an inputs digest other than the copy's, does not end
/// the input judgment once the block is final. The posting replacing it is read and judged.
#[tokio::test]
async fn a_record_of_another_digest_read_before_its_block_was_final_does_not_end_the_judgment() {
    skipped_then_replaced("digest", |record| StoredCheckpoint { inputs: B256::repeat_byte(0x77), ..record }).await;
}

/// Runs a posting that the input judgment skips on a record read before the posting's block was final, then replaced.
///
/// The posting's root is one the copy does not hold, so the root's verdict keeps the record and nothing else asks for
/// it again. The first record, which `skipped` makes from the replacement's, is read while block 5 is not final. A
/// reorganisation then replaces the posting with one at the same seq and root that holds the copy's inputs digest and a
/// timestamp a second past the allowed lag. The block becomes final, and the input judgment runs once before the record
/// is read again. The judgment must then read the replacement and find it stale.
async fn skipped_then_replaced(name: &str, skipped: impl Fn(StoredCheckpoint) -> StoredCheckpoint) {
    let operator = scratch_dir(&format!("watch-inputs-skipped-{name}-operator"));
    let dir = scratch_dir(&format!("watch-inputs-skipped-{name}-data"));
    ticks(&operator, 24).await;
    let (seq, _) = checkpoints(&operator)[0];
    let digest = open(&operator).replica().inputs_at(seq).expect("the digest at the checkpoint entry");
    let root = B256::repeat_byte(0x55);
    let emitted = 6_000;
    // The vault's contract counts one event, emitted at that time.
    let shown = Shown { count: 1, times: [(1, emitted)].into(), ..Shown::default() };
    let replacement = StoredCheckpoint {
        root,
        inputs: digest,
        signer: Address::from(signer().0),
        epoch: 1,
        stamp: (emitted + LAG + 1) * 1_000 + 999,
        ..StoredCheckpoint::absent()
    };
    let mut observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: None,
        head: None,
        finalized: Some(block(4)),
    };
    let cfg = config(&dir);
    let (_guard, _alerts, _resolved) = capture_alerts_and_resolutions();
    let scripted = Scripted { observed, verdict: None, asked: Default::default(), events: vec![posted(seq, root, 5)] };
    let mut watcher =
        watcher(&cfg, &operator, Counting { inner: scripted, stored: BTreeMap::new(), shown: Some(shown) }, 0);
    let deployment = (DOMAIN.chain_id, Address::from(DOMAIN.vault.0));
    watcher.inputs = Some(Inputs::open(&cfg.data_dir, deployment, INPUT_PROOF, LAG).unwrap());
    let faults = |watcher: &crate::watch::Watcher<'_, Counting>| watcher.inputs.as_ref().unwrap().faults();

    // Block 5 is not final at 4, and the record read then is skipped.
    watcher.chain.stored.insert(seq, skipped(replacement.clone()));
    poll(&mut watcher, &observed).await;
    assert_eq!(watcher.stored_final.get(&(seq, root)), Some(&4), "read at a poll whose finalized block is 4");
    assert!(faults(&watcher).is_empty());

    // A reorganisation replaces the posting, and block 5 becomes final. A judgment before the record is read again,
    // such as one at a poll whose read of it failed, sees only the record read while the block was not final, which
    // must not end the judgment.
    watcher.chain.stored.insert(seq, replacement);
    observed.finalized = Some(block(20));
    watcher.judge_inputs(&observed).await.unwrap();
    for _ in 0..2 {
        poll(&mut watcher, &observed).await;
    }
    let found = faults(&watcher);
    assert_eq!(found.len(), 1, "the replacement is read and judged: {found:?}");
    assert_eq!((found[0].kind(), found[0].checkpoint.stamp), (Kind::Stale, (emitted + LAG + 1) * 1_000 + 999));
}
