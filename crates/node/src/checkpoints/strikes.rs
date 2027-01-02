//! Strikes the vault's checkpoint store records (`CheckpointStore.strike`): a dispute contract proved that a signer
//! epoch's key signed what the log does not support, and the vault refused that epoch's checkpoints inside their
//! challenge window with every one after them. The checkpoint worker reads each strike as its transaction lands, at
//! the latest block, each read starting `OVERLAP_BLOCKS` before where the last ended so a strike a reorganisation or a
//! lagging provider hid from it is read on the next, and pages Critical `checkpoint_struck` naming the epoch, the
//! first checkpoint refused and the transaction, once for each epoch and again for a strike that refused or retired
//! anything. A strike that names a retired signer paused the vault: when that is this node's key, from then the API
//! admits no client request (`limits::StrikeFreeze`), as the next signer resumes from the vault's checkpoint before
//! it and drops what this node sequences since. A node the next signer runs, which reads the same strike as it
//! starts, keeps admitting them. Every read also asks the vault which signer a strike last retired
//! (`Vault.struckEpoch`), or whether a strike struck the epoch in force after the guardian retired its signer
//! (`CheckpointStore.epochStruck`), so a strike whose log no read found still freezes the API, paged once whichever
//! finds it first. No checkpoint of this node can post once its key is retired. However the freeze starts, the
//! checkpoint worker therefore drops its queued checkpoints at each tick and posts none (`Poster::run_after_strikes`).
//! No checkpoint conflict can then stop the frozen node.
//!
//! A read that fails is tried again over half the blocks, down to `MIN_SPAN_BLOCKS`, each starting
//! again at most half its span back, and widened again as reads succeed; reads failing `UNREAD_WARN_AFTER` times in a
//! row raise Warning
//! `checkpoint_strikes_unread` until one succeeds. A promoted member's wait for its promotion's finality reads them
//! too, and hands what it read to the worker, so a strike pages once.

use std::collections::BTreeSet;

use engine_core::eip712::B256;
use engine_core::types::AccountId;
use tracing::{debug, error, info, warn};

use crate::checkpoints::{CheckpointChain, Poster};

/// How many blocks before the latest the first read looks back for a strike, so one that landed while the node
/// was starting is read: about an hour of Arbitrum's blocks.
pub(crate) const LOOKBACK_BLOCKS: u64 = 15_000;
/// The most blocks one read covers, under the providers' usual bound on a log query.
pub(crate) const SPAN_BLOCKS: u64 = 5_000;
/// The fewest blocks a read covers once the provider has refused wider ones. A read starts again at most half its span
/// before where the last ended, so each read still moves on by half its span.
pub(crate) const MIN_SPAN_BLOCKS: u64 = 100;
/// How many reads in a row may fail before Warning `checkpoint_strikes_unread`: about a minute at the release
/// configs' two-second retry interval.
pub(crate) const UNREAD_WARN_AFTER: u32 = 30;
/// How many blocks before the last read's end each read starts again: about five minutes of Arbitrum's blocks, past
/// any reorganisation of its latest blocks or provider lag seen.
pub(crate) const OVERLAP_BLOCKS: u64 = 1_200;

/// A strike the vault's checkpoint store recorded (`CheckpointsStruck`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Strike {
    /// The signer epoch struck.
    pub epoch: u64,
    /// The epoch's signer.
    pub signer: AccountId,
    /// The first checkpoint the vault refused, with every one after it; meaningless when `refused` is zero.
    pub first_seq: u64,
    /// How many checkpoints the vault refused.
    pub refused: u64,
    /// The vault's latest checkpoint after the strike, none when it holds none.
    pub latest: Option<u64>,
    /// The signer in force the strike retired, pausing withdrawals and claims: the struck key, or the key whose history
    /// ran through a refused checkpoint; none when it left the signer in force.
    pub retired: Option<AccountId>,
    /// The transaction that carried the strike.
    pub transaction: B256,
    /// The block the strike's log is in, and its index there.
    pub at: (u64, u64),
}

/// The strikes one read found, in block order, and the block the next read starts from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Strikes {
    pub found: Vec<Strike>,
    pub next: u64,
}

