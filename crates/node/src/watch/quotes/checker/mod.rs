//! The quote check's work at each poll, apart from the connections that fill its record and the read of the copy that
//! finds its quotes: each quote waits until its window has closed (`waiting`), the first check compares it with the
//! record, and each quote outside is followed until it settles (`settle`), in a checkpoint the watcher's judge agreed
//! (`judged`). The current rule set comes from `PriceVote`, which must judge the vault's own checkpoints, and a poll that
//! cannot read it checks and challenges nothing; what the check keeps between runs is in `quotes.json` (`state`).

mod copied;
mod history;
mod send;
mod settle;
mod suspects;
pub(crate) use crate::watch::quotes::checker::suspects::Suspects;
use crate::watch::quotes::checker::suspects::{Added, MAX_PER_SOURCE, MAX_SUSPECTS, Quoted};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use alloy::primitives::Address;
use anyhow::ensure;
use engine_core::types::{AccountId, MarketId, Millis};
use tracing::{debug, info, warn};

use crate::clock::Clock;
use crate::config::VenuesSection;
use crate::custody::BlockRef;
use crate::metrics::{MarketLabel, SourceLabel, WatchQuoteMetrics};
use crate::vote::chain::VoteChain;
use crate::vote::copy::Generation;
use crate::vote::sources::Sources;
use crate::watch::availability::chain::AvailabilityChain;
use crate::watch::prove::account::Account;
use crate::watch::quotes::alerts::{Alerts, Unchecked};
use crate::watch::quotes::challenge;
use crate::watch::quotes::challenge::Posting;
use crate::watch::quotes::check::{self, First, Rules};
use crate::watch::quotes::judged::Judged;
use crate::watch::quotes::record::Record;
use crate::watch::quotes::state::{Kept, KeptFile, Unrecorded};
use crate::watch::quotes::tail::Logged;
use crate::watch::quotes::waiting::{Pending, Waiting};

/// How long past a quote's window the watcher waits for its connections' books before it checks the quote.
const SETTLE_MS: Millis = 2_000;

/// What a check reads and sends with.
pub(crate) struct Parts {
    pub vote: Address,
    pub copy: PathBuf,
    pub venues: VenuesSection,
    pub record: Arc<Mutex<Record>>,
    pub sources: Sources,
    pub clock: Arc<dyn Clock>,
    pub challenger: Option<Account>,
    pub kept: KeptFile,
}

/// The check's state.
pub(crate) struct Checker {
    vote: Address,
    /// The watcher's checked copy of the log.
    copy: PathBuf,
    venues: VenuesSection,
    /// The connections' quotes come into the record on the recording sequencer's task while the poll reads it here, so
    /// the two share it behind a lock, each holding it for one quote at a time.
    record: Arc<Mutex<Record>>,
    sources: Sources,
    clock: Arc<dyn Clock>,
    metrics: WatchQuoteMetrics,
    challenger: Option<Account>,
    /// The checkpoint store `PriceVote` judges, once a read showed it is the vault's.
    store: Option<Address>,
    waiting: Waiting,
    /// The quotes the record found outside, until each settles.
    suspects: Suspects,
    /// The copy's generation in which each suspect's quote was last read held there, by its seq and name.
    held: BTreeMap<Quoted, Generation>,
    alerts: Alerts,
    kept: KeptFile,
    /// Whether the suspects or the sources not recorded changed since the kept file was last written.
    dirty: bool,
    /// Each source the watcher does not record that a logged quote named, by market, with when it last did.
    unrecorded: BTreeMap<(MarketId, String), Unchecked>,
    /// The largest distance checked so far, by market.
    largest: BTreeMap<MarketId, i64>,
}

impl Checker {
    /// The check of `parts`, with what its kept file holds taken back.
    /// Error cases:
    /// - the kept file cannot be read or does not parse
    pub(crate) fn open(parts: Parts) -> anyhow::Result<Self> {
        let saved = parts.kept.load()?;
        let unrecorded = saved
            .unrecorded
            .iter()
            .map(|source| {
                let unchecked = Unchecked { last_ms: source.last_ms, resolved_ms: source.resolved_ms };
                ((source.market, source.source.clone()), unchecked)
            })
            .collect();
        Ok(Self {
            vote: parts.vote,
            copy: parts.copy,
            venues: parts.venues,
            record: parts.record,
            sources: parts.sources,
            clock: parts.clock,
            metrics: WatchQuoteMetrics::default(),
            challenger: parts.challenger,
            store: None,
            waiting: Waiting::default(),
            suspects: Suspects::of(saved.suspects),
            held: BTreeMap::new(),
            alerts: Alerts::default(),
            kept: parts.kept,
            dirty: false,
            unrecorded,
            largest: BTreeMap::new(),
        })
    }

