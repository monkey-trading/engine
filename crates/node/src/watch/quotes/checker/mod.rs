//! The quote check's work at each poll, apart from the connections that fill its record: the read of the copy finds
//! its quotes and the classes its listings give (`tail`), each quote waits until its window has closed (`waiting`),
//! the first check compares it with the record, and each quote outside is followed until it settles (`settle`), in a
//! checkpoint the watcher's judge agreed (`judged`); a quote it cannot check is counted within bounds (`unchecked`).
//! The current rule set comes from `PriceVote`, which must judge the vault's own checkpoints, and a poll that cannot
//! read it checks and challenges nothing; what the check keeps between runs is in `quotes.json` (`state`), saved once
//! the first check has found the poll's suspects and before anything is read of the chain, and the challenger's
//! transactions that may hold a nonce in `nonces.json` (`nonces`), seen to at each poll (`held`).

mod copied;
mod held;
mod history;
mod send;
mod settle;
mod suspects;
use crate::watch::quotes::checker::suspects::Added;
pub(crate) use crate::watch::quotes::checker::suspects::Quoted;
pub(crate) use crate::watch::quotes::checker::suspects::{MAX_PER_SOURCE, MAX_SUSPECTS, Suspects};

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use alloy::primitives::Address;
use anyhow::ensure;
use engine_core::market::MarketSpec;
use engine_core::types::{AccountId, AssetClass, MarketId, Millis};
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
use crate::watch::quotes::alerts::{Alerts, Key};
use crate::watch::quotes::challenge;
use crate::watch::quotes::challenge::Posting;
use crate::watch::quotes::check::{self, First, Rules};
use crate::watch::quotes::judged::Judged;
use crate::watch::quotes::nonces::Nonces;
use crate::watch::quotes::record::Record;
use crate::watch::quotes::state::{Kept, KeptFile};
use crate::watch::quotes::tail::{Logged, Tail};
use crate::watch::quotes::unchecked::Unrecorded;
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
    pub nonces: Nonces,
}

/// The check's state.
pub(crate) struct Checker {
    vote: Address,
    /// The watcher's checked copy of the log, and the read of it.
    copy: PathBuf,
    tail: Tail,
    venues: VenuesSection,
    /// The connections' quotes come into the record on the recording sequencer's task while the poll reads it here, so
    /// the two share it behind a lock, each holding it for one quote at a time.
    record: Arc<Mutex<Record>>,
    /// The venues' published history, which each read reads on a task of its own.
    sources: Arc<Sources>,
    /// The read of published history in flight, of each `[quotes.sources]` section's venue.
    reading: BTreeMap<&'static str, history::Reading>,
    clock: Arc<dyn Clock>,
    metrics: WatchQuoteMetrics,
    challenger: Option<Account>,
    /// The challenger's transactions that may still hold a nonce, while any of which it sends nothing new.
    nonces: Nonces,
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
    /// The sources the watcher does not record that logged quotes named.
    unrecorded: Unrecorded,
    /// How many quotes outside the record the poll let go past the suspects' caps, by market and source.
    dropped: BTreeMap<Key, usize>,
    /// The largest distance checked so far, by market.
    largest: BTreeMap<MarketId, i64>,
}

impl Checker {
    /// The check of `parts`, with what its kept file holds taken back.
    /// Error cases:
    /// - the kept file cannot be read or does not parse
    pub(crate) fn open(parts: Parts) -> anyhow::Result<Self> {
        let saved = parts.kept.load()?;
        let unrecorded = Unrecorded::of(&saved.unrecorded, saved.unrecorded_other);
        Ok(Self {
            vote: parts.vote,
            copy: parts.copy,
            tail: Tail::default(),
            venues: parts.venues,
            record: parts.record,
            sources: Arc::new(parts.sources),
            reading: BTreeMap::new(),
            clock: parts.clock,
            metrics: WatchQuoteMetrics::default(),
            challenger: parts.challenger,
            nonces: parts.nonces,
            store: None,
            waiting: Waiting::default(),
            suspects: Suspects::of(saved.suspects),
            held: BTreeMap::new(),
            alerts: Alerts::default(),
            kept: parts.kept,
            dirty: false,
            unrecorded,
            dropped: BTreeMap::new(),
            largest: BTreeMap::new(),
        })
    }

    /// The watcher's checked copy of the log.
    #[cfg(test)]
    pub(crate) fn copy(&self) -> &std::path::Path {
        &self.copy
    }

    /// Reads the checked copy on from where the last read stopped, within `budget` bytes, and takes its quotes to wait
    /// for their windows; gives the listings it applied, which the record's connections follow.
    /// Error cases:
    /// - the copy cannot be read, a line does not parse, or the scan of its listings failed
    pub(crate) fn read(&mut self, budget: u64) -> anyhow::Result<Vec<MarketSpec>> {
        let read = self.tail.read(&self.copy, budget)?;
        self.queue(read.quotes);
        Ok(read.listings)
    }

