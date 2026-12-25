use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use engine_core::types::AccountId;

use super::*;
use crate::checkpoints::{VaultState, View};
use crate::log::{Checkpoint, CheckpointDomain};
use crate::test_support::{Alert, capture_alerts, capture_alerts_and_resolutions};

#[tokio::test]
async fn only_a_strike_that_retired_this_nodes_key_freezes_the_api() {
    // A strike of this node's earlier epoch that retired no signer.
    let older = strike(3, SIGNER, None, 0x0a, 100);
    // A strike that retired the previous signer, as the node the next signer runs reads it at its start.
    let previous = strike(4, AccountId([2; 20]), Some(AccountId([2; 20])), 0x0b, 110);
    // A strike of an earlier epoch under another key whose refused checkpoints this node's history ran through.
    let ours = strike(5, AccountId([3; 20]), Some(SIGNER), 0x0c, 150);
    let poster = poster(
        vec![
            Ok(Strikes { found: vec![older], next: 120 }),
            Ok(Strikes { found: vec![previous], next: 140 }),
            Ok(Strikes { found: vec![ours], next: 160 }),
        ],
        Vec::new(),
    );
    let mut watch = StrikeWatch::default();
    poster.watch_strikes(&mut watch).await;
    assert!(!poster.struck.is_set(), "a strike that retired no signer leaves the API open");
    poster.watch_strikes(&mut watch).await;
    assert!(!poster.struck.is_set(), "a strike that retired another key leaves the API open");
    poster.watch_strikes(&mut watch).await;
    assert!(poster.struck.is_set(), "the strike that retired this node's signer stops client requests");
    assert_eq!(
        *poster.chain.asked.lock().unwrap(),
        vec![None, Some(0), Some(0)],
        "each read starts the overlap before where the last ended"
    );
}

/// Each read starts `OVERLAP_BLOCKS` before where the last ended, so a strike a reorganisation or a lagging provider
/// hid from one read is found by the next, and a strike read again pages nothing more.
#[tokio::test]
async fn a_read_again_over_the_overlap_finds_a_hidden_strike_and_pages_each_once() {
    let (_guard, mut alerts) = capture_alerts();
    let first = strike(5, AccountId([3; 20]), None, 0x0a, 9_000);
    let hidden = strike(5, AccountId([3; 20]), Some(SIGNER), 0x0b, 9_990);
    let poster = poster(
        vec![
            Ok(Strikes { found: vec![first.clone()], next: 10_000 }),
            Ok(Strikes { found: vec![first, hidden], next: 12_000 }),
        ],
        Vec::new(),
    );
    let mut watch = StrikeWatch::default();
    poster.watch_strikes(&mut watch).await;
    poster.watch_strikes(&mut watch).await;
    assert_eq!(*poster.chain.asked.lock().unwrap(), vec![None, Some(10_000 - OVERLAP_BLOCKS)]);
    assert!(poster.struck.is_set(), "the strike the first read missed");
    let paged = drain(&mut alerts);
    assert_eq!(paged.len(), 2, "each strike once: {paged:?}");
    assert!(paged.iter().all(|alert| alert["alert"] == "checkpoint_struck" && alert["epoch"] == "5"), "{paged:?}");
    assert!(paged[1]["message"].contains("refused 2 checkpoint(s) from seq 40"), "{paged:?}");
    assert!(paged[1]["message"].contains(&format!("{}", B256::repeat_byte(0x0b))), "the transaction: {paged:?}");
}

/// A further proof of an epoch already paged that refused and retired nothing is logged, not paged.
#[tokio::test]
async fn a_further_proof_that_changes_nothing_pages_nothing() {
    let (_guard, mut alerts) = capture_alerts();
    let paged = strike(5, AccountId([3; 20]), None, 0x0a, 100);
    let again = Strike { refused: 0, transaction: B256::repeat_byte(0x0b), at: (101, 0), ..paged.clone() };
    let other_epoch = Strike { epoch: 6, transaction: B256::repeat_byte(0x0c), at: (102, 0), ..again.clone() };
    let poster = poster(vec![Ok(Strikes { found: vec![paged, again, other_epoch], next: 200 })], Vec::new());
    poster.watch_strikes(&mut StrikeWatch::default()).await;
    let epochs: Vec<_> = drain(&mut alerts).into_iter().map(|alert| alert["epoch"].clone()).collect();
    assert_eq!(epochs, ["5", "6"], "the first of each epoch");
}