/// The vault's record of a strike that took a signer out, at the latest block: the epoch in force when a strike struck
/// it (`CheckpointStore.epochStruck`), as after the guardian retired its signer, when the vault records no retirement;
/// else the signer a strike last retired (`Vault.struckEpoch`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Retired {
    /// The signer epoch struck, or whose signer a strike retired.
    pub epoch: u64,
    /// That epoch's signer.
    pub signer: AccountId,
    /// The vault's signer now, zero while none is installed.
    pub current: AccountId,
}

/// What the checkpoint worker keeps between its reads of the strikes, handed to it by a promoted member's wait for its
/// promotion's finality.
#[derive(Debug)]
pub(crate) struct StrikeWatch {
    /// The block the last read ended before; none before the first.
    cursor: Option<u64>,
    /// The strikes paged within the overlap, by transaction and position, so a read again pages none twice.
    seen: BTreeSet<(B256, u64, u64)>,
    /// The epochs paged since the process started.
    epochs: BTreeSet<u64>,
    /// How many blocks a read covers: `SPAN_BLOCKS`, halved for each read that failed, down to `MIN_SPAN_BLOCKS`, and
    /// doubled again for each that succeeds, so a passing failure narrows the reads and their overlap only briefly.
    span: u64,
    /// How many reads in a row have failed.
    failed: u32,
    /// Whether this process paged a strike's retirement of its key, from the log or the vault's record, so finding the
    /// same retirement the other way pages nothing more.
    retirement_paged: bool,
}

impl Default for StrikeWatch {
    fn default() -> Self {
        let (seen, epochs) = (BTreeSet::new(), BTreeSet::new());
        Self { cursor: None, seen, epochs, span: SPAN_BLOCKS, failed: 0, retirement_paged: false }
    }
}

impl<R: CheckpointChain> Poster<R> {
    /// Waits until the vault's finalized view names `signer`, as a promoted member's checkpoints wait for their
    /// promotion's finality (`setup::await_signer_final`), reading the strikes meanwhile: one that retires `signer`
    /// before its promotion is final pages and freezes the API as it would after, and ends the wait, since the vault
    /// then never names the key again. Returns what it read, for the worker to go on from.
    pub(crate) async fn await_final_watching_strikes(&self, signer: AccountId) -> StrikeWatch {
        let mut watch = StrikeWatch::default();
        let watching = async {
            loop {
                self.watch_strikes(&mut watch).await;
                if self.struck.is_set() {
                    return;
                }
                tokio::time::sleep(self.retry).await;
            }
        };
        tokio::select! {
            () = crate::checkpoints::setup::await_signer_final(&self.chain, signer, self.retry) => {
                info!("the promotion is final: checkpoints resume");
            }
            () = watching => {
                info!("a strike retired this node's key before its promotion was final: the worker posts nothing");
            }
        }
        watch
    }

    /// Reads the strikes recorded from `OVERLAP_BLOCKS`, or half the span when that is less, before where the last read
    /// ended, or from `LOOKBACK_BLOCKS`
    /// before the latest block on the first read, pages each not paged yet, and freezes the API on one that retired
    /// this node's key, or once the vault records that a strike did. A read that fails is tried at the next tick, from
    /// the same block over half the blocks, and reads failing `UNREAD_WARN_AFTER` times in a row raise Warning
    /// `checkpoint_strikes_unread`, resolved by the next that succeeds.
    pub(super) async fn watch_strikes(&self, watch: &mut StrikeWatch) {
        let overlap = OVERLAP_BLOCKS.min(watch.span / 2);
        let from = watch.cursor.map(|cursor| cursor.saturating_sub(overlap));
        let mut failure = None;
        match self.chain.strikes(from, watch.span).await {
            Ok(strikes) => {
                watch.cursor = Some(strikes.next);
                watch.span = watch.span.saturating_mul(2).min(SPAN_BLOCKS);
                for strike in &strikes.found {
                    if watch.seen.insert((strike.transaction, strike.at.0, strike.at.1)) {
                        let first = watch.epochs.insert(strike.epoch);
                        let ours = strike.retired == Some(self.signer);
                        self.report_strike(strike, first, !(ours && watch.retirement_paged));
                        watch.retirement_paged |= ours;
                    }
                }
                let floor = strikes.next.saturating_sub(2 * OVERLAP_BLOCKS);
                watch.seen.retain(|&(_, block, _)| block >= floor);
            }
            Err(e) => {
                watch.span = (watch.span / 2).max(MIN_SPAN_BLOCKS);
                debug!(error = %e, span = watch.span, "checkpoint strikes unread; retrying at the next tick");
                failure = Some(format!("{e:#}"));
            }
        }
        match self.chain.retired().await {
            Ok(Some(retired)) if retired.signer == self.signer && retired.current != self.signer => {
                if !self.struck.is_set() {
                    self.struck.freeze();
                    watch.retirement_paged = true;
                    error!(
                        alert = "checkpoint_struck",
                        epoch = retired.epoch,
                        "the vault records that a strike took this node's signer out in epoch {}, though no read \
                         found the strike's log: the node takes no client request, and trading resumes under the next \
                         signer from the vault's latest checkpoint",
                        retired.epoch
                    );
                }
            }
            Ok(_) => {}
            Err(e) => {
                debug!(error = %e, "the vault's struck epoch unread; retrying at the next tick");
                failure.get_or_insert_with(|| format!("{e:#}"));
            }
        }
        self.count_unread(watch, failure);
    }

