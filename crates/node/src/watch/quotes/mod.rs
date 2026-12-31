//! This module checks every venue quote that the trading server logged, when the watcher's config has a `[quotes]`
//! section.
//!
//! The trading server logs each venue quote it takes in a `Prices` command. The watcher checks each such quote against
//! what the venue showed around the quote's time. A quote that fails both of the checks below is false. The watcher
//! pages a false quote and, with a challenger, challenges it on the `PriceVote` contract.
//!
//! # How the check works
//!
//! 1. The watcher opens the trading server's venue connections itself. It records each source's books by venue time
//!    (`recorder`, `record`).
//! 2. The watcher reads each `Prices` command that its checked copy of the log holds (`tail`). Each quote waits until
//!    its window has closed (`waiting`).
//! 3. The first check compares the quote with the watcher's own record of the source within the quote's window
//!    (`check`). The `PriceVote` contract's current rule set sets the window, and the tolerance for the market's asset
//!    class. A quote that this check finds outside its tolerance is a suspect (`checker::suspects`).
//! 4. The second check compares a suspect with the venue's published history, read in the same way as `engine vote`
//!    reads it, once that history is published (`checker::history`).
//! 5. A suspect that both checks find outside is false. The watcher pages it (`alerts`). With `[quotes.challenger]`,
//!    the watcher also challenges it (`challenge`). The challenge names a checkpoint that the watcher's judge found to
//!    match its copy (`judged`).
//!
//! The checker advances each suspect by one step at every poll until the suspect settles (`checker`). A quote of a
//! source that the watcher does not record is reported as unchecked (`unchecked`).
//!
//! This module checks only the quotes. The watcher's judge (`watch::judge`) checks the posted checkpoints against the
//! copy.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use alloy::primitives::{Address, B256};
use anyhow::Context;
use engine_core::types::Millis;
use tracing::info;

use crate::clock::Clock;
use crate::config::VenuesSection;
use crate::custody::BlockRef;
use crate::metrics::WatchQuoteMetrics;
use crate::vote::chain::VoteChain;
use crate::vote::sources::Sources;
use crate::watch::WatchConfig;

mod alerts;
mod challenge;
mod check;
mod checker;
use crate::watch::quotes::checker::{Checker, Parts};
mod config;
pub use crate::watch::quotes::config::QuotesSection;
mod judged;
use crate::watch::quotes::judged::Judged;
mod nonces;
pub(crate) use crate::watch::quotes::judged::Judgment;
use crate::watch::quotes::nonces::Nonces;
mod record;
pub(crate) use crate::watch::quotes::record::{Record, SeriesKey};
mod recorder;
pub(crate) use crate::watch::quotes::recorder::Recorder;
pub(in crate::watch) mod state;
use crate::watch::quotes::state::KeptFile;
mod tail;
mod unchecked;
mod waiting;

/// The most bytes of the copy that one poll reads, 64 MiB.
const READ_BUDGET: u64 = 64 << 20;

/// The quote check. It holds the connections that fill its record, and the checker, which reads the copy.
pub(crate) struct Watch {
    recorder: Recorder,
    checker: Checker,
}

/// The quote check's part of the watcher. It holds the check, when `[quotes]` is set, and the checkpoints that the
/// judge found. The judge's poll saves those checkpoints before its own progress.
#[derive(Default)]
pub(crate) struct Part {
    pub(crate) watch: Option<Watch>,
    judged: Option<Judged>,
}

impl Part {
    /// Returns the part of `watch`, with the checkpoints stored in the data directory `dir`. Without `[quotes]`,
    /// `watch` is `None` and the part stores no checkpoints.
    /// Error cases:
    /// - The checkpoints' file cannot be read or does not parse.
    pub(crate) fn of(watch: Option<Watch>, dir: &Path) -> anyhow::Result<Self> {
        let judged = watch.as_ref().map(|_| Judged::open(dir)).transpose()?;
        Ok(Self { watch, judged })
    }

    /// Records what the judge found of `posting`, given as its seq and root, at a poll whose agreed block's time is
    /// `time`. Does nothing without `[quotes]`.
    pub(crate) fn judged(&mut self, posting: (u64, B256), judgment: Judgment, time: u64) {
        if let Some(judged) = self.judged.as_mut() {
            judged.note(posting, judgment, time);
        }
    }

    /// Saves what the judge found. Does nothing without `[quotes]`.
    /// Error cases:
    /// - The checkpoints' file cannot be written.
    pub(crate) fn commit(&mut self) -> anyhow::Result<()> {
        self.judged.as_mut().map_or(Ok(()), Judged::save)
    }

    /// Returns a part for a test to judge into, with the checkpoints stored in `dir` and no check.
    #[cfg(test)]
    pub(crate) fn keeping(dir: &Path) -> Self {
        Self { watch: None, judged: Some(Judged::open(dir).expect("the checkpoints' file")) }
    }

    /// Returns what the judge found, as stored.
    #[cfg(test)]
    pub(crate) fn found(&self) -> crate::watch::quotes::judged::Kept {
        self.judged.as_ref().map(Judged::kept).unwrap_or_default()
    }
}

/// What a test gives the check in place of the node's config file and the system. It holds the venues that the
/// watcher's connections open, the clock, and the path of the checked copy of the log.
#[cfg(test)]
pub(crate) struct Given {
    pub venues: VenuesSection,
    pub clock: Arc<dyn Clock>,
    pub copy: PathBuf,
}

/// What the next `Watch::open` uses in place of the node config's venues, the system clock and `<data_dir>/copy`.
#[cfg(test)]
static GIVEN: Mutex<Option<Given>> = Mutex::new(None);