/// The vault's record of the signer a strike retired freezes the API though no read found the strike's log, but not
/// for another key, nor once this node's key is the vault's signer again.
#[tokio::test]
async fn the_vaults_record_of_a_retired_signer_freezes_the_api_without_the_log() {
    let none = || Ok(Strikes { found: Vec::new(), next: 0 });
    let retired = |signer, current| Ok(Some(Retired { epoch: 4, signer, current }));
    for (case, answer, frozen) in [
        ("another key retired", retired(AccountId([2; 20]), AccountId([0; 20])), false),
        ("this key installed again", retired(SIGNER, SIGNER), false),
        ("no strike retired a signer", Ok(None), false),
        ("this key retired, no signer installed", retired(SIGNER, AccountId([0; 20])), true),
        ("this key retired, the next promoted", retired(SIGNER, AccountId([9; 20])), true),
    ] {
        let (_guard, mut alerts) = capture_alerts();
        let poster = poster(vec![none()], vec![answer]);
        poster.watch_strikes(&mut StrikeWatch::default()).await;
        assert_eq!(poster.struck.is_set(), frozen, "{case}");
        assert_eq!(drain(&mut alerts).len(), usize::from(frozen), "{case}: paged once when it freezes");
    }
}

#[tokio::test]
async fn a_failed_read_is_tried_again_from_the_same_block() {
    let poster = poster(
        vec![Err(anyhow::anyhow!("RPC unavailable")), Ok(Strikes { found: Vec::new(), next: 9 })],
        vec![Err(anyhow::anyhow!("RPC unavailable"))],
    );
    let mut watch = StrikeWatch { cursor: Some(5_000), ..StrikeWatch::default() };
    poster.watch_strikes(&mut watch).await;
    assert_eq!(watch.cursor, Some(5_000));
    poster.watch_strikes(&mut watch).await;
    assert_eq!(watch.cursor, Some(9));
    let from = 5_000 - OVERLAP_BLOCKS;
    assert_eq!(*poster.chain.asked.lock().unwrap(), vec![Some(from), Some(from)]);
    assert!(!poster.struck.is_set());
}

/// A read that fails is tried again over half the blocks, down to `MIN_SPAN_BLOCKS`, and each read that succeeds
/// widens the next again.
#[tokio::test]
async fn a_failed_read_is_tried_again_over_half_the_blocks_down_to_its_floor_and_widened_as_reads_succeed() {
    let refused = || Err(anyhow::anyhow!("query exceeds the provider's block range"));
    let mut answers: Vec<_> = (0..8).map(|_| refused()).collect();
    answers.extend((0..3).map(|i| Ok(Strikes { found: Vec::new(), next: 9 + i })));
    let poster = poster(answers, Vec::new());
    let mut watch = StrikeWatch::default();
    for _ in 0..11 {
        poster.watch_strikes(&mut watch).await;
    }
    let spans = poster.chain.spans.lock().unwrap().clone();
    assert_eq!(spans[..4], [SPAN_BLOCKS, SPAN_BLOCKS / 2, SPAN_BLOCKS / 4, SPAN_BLOCKS / 8]);
    assert_eq!(spans[6..], [MIN_SPAN_BLOCKS, MIN_SPAN_BLOCKS, MIN_SPAN_BLOCKS, 200, 400], "{spans:?}");
}

