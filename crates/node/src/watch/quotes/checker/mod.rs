//! The quote check's work at each poll, apart from the connections that fill its record and the read of the copy that
//! finds its quotes: each quote waits until its window has closed (`waiting`), the first check compares it with the
//! record, and each quote outside is followed until it settles (`settle`), in a checkpoint the watcher's judge agreed
//! (`agreed`). The rule set comes from `PriceVote`, which must judge the vault's own checkpoints, and a poll that cannot
//! read it checks and challenges nothing; what the check keeps between runs is in `quotes.json` (`state`).

mod agreed;
use crate::watch::quotes::checker::agreed::Agreements;
pub(crate) use crate::watch::quotes::checker::agreed::{Agreed, Judgment};
mod copied;
mod history;
mod settle;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use alloy::primitives::{Address, B256};
use anyhow::ensure;
use engine_core::types::{AccountId, MarketId, Millis};
use tracing::{debug, info, warn};

use crate::clock::Clock;
use crate::config::VenuesSection;
use crate::custody::BlockRef;
use crate::metrics::{MarketLabel, SourceLabel, WatchQuoteMetrics};
use crate::vote::copy::Generation;
use crate::vote::sources::Sources;
use crate::watch::availability::chain::AvailabilityChain;
use crate::watch::prove::account::Account;
use crate::watch::quotes::alerts::{self, Alerts};
use crate::watch::quotes::challenge;
use crate::watch::quotes::check::{self, First, Rules, Suspect};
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
    suspects: Vec<Suspect>,
    /// The checkpoints the watcher's judge agreed, which alone a suspect is covered and challenged in.
    agreed: Agreements,
    /// The copy's generation in which each suspect's quote was last read held there, by its seq and name.
    held: BTreeMap<copied::Quoted, Generation>,
    alerts: Alerts,
    kept: KeptFile,
    /// What the kept file holds.
    saved: Kept,
    /// Each source the watcher does not record that a logged quote named, by market, with when it last did.
    unrecorded: BTreeMap<(MarketId, String), Millis>,
    /// The largest distance checked so far, by market.
    largest: BTreeMap<MarketId, i64>,
}

impl Checker {
    /// The check of `parts`, with what its kept file holds taken back.
    /// Error cases:
    /// - the kept file cannot be read or does not parse
    pub(crate) fn open(parts: Parts) -> anyhow::Result<Self> {
        let saved = parts.kept.load()?;
        let unrecorded =
            saved.unrecorded.iter().map(|source| ((source.market, source.source.clone()), source.last_ms)).collect();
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
            suspects: saved.suspects.clone(),
            agreed: Agreements::of(&saved.agreed),
            held: BTreeMap::new(),
            alerts: Alerts::default(),
            kept: parts.kept,
            saved,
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

    /// One poll's work at the agreed block `observed`, its time in seconds, with what the watcher's judge found of each
    /// posting since the last poll, `judged`: the rule set read, and only when it reads, each quote whose window has
    /// closed checked against the record and each suspect followed on; then the alerts raised, and the sources the
    /// watcher does not record warned of.
    /// Error cases:
    /// - the price vote judges another checkpoint store's checkpoints than the vault's
    /// - the kept file cannot be written
    pub(crate) async fn poll(
        &mut self,
        chain: &impl AvailabilityChain,
        observed: (BlockRef, u64),
        judged: &BTreeMap<(u64, B256), Judgment>,
    ) -> anyhow::Result<()> {
        self.alerts.start(&self.suspects);
        self.agreed.take(judged, observed.1);
        let read = match self.read_rules(chain, observed.0).await? {
            Some(rules) => {
                self.check_closed(&rules, observed.1);
                self.settle(chain, observed, &rules).await
            }
            None => None,
        };
        self.agreed.prune(read.as_ref(), observed.1);
        self.alerts.assert(&self.suspects);
        alerts::unrecorded(&mut self.unrecorded, self.clock.now_ms());
        self.save()
    }

    /// The rule set `PriceVote` holds in force at `at`, after reading at the first read the checkpoint store it judges;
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
            self.count(&logged, first, now);
        }
    }

    /// Counts what the first check of `logged` found at `now`, and keeps a suspect not already kept.
    fn count(&mut self, logged: &Logged, first: First, now: Millis) {
        let difference = match first {
            First::Unrecorded => {
                self.unchecked(logged);
                self.unrecorded.insert((logged.market, logged.quote.source.clone()), now);
                return;
            }
            First::NoBook | First::NoClass => {
                debug!(seq = logged.seq, market = logged.market, source = logged.quote.source, "unchecked: {first:?}");
                self.unchecked(logged);
                return;
            }
            First::Inside { difference_bps } => difference_bps,
            First::Outside { difference_bps, suspect } => {
                if !self.suspects.iter().any(|held| held.named() == suspect.named()) {
                    info!(
                        seq = suspect.seq,
                        market = suspect.market,
                        source = suspect.source,
                        mid = suspect.mid,
                        record = ?suspect.record,
                        "a logged quote lies outside the watcher's own record of its source: it is checked on the \
                         source's published history once that is published"
                    );
                    self.suspects.push(*suspect);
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

    /// Counts `logged` unchecked.
    fn unchecked(&self, logged: &Logged) {
        let source = SourceLabel { market: logged.market, source: logged.quote.source.clone() };
        self.metrics.unchecked.get_or_create(&source).inc();
    }

    /// Keeps the suspects, the agreed checkpoints and the sources not recorded, when they differ from what the file
    /// holds.
    /// Error cases:
    /// - the file cannot be written
    fn save(&mut self) -> anyhow::Result<()> {
        let unrecorded = self.unrecorded.iter();
        let kept = Kept {
            suspects: self.suspects.clone(),
            unrecorded: unrecorded
                .map(|((market, source), last_ms)| Unrecorded {
                    market: *market,
                    source: source.clone(),
                    last_ms: *last_ms,
                })
                .collect(),
            agreed: self.agreed.kept(),
        };
        if kept != self.saved {
            self.kept.save(&kept)?;
            self.saved = kept;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
