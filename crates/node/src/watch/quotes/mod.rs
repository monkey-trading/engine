//! The watcher's check of every venue quote the trading server logged (`[quotes]`). The watcher opens the trading
//! server's venue connections itself and records each source's books by venue time (`recorder`, `record`); it reads
//! each `Prices` command its checked copy of the log holds (`tail`) and, once a quote's window has closed, compares the
//! quote with its own record of that source within the window the `PriceVote` contract's current rule set names, by
//! that rule set's tolerance for the market's asset class (`check`). A quote outside it is checked again on the venue's
//! published history, as `engine vote` reads it, once that is published, and only a quote that fails both is paged as
//! false and, with a challenger, challenged (`challenge`), each followed a step at every poll until it settles
//! (`checker`), in a checkpoint the watcher's judge found to match its copy (`judged`). A source it does not record is
//! reported unchecked.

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
mod state;
use crate::watch::quotes::state::KeptFile;
mod tail;
mod unchecked;
mod waiting;

/// The bytes of the copy one poll reads at most.
const READ_BUDGET: u64 = 64 << 20;

/// The quote check: the connections that fill its record, and the check itself, which reads the copy.
pub(crate) struct Watch {
    recorder: Recorder,
    checker: Checker,
}

/// The quote check's part of the watcher, with `[quotes]`: the check, and the checkpoints the judge found, which the
/// judge's poll saves before its own progress.
#[derive(Default)]
pub(crate) struct Part {
    pub(crate) watch: Option<Watch>,
    judged: Option<Judged>,
}

impl Part {
    /// The part of `watch`, with the checkpoints kept in the data directory `dir`; none without `[quotes]`.
    /// Error cases:
    /// - the checkpoints' file cannot be read or does not parse
    pub(crate) fn of(watch: Option<Watch>, dir: &Path) -> anyhow::Result<Self> {
        let judged = watch.as_ref().map(|_| Judged::open(dir)).transpose()?;
        Ok(Self { watch, judged })
    }

    /// Takes what the judge found of `posting`, its seq and root, at a poll whose agreed block's time is `time`.
    pub(crate) fn judged(&mut self, posting: (u64, B256), judgment: Judgment, time: u64) {
        if let Some(judged) = self.judged.as_mut() {
            judged.note(posting, judgment, time);
        }
    }

    /// Keeps what the judge found.
    /// Error cases:
    /// - the checkpoints' file cannot be written
    pub(crate) fn commit(&mut self) -> anyhow::Result<()> {
        self.judged.as_mut().map_or(Ok(()), Judged::save)
    }

    /// The part a test judges into, with the checkpoints kept in `dir` and no check.
    #[cfg(test)]
    pub(crate) fn keeping(dir: &Path) -> Self {
        Self { watch: None, judged: Some(Judged::open(dir).expect("the checkpoints' file")) }
    }

    /// What the judge found, as kept.
    #[cfg(test)]
    pub(crate) fn found(&self) -> crate::watch::quotes::judged::Kept {
        self.judged.as_ref().map(Judged::kept).unwrap_or_default()
    }
}

/// Where the check reads and what it reads with, which a test gives in place of what the node's config file and the
/// system give: the venues the watcher's connections open, the clock, and the checked copy of the log.
#[cfg(test)]
pub(crate) struct Given {
    pub venues: VenuesSection,
    pub clock: Arc<dyn Clock>,
    pub copy: PathBuf,
}

/// What the next `Watch::open` takes in place of the node config's venues, the system clock and `<data_dir>/copy`.
#[cfg(test)]
static GIVEN: Mutex<Option<Given>> = Mutex::new(None);

/// Has the next `Watch::open` use `given`. A scenario that runs alone in its process calls it right before it opens a
/// watcher; no production build holds it.
#[cfg(test)]
pub(crate) fn give(given: Given) {
    *GIVEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(given);
}

/// What the check opens its connections, reads its copy and tells the time by.
struct Ground {
    venues: VenuesSection,
    markets: Vec<engine_core::market::MarketSpec>,
    clock: Arc<dyn Clock>,
    copy: PathBuf,
}

impl Ground {
    /// The ground `section` and `cfg` name: the node config's venues and genesis markets, the system clock and the
    /// copy in the data directory.
    /// Error cases:
    /// - the node config cannot be read, or its `[feeds.venues]` or `[genesis]` markets fail the node's check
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
    /// The check `section` describes within `cfg`: its connections opened, what it kept taken back.
    /// Error cases:
    /// - the node config, a key file or a kept file cannot be read, or the history's clients cannot be built
    /// - `nonces.json` keeps the challenger's transactions for another chain or vault (`Nonces::open`)
    /// - the challenger's key file cannot be read, or names another section's account (`config::account`)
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

    /// Counts in `metrics` from now on: the registry the watcher serves.
    pub(crate) fn count_in(&mut self, metrics: WatchQuoteMetrics) {
        self.checker.count_in(metrics);
    }

    /// One poll's work at the agreed block `observed`, its time in seconds, over the checkpoints the judge found,
    /// `judged`: the copy read on, its quotes taken to wait for their windows, and the check's poll (`Checker::poll`).
    /// Error cases:
    /// - the copy or the kept file cannot be read or written, or a connection task ended
    /// - the price vote judges another checkpoint store's checkpoints than the vault's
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
    /// The quote check's part of a poll, at the agreed block the poll read, over the checkpoints the judge found, and
    /// what it let go of them kept; none once a poll's read failed.
    /// Error cases:
    /// - the copy, the kept file or the checkpoints' file cannot be read or written, or a venue connection's task
    ///   ended (`Watch::step`)
    /// - the price vote judges another checkpoint store's checkpoints than the vault's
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
