//! The instant a poll's chain read returned is taken before the walk over the vault's history.
//!
//! The watcher reckons a posting's set time from that instant. A walk that takes minutes must not move the set time
//! later, so the instant is no later than the first read of the walk.

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use alloy::primitives::B256;
use engine_core::types::AccountId;
use engine_wire::PqPublicKey;

use super::poll::{Scripted, block, posted};
use super::prove::observed;
use crate::custody::{BlockRef, Observed, PostedCheckpoint};
use crate::watch::chain::{HeadVerdict, Scan, WatchChain};
use crate::watch::{read_chain, read_start};

/// A chain that records the instant of its first read of the vault's events, which takes `WALK` to answer.
struct Timed {
    inner: Scripted,
    first_walk_read: Mutex<Option<Instant>>,
}

/// How long each read of the vault's events takes, so that an instant taken after it is later than one taken before.
const WALK: Duration = Duration::from_millis(20);

impl Timed {
    fn new() -> Self {
        let events = vec![posted(7, B256::ZERO, 5)];
        let inner = Scripted { observed: observed(None), events, verdict: None, asked: Default::default() };
        Self { inner, first_walk_read: Mutex::new(None) }
    }

    fn first_walk_read(&self) -> Instant {
        self.first_walk_read.lock().unwrap().expect("the walk read the vault's events")
    }
}

impl WatchChain for Timed {
    async fn observe(&self) -> anyhow::Result<Observed> {
        self.inner.observe().await
    }

    async fn checkpoints(
        &self,
        from: u64,
        to: u64,
        agreed: BlockRef,
    ) -> anyhow::Result<(Vec<PostedCheckpoint>, BlockRef)> {
        self.first_walk_read.lock().unwrap().get_or_insert_with(Instant::now);
        tokio::time::sleep(WALK).await;
        self.inner.checkpoints(from, to, agreed).await
    }

    async fn header(&self, number: u64) -> anyhow::Result<BlockRef> {
        Ok(block(number))
    }

    async fn signers(&self, at: BlockRef, epoch: u64) -> anyhow::Result<BTreeSet<AccountId>> {
        self.inner.signers(at, epoch).await
    }

    async fn stored(&self, at: BlockRef, seq: u64) -> anyhow::Result<crate::checkpoints::store::StoredCheckpoint> {
        self.inner.stored(at, seq).await
    }

    async fn head_verdict(
        &self,
        at: BlockRef,
        head: (u64, (u64, B256)),
        key: Option<&PqPublicKey>,
    ) -> anyhow::Result<HeadVerdict> {
        self.inner.head_verdict(at, head, key).await
    }
}

#[tokio::test]
async fn the_start_takes_its_read_instant_before_the_walk_over_the_vaults_history() {
    let chain = Timed::new();
    let mut scan = Scan::after(0);
    let ((_, read_at), _) = read_start(&chain, &mut scan, 10).await.unwrap();
    assert!(read_at <= chain.first_walk_read(), "the instant is no later than the walk's first read");
}

#[tokio::test]
async fn a_poll_takes_its_read_instant_before_the_walk_over_the_vaults_history() {
    let chain = Timed::new();
    let mut scan = Scan::after(0);
    let (_, read_at) = read_chain(&chain, &mut scan, 10).await.unwrap();
    assert!(read_at <= chain.first_walk_read(), "the instant is no later than the walk's first read");
}
