//! What the watcher's dispute part reads and sends: the custody quorum's reads at the poll's agreed block, and the
//! dispute account's transactions at the nonce voted there.

use alloy::primitives::{Address, B256, Bytes};
use alloy::rpc::types::{Filter, Log};
use alloy::sol_types::SolCall;
use anyhow::Context;

use super::LAND_WAIT;
use crate::custody::{BlockRef, WatchReader};
use crate::dispute::chain::{Due, Reads, Sends};
use crate::watch::Watcher;
use crate::watch::availability::Account;
use crate::watch::availability::chain::AvailabilityChain;
use crate::watch::judge::Open;

/// The custody quorum's reads at one agreed block.
pub(crate) struct Pinned<'a> {
    pub(super) reader: &'a WatchReader,
    pub(super) at: BlockRef,
    pub(super) time: u64,
}

impl Reads for Pinned<'_> {
    fn time(&self) -> u64 {
        self.time
    }

    fn number(&self) -> u64 {
        self.at.number
    }

    async fn view<C: SolCall + Send>(&self, to: Address, call: C) -> anyhow::Result<C::Return> {
        let data = Bytes::from(call.abi_encode());
        let out: Bytes = AvailabilityChain::view(self.reader, self.at, "replay_dispute", to, data).await?;
        C::abi_decode_returns(&out).context("decoding a replay dispute read")
    }
}

/// The watcher's account, sending through every custody provider at the nonce voted at the agreed block.
pub(crate) struct Signed<'a> {
    pub(super) reader: &'a WatchReader,
    pub(super) account: &'a Account,
    pub(super) at: BlockRef,
    /// The transactions this poll sent that a provider took, past the nonce voted at `at`: each uses its nonce, landed,
    /// reverted or still waited for.
    pub(super) sent: std::sync::atomic::AtomicU64,
}

impl Sends for Signed<'_> {
    fn sender(&self) -> Address {
        self.account.address
    }

    /// The watcher sends one move at a time, each as its poll reaches it, so a deadline orders nothing here.
    async fn send(&self, to: Address, data: Vec<u8>, _: Due) -> anyhow::Result<u64> {
        use crate::watch::availability::{Failed, call_counted};
        use std::sync::atomic::Ordering;
        let earlier = (self.at, self.sent.load(Ordering::Relaxed));
        let called = call_counted(self.account, self.reader, earlier, to, Bytes::from(data), LAND_WAIT).await;
        if !matches!(called, Err(Failed::Unsent(_))) {
            self.sent.fetch_add(1, Ordering::Relaxed);
        }
        called.map_err(Failed::into_error)
    }

    async fn logs(&self, filter: Filter) -> anyhow::Result<Vec<Log>> {
        self.reader.logs(&filter).await
    }
}

impl Watcher<'_, WatchReader> {
    /// Hands the watcher's disputes this poll: the postings the judge finds differ, which their task plays over the copy.
    /// A poll whose observation of the chain failed takes back the last one handed.
    /// Error cases:
    /// - the disputes' task has stopped, as after a panic, which stops the watcher
    pub(in crate::watch) fn dispute(&mut self) -> anyhow::Result<()> {
        let Some(disputes) = self.disputes.as_ref() else { return Ok(()) };
        // Checked at every poll, a read of the chain or not, so a stopped task stops the watcher during an outage too.
        disputes.running()?;
        // A failed observation takes back the poll last handed, whose block and time no longer stand.
        let Some(observed) = self.observed else {
            disputes.withdraw();
            return Ok(());
        };
        let differs: Vec<(u64, B256)> = self
            .open
            .iter()
            .filter_map(|open| match *open {
                Open::Differs(crate::watch::check::Judged::Checkpoint(seq, root)) => Some((seq, root)),
                _ => None,
            })
            .collect();
        let copy = self.following.follower().map(|follower| follower.log_source().0);
        disputes.hand(crate::watch::dispute::Poll { observed, differs, copy })
    }
}
