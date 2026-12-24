use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use engine_core::types::AccountId;

use super::*;
use crate::checkpoints::{VaultState, View};
use crate::log::{Checkpoint, CheckpointDomain};

#[tokio::test]
async fn only_a_strike_that_retired_this_nodes_key_freezes_the_api() {
    let older = strike(3, false, 0x0a, SIGNER);
    // A strike that retired the previous signer, as the node the next signer runs reads it at its start.
    let previous = strike(4, true, 0x0b, AccountId([2; 20]));
    let ours = strike(5, true, 0x0c, SIGNER);
    let poster = poster(vec![
        Ok(Strikes { found: vec![older], next: 120 }),
        Ok(Strikes { found: vec![previous], next: 140 }),
        Ok(Strikes { found: vec![ours], next: 160 }),
    ]);
    let mut cursor = None;
    poster.watch_strikes(&mut cursor).await;
    assert_eq!(cursor, Some(120));
    assert!(!poster.struck.is_set(), "a strike that retired no signer leaves the API open");
    poster.watch_strikes(&mut cursor).await;
    assert!(!poster.struck.is_set(), "a strike that retired another key leaves the API open");
    poster.watch_strikes(&mut cursor).await;
    assert!(poster.struck.is_set(), "the strike that retired this node's signer stops client requests");
    assert_eq!(cursor, Some(160));
    assert_eq!(
        *poster.chain.asked.lock().unwrap(),
        vec![None, Some(120), Some(140)],
        "each read starts where the last ended"
    );
}

#[tokio::test]
async fn a_failed_read_is_tried_again_from_the_same_block() {
    let poster = poster(vec![Err(anyhow::anyhow!("RPC unavailable")), Ok(Strikes { found: Vec::new(), next: 9 })]);
    let mut cursor = Some(5);
    poster.watch_strikes(&mut cursor).await;
    assert_eq!(cursor, Some(5));
    poster.watch_strikes(&mut cursor).await;
    assert_eq!(cursor, Some(9));
    assert_eq!(*poster.chain.asked.lock().unwrap(), vec![Some(5), Some(5)]);
    assert!(!poster.struck.is_set());
}

// ── Helpers ──

/// The key the tests' node holds.
const SIGNER: AccountId = AccountId([1; 20]);

/// A chain that answers each read of strikes with the next of its answers.
struct Strikers {
    answers: Mutex<VecDeque<anyhow::Result<Strikes>>>,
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
}

fn poster(answers: Vec<anyhow::Result<Strikes>>) -> Poster<Strikers> {
    Poster {
        chain: Strikers { answers: Mutex::new(answers.into()), asked: Mutex::new(Vec::new()) },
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

fn strike(epoch: u64, paused: bool, transaction: u8, signer: AccountId) -> Strike {
    Strike {
        epoch,
        signer,
        first_seq: 40,
        refused: 2,
        latest: Some(30),
        paused,
        transaction: engine_core::eip712::B256::repeat_byte(transaction),
    }
}