/// Makes the next `Watch::open` use `given`. A scenario that runs alone in its process calls this function right
/// before it opens a watcher. Only test builds contain it.
#[cfg(test)]
pub(crate) fn give(given: Given) {
    *GIVEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(given);
}

/// What the check opens its connections from, reads its copy from, and tells the time by.
struct Ground {
    venues: VenuesSection,
    markets: Vec<engine_core::market::MarketSpec>,
    clock: Arc<dyn Clock>,
    copy: PathBuf,
}

impl Ground {
    /// Returns the ground that `section` and `cfg` specify. That is the node config's venues and genesis markets, the
    /// system clock, and the copy in the data directory. In a test, a `Given` set by `give` replaces the venues, the
    /// clock and the copy.
    /// Error cases:
    /// - The node config cannot be read, or its `[feeds.venues]` or `[genesis]` markets fail the node's check.
    fn of(cfg: &WatchConfig, section: &QuotesSection) -> anyhow::Result<Self> {
        let (venues, markets) = recorder::read_node_config(&section.node_config).context("quotes.node_config")?;
        let clock: Arc<dyn Clock> = Arc::new(crate::clock::SystemClock);
        #[cfg(test)]
        if let Some(given) = GIVEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            return Ok(Self { venues: given.venues, markets, clock: given.clock, copy: given.copy });
        }
        Ok(Self { venues, markets, clock, copy: cfg.data_dir.join("copy") })
    }
}

impl Watch {
    /// Opens the check that `section` describes within `cfg`. Opens the venue connections, and reads back what the
    /// check stored.
    /// Error cases:
    /// - The node config, a key file or a stored file cannot be read.
    /// - No connection of the node config opens (`Recorder::start`).
    /// - The history's clients cannot be built.
    /// - `nonces.json` stores the challenger's transactions for another chain or vault (`Nonces::open`).
    /// - The challenger's key file cannot be read, or it holds another section's account (`config::account`).
    pub(crate) fn open(cfg: &WatchConfig, section: &QuotesSection) -> anyhow::Result<Self> {
        let challenger = section.challenger.as_ref().map(|c| config::account(cfg, c)).transpose()?;
        let Ground { venues, markets, clock, copy } = Ground::of(cfg, section)?;
        let retention = Millis::try_from(section.retention.as_millis()).context("quotes.retention")?;
        let record = Arc::new(Mutex::new(Record::new(retention)));
        let recorder = Recorder::start(section, (venues.clone(), markets), record.clone(), clock.clone())?;
        let sources = Sources::open(&section.sources).context("quotes.sources")?;
        let vault: Address = cfg.custody.vault.parse().context("custody.vault")?;
        let (kept, nonces) =
            (KeptFile::in_dir(&cfg.data_dir), Nonces::open(&cfg.data_dir, (cfg.custody.chain_id, vault))?);
        info!(
            price_vote = %section.price_vote,
            challenger = ?challenger.as_ref().map(|account| account.address),
            unopened = ?recorder.unopened(),
            "the watcher checks the log's venue quotes"
        );
        let parts = Parts { vote: section.price_vote, copy, venues, record, sources, clock, challenger, kept, nonces };
        Ok(Self { recorder, checker: Checker::open(parts)? })
    }

    /// Counts the check's work in `metrics`, the registry that the watcher serves, from this call on.
    pub(crate) fn count_in(&mut self, metrics: WatchQuoteMetrics) {
        self.checker.count_in(metrics);
    }

    /// Runs one poll's work at the agreed block `observed`, with its time in seconds, over the checkpoints that the
    /// judge found, `judged`. Reads further into the copy, and queues its quotes to wait for their windows. Lists each
    /// later listing that the read finds in the recorder's engine. Then runs the checker's poll (`Checker::poll`).
    /// Error cases:
    /// - A venue connection's task has ended.
    /// - The copy or the stored file cannot be read or written.
    /// - The price vote judges the checkpoints of another checkpoint store than the vault's.
    pub(crate) async fn step(
        &mut self,
        chain: &impl VoteChain,
        observed: (BlockRef, u64),
        judged: &mut Judged,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(self.recorder.running(), "a venue connection of the quote check ended");
        for spec in self.checker.read(READ_BUDGET)? {
            self.recorder.listed(spec);
        }
        self.checker.poll(chain, observed, judged).await
    }
}

impl<C: crate::watch::chain::WatchChain + VoteChain> crate::watch::Watcher<'_, C> {
    /// Runs the quote check's part of a poll, at the agreed block that the poll read, over the checkpoints that the
    /// judge found. Then saves those checkpoints, without the ones that the check let go. Does nothing without
    /// `[quotes]`, or when the poll's read of the chain failed.
    /// Error cases:
    /// - A venue connection's task has ended (`Watch::step`).
    /// - The copy, the stored file or the checkpoints' file cannot be read or written.
    /// - The price vote judges the checkpoints of another checkpoint store than the vault's.
    pub(crate) async fn quotes(&mut self) -> anyhow::Result<()> {
        let Part { watch, judged } = &mut self.quotes;
        let (Some(watch), Some(judged), Some((at, time, _))) = (watch.as_mut(), judged.as_mut(), self.observed) else {
            return Ok(());
        };
        watch.step(&self.chain, (at, time), judged).await?;
        judged.save()
    }

    /// Counts the quote check's work in `metrics`, which a test reads.
    #[cfg(test)]
    pub(crate) fn count_quotes_in(&mut self, metrics: WatchQuoteMetrics) {
        if let Some(quotes) = self.quotes.watch.as_mut() {
            quotes.count_in(metrics);
        }
    }
}