    /// Counts a tick whose reads failed with `failure`, raising Warning `checkpoint_strikes_unread` at the
    /// `UNREAD_WARN_AFTER`th in a row, or ends the count and its episode at a tick whose reads succeeded.
    fn count_unread(&self, watch: &mut StrikeWatch, failure: Option<String>) {
        let Some(failure) = failure else {
            watch.failed = 0;
            if self.episodes.clear("checkpoint_strikes_unread") {
                info!(alert_resolved = "checkpoint_strikes_unread", "the vault's strikes read again");
            }
            return;
        };
        watch.failed = watch.failed.saturating_add(1);
        if watch.failed == UNREAD_WARN_AFTER {
            self.episodes.raise("checkpoint_strikes_unread");
            warn!(
                alert = "checkpoint_strikes_unread",
                "the last {UNREAD_WARN_AFTER} reads of the vault's strikes failed, the latest with: {failure}: a strike \
                 that retired this node's key goes unread, and the node keeps taking client requests, until a read \
                 succeeds; check the checkpoint endpoint"
            );
        }
    }

    /// Pages `strike`, which the reads find once, if it is the first of its epoch in this process (`first`) or refused
    /// or retired anything, unless `page` is false, as for a retirement of this node's key already paged, logs it
    /// otherwise, and freezes the API when it retired this node's key. The page's one field is the epoch, so repeated
    /// proofs of one epoch fall in one episode; the seq and the transaction are in its text.
    fn report_strike(&self, strike: &Strike, first: bool, page: bool) {
        let latest = strike.latest.map_or_else(|| "none".to_owned(), |seq| seq.to_string());
        let ours = strike.retired == Some(self.signer);
        if ours {
            self.struck.freeze();
        }
        let refusal = match strike.refused {
            0 => "refused no checkpoint".to_owned(),
            refused => format!("refused {refused} checkpoint(s) from seq {}", strike.first_seq),
        };
        let consequence = match (strike.retired, ours) {
            (Some(_), true) => {
                "retired this node's signer and paused withdrawals and claims: the node takes no client request, and \
                 trading resumes under the next signer from the vault's latest checkpoint"
            }
            (Some(_), false) => {
                "retired the signer in force, another key than this node's, and paused withdrawals and claims"
            }
            (None, _) => "left the signer in force",
        };
        let (epoch, transaction) = (strike.epoch, strike.transaction);
        if page && (first || strike.refused != 0 || strike.retired.is_some()) {
            error!(
                alert = "checkpoint_struck",
                epoch,
                "a dispute contract struck signer epoch {epoch} in transaction {transaction}: the vault {refusal}, its \
                 latest checkpoint is {latest}, and it {consequence}"
            );
        } else {
            info!(epoch, %transaction, "a proof of struck signer epoch {epoch} paged already or changed nothing");
        }
        if ours {
            info!(epoch, "client requests stopped: the vault retired this node's signer");
        }
    }
}

#[cfg(test)]
mod tests;
