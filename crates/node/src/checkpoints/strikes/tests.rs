use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use engine_core::types::AccountId;

use super::*;
use crate::checkpoints::{VaultState, View};
use crate::log::{Checkpoint, CheckpointDomain};
use crate::test_support::{Alert, capture_alerts};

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

// ── Helpers ──

/// The key the tests' node holds.
const SIGNER: AccountId = AccountId([1; 20]);

/// A chain that answers each read of strikes, and of the vault's retired signer, with the next of its answers, and
/// the latter with none once they run out.
struct Strikers {
    answers: Mutex<VecDeque<anyhow::Result<Strikes>>>,
    retired: Mutex<VecDeque<anyhow::Result<Option<Retired>>>>,
    asked: Mutex<Vec<Option<u64>>>,
}

impl CheckpointChain for Strikers {
    async fn state(&self, _: View) -> anyhow::Result<VaultState> {
        anyhow::bail!("the strike tests read no vault state")
    }
    async fn post(&self, _: &Checkpoint) -> anyhow::Result<()> {
        anyhow::bail!("the strike tests post nothing")
    }
    async fn strikes(&self, from: Option<u64>) -> anyhow::Result<Strikes> {
        self.asked.lock().unwrap().push(from);
        self.answers.lock().unwrap().pop_front().expect("an answer for each read")
    }
    async fn retired(&self) -> anyhow::Result<Option<Retired>> {
        self.retired.lock().unwrap().pop_front().unwrap_or(Ok(None))
    }
}

fn poster(answers: Vec<anyhow::Result<Strikes>>, retired: Vec<anyhow::Result<Option<Retired>>>) -> Poster<Strikers> {
    Poster {
        chain: Strikers {
            answers: Mutex::new(answers.into()),
            retired: Mutex::new(retired.into()),
            asked: Mutex::new(Vec::new()),
        },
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
    tokio::time::timeout(Duration::from_secs(5), poster.await_final_watching_strikes(SIGNER))
        .await
        .expect("the strike ends the wait");
    assert!(poster.struck.is_set());
}