    /// Reads the checked copy on for its listings alone, as the watcher's read does before each poll; a test queues the
    /// quotes it checks itself.
    #[cfg(test)]
    pub(crate) fn read_listings(&mut self) {
        self.tail.read(&self.copy, u64::MAX).expect("the copy reads");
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
    /// found, `judged`: every refusal withdrawn, so only one this poll reads stands; the current rule set read, and
    /// only when it reads, each quote whose window has closed checked against the record, the suspects it found saved,
    /// and each suspect followed on; then the checkpoints the store shows past their window let go, the alerts raised,
    /// and the sources the watcher does not record warned of.
    /// Error cases:
    /// - the price vote judges another checkpoint store's checkpoints than the vault's
    /// - the kept file cannot be written
    pub(crate) async fn poll(
        &mut self,
        chain: &impl VoteChain,
        observed: (BlockRef, u64),
        judged: &mut Judged,
    ) -> anyhow::Result<()> {
        let declared: BTreeSet<Key> = self
            .record
            .lock()
            .expect("the record's lock")
            .declared()
            .map(|key| (key.market, key.source.clone()))
            .collect();
        self.alerts.start(&self.suspects, declared.clone());
        self.dirty |= self.suspects.withdraw_refusals();
        let read = match self.read_rules(chain, observed.0).await? {
            Some(rules) => {
                self.check_closed(&rules, observed.1);
                // A suspect only this poll found is in no kept file and behind the copy's read, so a run stopped while
                // the chain is read must not lose it.
                self.save()?;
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
        self.alerts.dropped(std::mem::take(&mut self.dropped));
        let recorded = |market, source: &str| declared.contains(&(market, source.to_owned()));
        let (changed, forgotten) = self.unrecorded.sweep(self.clock.now_ms(), recorded);
        self.dirty |= changed;
        // A source forgotten takes its label with it, so the labels stay those the bound keeps.
        for label in forgotten {
            self.metrics.unchecked.remove(&label);
        }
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
        for (logged, class) in due {
            let first = check::first(&record.lock().expect("the record's lock"), &logged, class, rules, found_at);
            self.count(&logged, class, first, now);
        }
    }

    /// Counts what the first check of `logged`, its market's class `class`, found at `now`, and keeps a suspect not
    /// already kept, past a cap in the place of one nearer the record's edge; the quote let go past a cap is counted
    /// unchecked and dropped.
    fn count(&mut self, logged: &Logged, class: Option<AssetClass>, first: First, now: Millis) {
        let difference = match first {
            First::Unrecorded => {
                let market = logged.market;
                let known = class.is_some() || self.record.lock().expect("the record's lock").declares(market);
                let label = self.unrecorded.note((market, &logged.quote.source), known, now);
                self.metrics.unchecked.get_or_create(&label).inc();
                self.dirty = true;
                return;
            }
            First::NoBook | First::NoClass => {
                debug!(seq = logged.seq, market = logged.market, source = logged.quote.source, "unchecked: {first:?}");
                self.unchecked(logged);
                return;
            }
            First::Inside { difference_bps } => difference_bps,
            First::Outside { difference_bps, suspect } => {
                let (seq, market, source, mid) =
                    (suspect.seq, suspect.market, suspect.source.clone(), suspect.mid.clone());
                let record = suspect.record.clone();
                let displaced = match self.suspects.add(*suspect) {
                    Added::Known => None,
                    Added::Full => {
                        self.unchecked(logged);
                        *self.dropped.entry((logged.market, logged.quote.source.clone())).or_default() += 1;
                        return;
                    }
                    Added::New => Some(None),
                    Added::Displaced(nearer) => Some(Some(nearer)),
                };
                if let Some(displaced) = displaced {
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
                    if let Some(nearer) = displaced {
                        info!(
                            seq = nearer.seq,
                            market = nearer.market,
                            source = nearer.source,
                            "a quote nearer the watcher's record gives up its place among the suspects kept to one \
                             further outside, and is let go unchecked"
                        );
                        let key = (nearer.market, nearer.source.clone());
                        let label = self.unrecorded.label((key.0, &key.1), true);
                        self.metrics.unchecked.get_or_create(&label).inc();
                        *self.dropped.entry(key).or_default() += 1;
                    }
                }
                difference_bps
            }
        };
        let market = MarketLabel { market: logged.market };
        self.metrics.checked.get_or_create(&market).inc();
        let Some(distance) = difference.map(i64::saturating_abs) else { return };
        #[expect(clippy::cast_precision_loss, reason = "a distance in basis points, far inside f64's integers")]
        self.metrics.difference_bps.get_or_create(&market).observe(distance as f64);
        let largest = self.largest.entry(logged.market).or_default();
        if distance > *largest {
            *largest = distance;
            self.metrics.largest_difference_bps.get_or_create(&market).set(distance);
        }
    }

    /// Counts `logged` unchecked, under its market and source where those are bounded, else `other` (`unchecked`).
    fn unchecked(&self, logged: &Logged) {
        let recorded = self.record.lock().expect("the record's lock").records(&check::key_of(logged));
        let label: SourceLabel = self.unrecorded.label((logged.market, &logged.quote.source), recorded);
        self.metrics.unchecked.get_or_create(&label).inc();
    }

    /// Keeps the suspects and the sources not recorded, when they changed since the file was last written.
    /// Error cases:
    /// - the file cannot be written
    fn save(&mut self) -> anyhow::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let (unrecorded, unrecorded_other) = self.unrecorded.kept();
        let kept = Kept { suspects: self.suspects.listed(), unrecorded, unrecorded_other };
        self.kept.save(&kept)?;
        self.dirty = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