/// Against a provider that refuses a read wider than 2,000 blocks, each read narrower than twice the overlap starts
/// again only half its span back, so the reads move on and find a strike near the latest block.
#[tokio::test]
async fn reads_narrowed_below_twice_the_overlap_still_move_on_and_find_the_strike() {
    let ours = strike(5, SIGNER, Some(SIGNER), 0x0a, 19_500);
    let poster = poster_on(Ranged { limit: 2_000, latest: 20_000, strike: ours, asked: Default::default() });
    let mut watch = StrikeWatch::default();
    for _ in 0..200 {
        poster.watch_strikes(&mut watch).await;
        if poster.struck.is_set() {
            break;
        }
    }
    assert!(poster.struck.is_set(), "the strike was found");
    let asked = poster.chain.asked.lock().unwrap().clone();
    assert!(asked.iter().all(|(from, to)| to - from < 2_000), "every read within the provider's range");
    assert!(asked.windows(2).all(|pair| pair[1].0 >= pair[0].0), "every read starts at or past the one before");
}

/// A retirement of this node's key the vault's record paged is not paged again when its strike's log is read.
#[tokio::test]
async fn a_retirement_the_record_paged_is_not_paged_again_from_its_log() {
    let (_guard, mut alerts) = capture_alerts();
    let ours = strike(5, SIGNER, Some(SIGNER), 0x0a, 100);
    let poster = poster(
        vec![Err(anyhow::anyhow!("RPC unavailable")), Ok(Strikes { found: vec![ours], next: 120 })],
        vec![Ok(Some(Retired { epoch: 5, signer: SIGNER, current: AccountId([0; 20]) }))],
    );
    let mut watch = StrikeWatch::default();
    poster.watch_strikes(&mut watch).await;
    assert_eq!(drain(&mut alerts).len(), 1, "the record pages the retirement");
    poster.watch_strikes(&mut watch).await;
    assert!(drain(&mut alerts).is_empty(), "its log pages nothing more");
}

/// The checkpoint worker goes on from what a promoted member's wait for its promotion's finality read: a strike of the
/// previous signer the wait paged is not paged again by the worker's reads, which read on from the wait's cursor.
#[tokio::test]
async fn the_worker_goes_on_from_the_finality_waits_reads_and_pages_no_strike_twice() {
    let (_guard, mut alerts) = capture_alerts();
    // A chain at block 3,000: every read after the first starts the overlap back from block 3,001 and reads the strike
    // at block 2,500 again, the worker's first included.
    let previous = strike(5, AccountId([2; 20]), Some(AccountId([2; 20])), 0x0a, 2_500);
    let asked = std::sync::Arc::new(Mutex::new(Vec::new()));
    let chain = Ranged { limit: SPAN_BLOCKS, latest: 3_000, strike: previous, asked: asked.clone() };
    let poster = poster_on(Finalizing { chain, reads: Mutex::new(0) });
    let watch = tokio::time::timeout(Duration::from_secs(5), poster.await_final_watching_strikes(SIGNER))
        .await
        .expect("the promotion becomes final");
    assert!(!poster.struck.is_set(), "a strike of another key leaves the API open");
    assert_eq!(drain(&mut alerts).len(), 1, "the wait pages the strike");
    let read_by_the_wait = asked.lock().unwrap().len();
    let (work, rx) = tokio::sync::mpsc::channel(1);
    let (tx, _requests) = tokio::sync::mpsc::channel(1);
    let run = poster.run_after_strikes(rx, tx, Vec::new(), Default::default(), Default::default(), watch);
    let worker = tokio::spawn(run);
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(work);
    let _ = tokio::time::timeout(Duration::from_secs(5), worker).await;
    assert!(drain(&mut alerts).is_empty(), "the worker pages the strike no more");
    let asked = asked.lock().unwrap().clone();
    assert!(asked.len() > read_by_the_wait, "the worker read the strikes: {asked:?}");
    assert_eq!(asked[read_by_the_wait], (3_001 - OVERLAP_BLOCKS, 3_000), "from the wait's cursor, the overlap back");
}

