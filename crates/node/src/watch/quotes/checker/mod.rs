//! This module runs the quote check's work at each poll, apart from the connections that fill its record.
//!
//! At each poll, the checker does this work:
//!
//! 1. The read of the copy finds the quotes, and the classes that the copy's listings give (`tail`).
//! 2. Each quote waits until its window has closed (`waiting`).
//! 3. The first check compares each due quote with the record. A quote that lies outside becomes a suspect.
//! 4. The checker follows each suspect until the suspect settles (`settle`). The suspect's challenge names a
//!    checkpoint that the watcher's judge agreed (`judged`).
//!
//! A quote that the checker cannot check is counted within limits (`unchecked`).
//!
//! The current rule set comes from `PriceVote`. The vote must judge the vault's own checkpoints. A poll that cannot
//! read the rule set checks nothing and challenges nothing.
//!
//! # What the checker stores
//!
//! - `quotes.json` stores the check's state between runs (`state`). The checker saves the file once the first check
//!   has found the poll's suspects, and before it reads anything of the chain.
//! - `nonces.json` stores the challenger's transactions that may hold a nonce (`nonces`). The checker sees to them at
//!   each poll (`held`).
//!
//! The checker does not open the venue connections. The recorder (`recorder`) does that.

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
use crate::watch::quotes::check::{self, First, Rules, Suspect};
use crate::watch::quotes::judged::Judged;
use crate::watch::quotes::nonces::Nonces;
use crate::watch::quotes::record::Record;
use crate::watch::quotes::state::{Kept, KeptFile};
use crate::watch::quotes::tail::{Logged, Tail};
use crate::watch::quotes::unchecked::Unrecorded;
use crate::watch::quotes::waiting::{Pending, Waiting};

/// How long past a quote's window the watcher waits for its connections' books before it checks the quote, 2 s.
const SETTLE_MS: Millis = 2_000;

/// What a check reads from and sends with.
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
    /// The path of the watcher's checked copy of the log. `tail` is the read of the copy.
    copy: PathBuf,
    tail: Tail,
    venues: VenuesSection,
    /// The record of the connections' books. The connections' quotes come into the record on the recording
    /// sequencer's task, while the poll reads the record here. The two therefore share the record behind a lock, and
    /// each holds the lock for one quote at a time.
    record: Arc<Mutex<Record>>,
    /// The venues' published history. Each read of it runs on a task of its own.
    sources: Arc<Sources>,
    /// The read of published history in flight for each venue that a `[quotes.sources]` section configures.
    reading: BTreeMap<&'static str, history::Reading>,
    clock: Arc<dyn Clock>,
    metrics: WatchQuoteMetrics,
    challenger: Option<Account>,
    /// The challenger's transactions that may still hold a nonce. While any of them may, the challenger sends nothing
    /// new.
    nonces: Nonces,
    /// The checkpoint store that `PriceVote` judges, once a read showed that it is the vault's.
    store: Option<Address>,
    waiting: Waiting,
    /// The quotes that the record found outside, until each settles.
    suspects: Suspects,
    /// For each suspect's quote, by its seq and name, the copy's generation in which a read last found the quote held.
    held: BTreeMap<Quoted, Generation>,
    alerts: Alerts,
    kept: KeptFile,
    /// Whether the suspects or the unrecorded sources changed since the stored file was last written.
    dirty: bool,
    /// The sources that logged quotes named and that the watcher does not record.
    unrecorded: Unrecorded,
    /// How many quotes outside the record the poll let go past the suspects' caps, by market and source.
    dropped: BTreeMap<Key, usize>,
    /// The largest distance checked since the start, by market, in basis points.
    largest: BTreeMap<MarketId, i64>,
}

impl Checker {
    /// Opens the check of `parts`, and reads back what its stored file holds.
    /// Error cases:
    /// - The stored file cannot be read or does not parse.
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

    /// Returns the path of the watcher's checked copy of the log.
    #[cfg(test)]
    pub(crate) fn copy(&self) -> &std::path::Path {
        &self.copy
    }

    /// Reads the checked copy on from where the last read stopped, within `budget` bytes. Queues its quotes to wait for
    /// their windows. Returns the listings that the copy applied, which the record's connections follow.
    /// Error cases:
    /// - The copy cannot be read, or a line does not parse.
    /// - The scan of the copy's listings failed.
    pub(crate) fn read(&mut self, budget: u64) -> anyhow::Result<Vec<MarketSpec>> {
        let read = self.tail.read(&self.copy, budget)?;
        self.queue(read.quotes);
        Ok(read.listings)
    }