    /// The watcher's checked copy of the log.
    pub(crate) fn copy(&self) -> &Path {
        &self.copy
    }

    /// Counts in `metrics` from now on: the registry the watcher serves.
    pub(crate) fn count_in(&mut self, metrics: WatchQuoteMetrics) {
        self.metrics = metrics;
    }

    /// Takes each quote of `quotes` to wait for its window to close, but for a quote whose time the engine refuses,
    /// and the soonest due past the cap, each counted unchecked at once.
    pub(crate) fn queue(&mut self, quotes: impl IntoIterator<Item = Pending>) {
        let mut dropped = 0_usize;
        for pending in quotes {
            if Waiting::refuses(&pending.0) {
                let logged = &pending.0;
                debug!(
                    seq = logged.seq,
                    market = logged.market,
                    source = logged.quote.source,
                    ts = logged.quote.ts,
                    stamp = logged.stamp,
                    "unchecked: a quote whose time the engine refuses, before the epoch or more than a second past \
                     its command's"
                );
                self.unchecked(logged);
                continue;
            }
            if let Some((logged, _)) = self.waiting.push(pending) {
                self.unchecked(&logged);
                dropped += 1;
            }
        }
        if dropped > 0 {
            warn!("{dropped} logged quotes were let go unchecked: the most quotes that wait for their windows waited");
        }
    }

    /// One poll's work at the agreed block `observed`, its time in seconds, over the checkpoints the watcher's judge
    /// found, `judged`: the current rule set read, and only when it reads, each quote whose window has closed checked
    /// against the record and each suspect followed on; then the checkpoints the store shows past their window let go,
    /// the alerts raised, and the sources the watcher does not record warned of.
    /// Error cases:
    /// - the price vote judges another checkpoint store's checkpoints than the vault's
    /// - the kept file cannot be written
    pub(crate) async fn poll(
        &mut self,
        chain: &impl VoteChain,
        observed: (BlockRef, u64),
        judged: &mut Judged,
    ) -> anyhow::Result<()> {
        let declared = self
            .record
            .lock()
            .expect("the record's lock")
            .declared()
            .map(|key| (key.market, key.source.clone()))
            .collect();
        self.alerts.start(&self.suspects, declared);
        let read = match self.read_rules(chain, observed.0).await? {
            Some(rules) => {
                self.check_closed(&rules, observed.1);
                self.settle(chain, observed, (&rules, judged)).await?
            }
            None => None,
        };
        // A checkpoint past its window is kept while a suspect it holds is, so one whose read failed meets it again.
        let suspects = &self.suspects;
        let holds = |posting: &Posting| {
            suspects.iter().any(|suspect| suspect.seq <= posting.seq && posting.parent.is_none_or(|p| p < suspect.seq))
        };
        judged.prune(read.as_ref(), observed.1, holds);
        self.alerts.assert(&self.suspects);
        self.dirty |= self.alerts.unrecorded(&mut self.unrecorded, self.clock.now_ms());
        self.save()
    }

    /// `PriceVote`'s current rule set at `at`, after reading at the first read the checkpoint store it judges;
    /// none when a read fails, which `Alerts::rules_unread` counts.
    /// Error cases:
    /// - the vote judges another checkpoint store's checkpoints than the vault's
    async fn read_rules(&mut self, chain: &impl AvailabilityChain, at: BlockRef) -> anyhow::Result<Option<Rules>> {
        let (vote, held) = (self.vote, self.store);
        let read = async {
            let rules = challenge::rules(chain, at, vote).await?;
            let store = match held {
                Some(store) => store,
                None => challenge::store(chain, at, vote).await?,
            };
            anyhow::Ok((rules, store))
        };
        let (rules, store) = match read.await {
            Ok(read) => read,
            Err(e) => {
                self.alerts.rules_unread(vote, &e);
                return Ok(None);
            }
        };
        if held.is_none() {
            let vault = crate::checkpoints::store::address(AccountId(chain.vault().into()));
            ensure!(
                store == vault,
                "quotes.price_vote, {vote}, judges the checkpoints of the store at {store}, not those of the vault's \
                 store at {vault}: name the PriceVote of this deployment"
            );
            self.store = Some(store);
        }
        self.alerts.rules_read(vote);
        Ok(Some(rules))
    }