/// Reads failing `UNREAD_WARN_AFTER` times in a row raise Warning `checkpoint_strikes_unread` once, and the next read
/// that succeeds resolves it.
#[tokio::test]
async fn reads_failing_in_a_row_warn_once_and_the_next_that_succeeds_resolves_it() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let failing = usize::try_from(UNREAD_WARN_AFTER).unwrap() + 3;
    let mut answers: Vec<_> = (0..failing).map(|_| Err(anyhow::anyhow!("RPC unavailable"))).collect();
    answers.push(Ok(Strikes { found: Vec::new(), next: 9 }));
    let poster = poster(answers, Vec::new());
    let mut watch = StrikeWatch::default();
    for read in 1..=failing {
        poster.watch_strikes(&mut watch).await;
        let raised = drain(&mut alerts);
        match read == usize::try_from(UNREAD_WARN_AFTER).unwrap() {
            true => assert!(raised.len() == 1 && raised[0]["alert"] == "checkpoint_strikes_unread", "{raised:?}"),
            false => assert!(raised.is_empty(), "read {read}: {raised:?}"),
        }
    }
    drain(&mut resolved);
    poster.watch_strikes(&mut watch).await;
    let ended = drain(&mut resolved);
    assert!(ended.iter().any(|line| line["alert_resolved"] == "checkpoint_strikes_unread"), "{ended:?}");
}

/// A strike the wait for the promotion's finality paged is not paged again by the worker's first read, which reads it
/// again over the overlap: the wait hands what it read to the worker.
#[tokio::test]
async fn a_strike_the_finality_wait_paged_is_not_paged_again_by_the_worker() {
    let (_guard, mut alerts) = capture_alerts();
    let ours = strike(5, SIGNER, Some(SIGNER), 0x0a, 100);
    let poster = poster(
        vec![Ok(Strikes { found: vec![ours.clone()], next: 120 }), Ok(Strikes { found: vec![ours], next: 140 })],
        Vec::new(),
    );
    let mut watch = tokio::time::timeout(Duration::from_secs(5), poster.await_final_watching_strikes(SIGNER))
        .await
        .expect("the strike ends the wait");
    assert_eq!(drain(&mut alerts).len(), 1, "the wait pages the strike");
    poster.watch_strikes(&mut watch).await;
    assert_eq!(*poster.chain.asked.lock().unwrap(), [None, Some(0)], "the worker reads on from the wait's cursor");
    assert!(drain(&mut alerts).is_empty(), "the worker reads the strike again and pages nothing");
}

// ── Helpers ──

/// The key the tests' node holds.
const SIGNER: AccountId = AccountId([1; 20]);

/// A chain that answers each read of strikes, and of the vault's retired signer, with the next of its answers, and
/// the latter with none once they run out.
struct Strikers {
    answers: Mutex<VecDeque<anyhow::Result<Strikes>>>,
    retired: Mutex<VecDeque<anyhow::Result<Option<Retired>>>>,
    asked: Mutex<Vec<Option<u64>>>,
    spans: Mutex<Vec<u64>>,
}

impl CheckpointChain for Strikers {
    async fn state(&self, _: View) -> anyhow::Result<VaultState> {
        anyhow::bail!("the strike tests read no vault state")
    }
    async fn post(&self, _: &Checkpoint) -> anyhow::Result<()> {
        anyhow::bail!("the strike tests post nothing")
    }
    async fn strikes(&self, from: Option<u64>, span: u64) -> anyhow::Result<Strikes> {
        self.asked.lock().unwrap().push(from);
        self.spans.lock().unwrap().push(span);
        self.answers.lock().unwrap().pop_front().expect("an answer for each read")
    }
    async fn retired(&self) -> anyhow::Result<Option<Retired>> {
        self.retired.lock().unwrap().pop_front().unwrap_or(Ok(None))
    }
}

/// A chain whose provider refuses a read wider than `limit` blocks, at `latest`, recording one strike.
struct Ranged {
    limit: u64,
    latest: u64,
    strike: Strike,
    asked: std::sync::Arc<Mutex<Vec<(u64, u64)>>>,
}