    /// Reads the checked copy on for its listings alone, in the same way as the watcher's read before each poll. A test
    /// queues the quotes that it checks itself.
    #[cfg(test)]
    pub(crate) fn read_listings(&mut self) {
        self.tail.read(&self.copy, u64::MAX).expect("the copy reads");
    }

    /// Counts the check's work in `metrics`, the registry that the watcher serves, from this call on.
    pub(crate) fn count_in(&mut self, metrics: WatchQuoteMetrics) {
        self.metrics = metrics;
    }

    /// Queues each quote of `quotes` to wait for its window to close. A quote whose time the engine rejects is counted
    /// as unchecked at once. Past the queue's cap, the soonest due quote is also counted as unchecked at once.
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

    /// Runs one poll's work at the agreed block `observed`, with its time in seconds, over the checkpoints that the
    /// watcher's judge found, `judged`. The poll first withdraws every refusal, so that only a refusal this poll reads
    /// stands. It then reads the current rule set. Only when that read succeeds does it check each quote whose window
    /// has closed against the record, save the suspects it found, and advance each suspect (`settle`). Last, it lets go
    /// of the checkpoints that the store shows past their window, raises the alerts, and warns of the sources that the
    /// watcher does not record.
    /// Error cases:
    /// - The price vote judges the checkpoints of another checkpoint store than the vault's.
    /// - The stored file cannot be written.
    /// - The challenger's stored transactions cannot be saved (`nonces::Unsaved`).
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
                // A suspect that only this poll found is in no stored file, and the copy's read has passed its quote.
                // A run stopped while the chain is read must therefore not lose the suspect.
                self.save()?;
                self.settle(chain, observed, (&rules, judged)).await?
            }
            None => None,
        };
        // A checkpoint past its window stays stored while it covers a stored suspect's quote. A suspect whose step
        // failed then meets the checkpoint again at the next poll.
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
        // A forgotten source takes its metric label with it. The labels therefore stay within the limit on named
        // sources.
        for label in forgotten {
            self.metrics.unchecked.remove(&label);
        }
        self.save()
    }

    /// Returns `PriceVote`'s current rule set at `at`. Until a read succeeds, each read also reads the checkpoint store
    /// that the vote judges. Returns `None` when a read fails, which `Alerts::rules_unread` counts.
    /// Error cases:
    /// - The vote judges the checkpoints of another checkpoint store than the vault's.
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

    /// Checks against the record each waiting quote whose window closed at least `SETTLE_MS` ago. A suspect that the
    /// check finds records `found_at`, the agreed block's time in seconds.
    fn check_closed(&mut self, rules: &Rules, found_at: u64) {
        let now = self.clock.now_ms();
        let due = self.waiting.take_due(|ts| now >= rules.window(ts).to.saturating_add(SETTLE_MS));
        let record = self.record.clone();
        for (logged, class) in due {
            let first = check::first(&record.lock().expect("the record's lock"), &logged, class, rules, found_at);
            self.count(&logged, class, first, now);
        }
    }

    /// Counts what the first check of `logged` found at `now`, with `class` as its market's class. Stores a suspect
    /// that is not already stored. Past a cap, the new suspect takes the place of one nearer the record's edge. The
    /// quote let go past a cap is counted as unchecked and as dropped.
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

    /// Counts `logged` as unchecked, under its market and source where those are within the limit, and otherwise under
    /// `other` (`unchecked`).
    fn unchecked(&self, logged: &Logged) {
        let recorded = self.record.lock().expect("the record's lock").records(&check::key_of(logged));
        let label: SourceLabel = self.unrecorded.label((logged.market, &logged.quote.source), recorded);
        self.metrics.unchecked.get_or_create(&label).inc();
    }

    /// Counts `suspect`'s quote as unchecked, under its market and source where those are within the limit, and
    /// otherwise under `other`. A suspect's source is one that the watcher records.
    fn suspect_unchecked(&self, suspect: &Suspect) {
        let label = self.unrecorded.label((suspect.market, &suspect.source), true);
        self.metrics.unchecked.get_or_create(&label).inc();
    }

    /// Counts `suspect`'s quote as unchecked, and returns the reason why the suspect ends. A caller calls it when the
    /// record cannot judge the suspect again under `rules` (`Rebased::Unjudged`). The first check then counts as not
    /// made, so the suspect does not stand. The end does not wait for the copy's asset class, because the class does not
    /// change what the record holds of the window.
    fn unjudged(&self, suspect: &Suspect, rules: &Rules) -> String {
        self.suspect_unchecked(suspect);
        format!(
            "under rule set {} the watcher's record cannot judge the quote, so it counts as unchecked",
            rules.version
        )
    }

    /// Saves the suspects and the unrecorded sources, when they changed since the file was last written.
    /// Error cases:
    /// - The file cannot be written.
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