    /// Checks each waiting quote whose window closed `SETTLE_MS` ago against the record, a suspect found at
    /// `found_at`, the agreed block's time in seconds.
    fn check_closed(&mut self, rules: &Rules, found_at: u64) {
        let now = self.clock.now_ms();
        let due = self.waiting.take_due(|ts| now >= rules.window(ts).to.saturating_add(SETTLE_MS));
        let record = self.record.clone();
        let mut let_go = 0_usize;
        for (logged, class) in due {
            let first = check::first(&record.lock().expect("the record's lock"), &logged, class, rules, found_at);
            let_go += usize::from(self.count(&logged, first, now));
        }
        if let_go > 0 {
            warn!(
                "{let_go} logged quotes outside the watcher's record were let go unchecked: the most suspects kept \
                 are {MAX_PER_SOURCE} of a market and source and {MAX_SUSPECTS} in all"
            );
        }
    }

    /// Counts what the first check of `logged` found at `now`, and keeps a suspect not already kept; gives whether a
    /// suspect was let go, past the cap, and counted unchecked.
    fn count(&mut self, logged: &Logged, first: First, now: Millis) -> bool {
        let difference = match first {
            First::Unrecorded => {
                self.unchecked(logged);
                let key = (logged.market, logged.quote.source.clone());
                self.unrecorded.insert(key, Unchecked { last_ms: now, resolved_ms: None });
                self.dirty = true;
                return false;
            }
            First::NoBook | First::NoClass => {
                debug!(seq = logged.seq, market = logged.market, source = logged.quote.source, "unchecked: {first:?}");
                self.unchecked(logged);
                return false;
            }
            First::Inside { difference_bps } => difference_bps,
            First::Outside { difference_bps, suspect } => {
                let (seq, market, source, mid) =
                    (suspect.seq, suspect.market, suspect.source.clone(), suspect.mid.clone());
                let record = suspect.record.clone();
                match self.suspects.add(*suspect) {
                    Added::New => {
                        self.dirty = true;
                        info!(
                            seq,
                            market,
                            source,
                            mid,
                            record = ?record,
                            "a logged quote lies outside the watcher's own record of its source: it is checked on the \
                             source's published history once that is published"
                        );
                    }
                    Added::Known => {}
                    Added::Full => {
                        self.unchecked(logged);
                        return true;
                    }
                }
                difference_bps
            }
        };
        let market = MarketLabel { market: logged.market };
        self.metrics.checked.get_or_create(&market).inc();
        let Some(distance) = difference.map(i64::saturating_abs) else { return false };
        #[expect(clippy::cast_precision_loss, reason = "a distance in basis points, far inside f64's integers")]
        self.metrics.difference_bps.get_or_create(&market).observe(distance as f64);
        let largest = self.largest.entry(logged.market).or_default();
        if distance > *largest {
            *largest = distance;
            self.metrics.largest_difference_bps.get_or_create(&market).set(distance);
        }
        false
    }

    /// Counts `logged` unchecked.
    fn unchecked(&self, logged: &Logged) {
        let source = SourceLabel { market: logged.market, source: logged.quote.source.clone() };
        self.metrics.unchecked.get_or_create(&source).inc();
    }

    /// Keeps the suspects and the sources not recorded, when they changed since the file was last written.
    /// Error cases:
    /// - the file cannot be written
    fn save(&mut self) -> anyhow::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let unrecorded = self.unrecorded.iter();
        let kept = Kept {
            suspects: self.suspects.listed(),
            unrecorded: unrecorded
                .map(|((market, source), unchecked)| Unrecorded {
                    market: *market,
                    source: source.clone(),
                    last_ms: unchecked.last_ms,
                    resolved_ms: unchecked.resolved_ms,
                })
                .collect(),
        };
        self.kept.save(&kept)?;
        self.dirty = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