impl CheckpointChain for Ranged {
    async fn state(&self, _: View) -> anyhow::Result<VaultState> {
        anyhow::bail!("this chain reads no vault state")
    }
    async fn post(&self, _: &Checkpoint) -> anyhow::Result<()> {
        anyhow::bail!("this chain posts nothing")
    }
    async fn strikes(&self, from: Option<u64>, span: u64) -> anyhow::Result<Strikes> {
        anyhow::ensure!(span <= self.limit, "query exceeds the provider's block range");
        let from = from.unwrap_or(self.latest.saturating_sub(LOOKBACK_BLOCKS));
        let to = self.latest.min(from + span - 1);
        self.asked.lock().unwrap().push((from, to));
        let found = (from..=to).contains(&self.strike.at.0).then(|| self.strike.clone()).into_iter().collect();
        Ok(Strikes { found, next: to + 1 })
    }
}

/// `chain`, whose finalized view names this node's key from its fourth read on.
struct Finalizing {
    chain: Ranged,
    reads: Mutex<u32>,
}

impl CheckpointChain for Finalizing {
    async fn state(&self, _: View) -> anyhow::Result<VaultState> {
        let mut reads = self.reads.lock().unwrap();
        *reads += 1;
        let signer = if *reads > 3 { SIGNER } else { AccountId([2; 20]) };
        let zero = engine_core::Fixed::ZERO;
        let (deposits, checkpoint) = (0, None);
        Ok(VaultState {
            height: 1,
            signer,
            checkpoint,
            balance: zero,
            deposits,
            deposited: zero,
            distributions_paid: zero,
        })
    }
    async fn post(&self, _: &Checkpoint) -> anyhow::Result<()> {
        anyhow::bail!("this chain posts nothing")
    }
    async fn strikes(&self, from: Option<u64>, span: u64) -> anyhow::Result<Strikes> {
        self.chain.strikes(from, span).await
    }
}

fn poster(answers: Vec<anyhow::Result<Strikes>>, retired: Vec<anyhow::Result<Option<Retired>>>) -> Poster<Strikers> {
    poster_on(Strikers {
        answers: Mutex::new(answers.into()),
        retired: Mutex::new(retired.into()),
        asked: Mutex::new(Vec::new()),
        spans: Mutex::new(Vec::new()),
    })
}

fn poster_on<C: CheckpointChain>(chain: C) -> Poster<C> {
    Poster {
        chain,
        registry: None,
        domain: CheckpointDomain { chain_id: 31337, vault: AccountId([7; 20]) },
        signer: SIGNER,
        retry: Duration::from_millis(1),
        pending_deposits_critical_after: Duration::from_secs(1),
        post_withheld: Default::default(),
        episodes: Default::default(),
        relayer_gas: None,
        struck: Default::default(),
    }
}

fn strike(epoch: u64, signer: AccountId, retired: Option<AccountId>, transaction: u8, block: u64) -> Strike {
    Strike {
        epoch,
        signer,
        first_seq: 40,
        refused: 2,
        latest: Some(30),
        retired,
        transaction: B256::repeat_byte(transaction),
        at: (block, 0),
    }
}

/// The alerts captured so far.
fn drain(alerts: &mut tokio::sync::mpsc::UnboundedReceiver<Alert>) -> Vec<Alert> {
    std::iter::from_fn(|| alerts.try_recv().ok()).collect()
}

/// A promoted node whose key a strike retires before its promotion is final freezes its API and ends its wait for the
/// finality the vault will never show, though its finalized view never names the key.
#[tokio::test]
async fn a_strike_before_the_promotion_is_final_freezes_and_ends_the_wait() {
    let ours = strike(5, SIGNER, Some(SIGNER), 0x0a, 100);
    let poster = poster(
        vec![Ok(Strikes { found: Vec::new(), next: 50 }), Ok(Strikes { found: vec![ours], next: 120 })],
        Vec::new(),
    );
    let _ = tokio::time::timeout(Duration::from_secs(5), poster.await_final_watching_strikes(SIGNER))
        .await
        .expect("the strike ends the wait");
    assert!(poster.struck.is_set());
}
