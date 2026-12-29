//! The watcher's check of every venue quote the trading server logged (`[quotes]`). The watcher opens the trading
//! server's venue connections itself and records each source's books by venue time (`recorder`, `record`); it reads
//! each `Prices` command its checked copy of the log holds (`tail`) and, once a quote's window has closed, compares the
//! quote with its own record of that source within the window the `PriceVote` contract's rule set in force names, by
//! that rule set's tolerance for the market's asset class (`check`). A quote outside it is checked again on the venue's
//! published history, as `engine vote` reads it, once that is published, and only a quote that fails both is paged as
//! false and, with a challenger, challenged (`challenge`). A source it does not record is reported unchecked.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use alloy::primitives::Address;
use anyhow::Context;
use engine_core::types::{MarketId, Millis};
use tracing::{debug, error, info, warn};

use self::challenge::{Opened, Standing};
use self::check::{First, Rules, Second, Suspect};
use self::state::{Kept, KeptFile};
use self::tail::{Logged, Tail};
use crate::clock::Clock;
use crate::config::VenuesSection;
use crate::custody::BlockRef;
use crate::metrics::{MarketLabel, SourceLabel, WatchQuoteMetrics};
use crate::vote::decide::PUBLICATION_MARGIN_MS;
use crate::vote::sources::Sources;
use crate::watch::WatchConfig;
use crate::watch::availability::chain::AvailabilityChain;
use crate::watch::prove::account::Account;

mod challenge;
mod check;
mod config;
mod record;
mod recorder;
mod state;
mod tail;

pub use self::config::{QuoteChallenger, QuotesSection};
pub(crate) use self::record::{Record, SeriesKey};
pub(crate) use self::recorder::Recorder;

/// The bytes of the copy one poll reads at most.
const READ_BUDGET: u64 = 64 << 20;
/// How long past a quote's window the watcher waits for its connections' books before it checks the quote.
const SETTLE_MS: Millis = 2_000;
/// How long a source the watcher does not record stays paged after its last unchecked quote.
const UNRECORDED_QUIET_MS: Millis = 600_000;

/// The quote check's state.
pub(crate) struct Watch {
    vote: Address,
    copy: PathBuf,
    venues: VenuesSection,
    record: Arc<Mutex<Record>>,
    recorder: Recorder,
    sources: Sources,
    tail: Tail,
    clock: Arc<dyn Clock>,
    metrics: WatchQuoteMetrics,
    challenger: Option<Account>,
    /// The rule set read at the last poll that read one.
    rules: Option<Rules>,
    /// The quotes read from the copy whose windows have not yet closed, in log order.
    waiting: VecDeque<Logged>,
    /// The quotes the record found outside, waiting for the published history or a challenge.
    suspects: Vec<Suspect>,
    kept: KeptFile,
    /// The false quotes paged, each until it is challenged or can no longer be.
    paged: BTreeSet<(u64, MarketId, String)>,
    /// Each source the watcher does not record that a logged quote named, by market, with when it last did.
    unrecorded: BTreeMap<(MarketId, String), Millis>,
    /// The largest distance checked so far, by market.
    largest: BTreeMap<MarketId, i64>,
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
    /// The check `section` describes within `cfg`: its connections opened, its kept suspects taken back.
    /// Error cases:
    /// - the node config, a key file or the kept file cannot be read, or the history's clients cannot be built
    /// - the challenger's key file cannot be read, or names another section's account (`config::account`)
    pub(crate) fn open(cfg: &WatchConfig, section: &QuotesSection) -> anyhow::Result<Self> {
        let challenger = section.challenger.as_ref().map(|c| config::account(cfg, c)).transpose()?;
        let Ground { venues, markets, clock, copy } = Ground::of(cfg, section)?;
        let retention = Millis::try_from(section.retention.as_millis()).context("quotes.retention")?;
        let record = Arc::new(Mutex::new(Record::new(retention)));
        let recorder = Recorder::start(section, (venues.clone(), markets), record.clone(), clock.clone())?;
        let kept = KeptFile::in_dir(&cfg.data_dir);
        let suspects = kept.load()?.suspects;
        Ok(Self {
            vote: section.price_vote,
            copy,
            venues,
            record,
            recorder,
            sources: Sources::open(&section.sources).context("quotes.sources")?,
            tail: Tail::default(),
            clock,
            metrics: WatchQuoteMetrics::default(),
            challenger,
            rules: None,
            waiting: VecDeque::new(),
            suspects,
            kept,
            paged: BTreeSet::new(),
            unrecorded: BTreeMap::new(),
            largest: BTreeMap::new(),
        })
    }

    /// Counts in `metrics` from now on: the registry the watcher serves.
    pub(crate) fn count_in(&mut self, metrics: WatchQuoteMetrics) {
        self.metrics = metrics;
    }

    /// One poll's work at the agreed block `observed`, its time in seconds, over the vault's postings `postings`: the
    /// copy read on, the rule set read, each quote whose window has closed checked against the record, each suspect
    /// whose history is published checked on it, and each false quote paged and challenged.
    /// Error cases:
    /// - the copy or the kept file cannot be read or written, or a connection task ended
    pub(crate) async fn step(
        &mut self,
        chain: &impl AvailabilityChain,
        observed: (BlockRef, u64),
        postings: &[u64],
    ) -> anyhow::Result<()> {
        anyhow::ensure!(self.recorder.running(), "a venue connection of the quote check ended");
        let read = self.tail.read(&self.copy, READ_BUDGET)?;
        for spec in read.listings {
            self.recorder.listed(spec);
        }
        self.waiting.extend(read.quotes);
        match challenge::rules(chain, observed.0, self.vote).await {
            Ok(rules) => self.rules = Some(rules),
            Err(e) => warn!("the price vote's rule set cannot be read: {e:#}"),
        }
        let Some(rules) = self.rules.clone() else { return Ok(()) };
        let before = self.suspects.len();
        self.check_closed(&rules);
        self.check_published(chain, observed, postings).await;
        self.assert_unrecorded();
        if self.suspects.len() != before || !self.suspects.is_empty() {
            self.kept.save(&Kept { suspects: self.suspects.clone() })?;
        }
        Ok(())
    }

    /// Checks each waiting quote whose window closed `SETTLE_MS` ago against the record.
    fn check_closed(&mut self, rules: &Rules) {
        let now = self.clock.now_ms();
        while let Some(logged) = self.waiting.front() {
            if now < rules.window(logged.quote.ts).to.saturating_add(SETTLE_MS) {
                break;
            }
            let logged = self.waiting.pop_front().expect("a front");
            let class = self.tail.class_at(logged.market, logged.seq);
            let first = check::first(&self.record.lock().expect("the record's lock"), &logged, class, rules);
            self.count(&logged, first, now);
        }
    }

    /// Counts what the first check of `logged` found at `now`, and keeps a suspect.
    fn count(&mut self, logged: &Logged, first: First, now: Millis) {
        let market = MarketLabel { market: logged.market };
        let source = || SourceLabel { market: logged.market, source: logged.quote.source.clone() };
        let difference = match first {
            First::Unrecorded => {
                self.metrics.unchecked.get_or_create(&source()).inc();
                self.unrecorded.insert((logged.market, logged.quote.source.clone()), now);
                return;
            }
            First::NoBook | First::NoClass => {
                debug!(seq = logged.seq, market = logged.market, source = logged.quote.source, "unchecked: {first:?}");
                self.metrics.unchecked.get_or_create(&source()).inc();
                return;
            }
            First::Inside { difference_bps } => difference_bps,
            First::Outside { difference_bps, suspect } => {
                info!(
                    seq = suspect.seq,
                    market = suspect.market,
                    source = suspect.source,
                    mid = suspect.mid,
                    record = ?suspect.record,
                    "a logged quote lies outside the watcher's own record of its source: it is checked on the \
                     source's published history once that is published"
                );
                self.suspects.push(suspect);
                difference_bps
            }
        };
        self.metrics.checked.get_or_create(&market).inc();
        let distance = difference.saturating_abs();
        #[expect(clippy::cast_precision_loss, reason = "a distance in basis points, far inside f64's integers")]
        self.metrics.difference_bps.get_or_create(&market).observe(distance as f64);
        let largest = self.largest.entry(logged.market).or_default();
        if distance > *largest {
            *largest = distance;
            self.metrics.largest_difference_bps.get_or_create(&market).set(distance);
        }
    }

    /// Checks each suspect whose window's history is published by the agreed block's time, and pages and challenges
    /// each that it finds false; a suspect the chain shows challenged or settled is let go.
    async fn check_published(&mut self, chain: &impl AvailabilityChain, observed: (BlockRef, u64), postings: &[u64]) {
        let time_ms = Millis::try_from(observed.1).unwrap_or(Millis::MAX).saturating_mul(1_000);
        let mut left = Vec::new();
        for suspect in std::mem::take(&mut self.suspects) {
            if time_ms < suspect.window_to.saturating_add(PUBLICATION_MARGIN_MS) {
                left.push(suspect);
                continue;
            }
            match self.settle(chain, observed, postings, &suspect).await {
                Ok(true) => {}
                Ok(false) => left.push(suspect),
                Err(e) => {
                    warn!(seq = suspect.seq, market = suspect.market, "a suspect quote's check failed: {e:#}");
                    left.push(suspect);
                }
            }
        }
        self.suspects = left;
    }

    /// Checks `suspect` on the published history and, if false, pages it and challenges it; whether it is settled.
    /// Error cases:
    /// - the history or the chain cannot be read, or the challenge fails
    async fn settle(
        &mut self,
        chain: &impl AvailabilityChain,
        observed: (BlockRef, u64),
        postings: &[u64],
        suspect: &Suspect,
    ) -> anyhow::Result<bool> {
        let key = (suspect.seq, suspect.market, suspect.source.clone());
        if !self.paged.contains(&key) {
            match check::second(&self.sources, &self.venues, suspect).await? {
                Second::Outside(reference) => self.page(suspect, &reference),
                Second::Inside(reference) => {
                    info!(
                        seq = suspect.seq,
                        market = suspect.market,
                        source = suspect.source,
                        ?reference,
                        "a quote outside the watcher's record lies within its source's published history"
                    );
                    return Ok(true);
                }
                Second::Unjudged(why) => {
                    warn!(
                        seq = suspect.seq,
                        market = suspect.market,
                        source = suspect.source,
                        "a quote outside the watcher's record cannot be checked on published history: {why}"
                    );
                    return Ok(true);
                }
            }
            self.paged.insert(key.clone());
        }
        let resolve = |suspect: &Suspect, how: &str| {
            info!(
                alert_resolved = "watch_quote_false",
                seq = suspect.seq,
                market = suspect.market,
                source = suspect.source,
                "{how}"
            );
        };
        match challenge::standing(chain, observed, self.vote, postings, suspect).await? {
            Standing::Uncovered => Ok(false),
            Standing::Settled(checkpoint) => {
                resolve(suspect, &format!("the checkpoint at {checkpoint} over the false quote is past its window"));
                self.paged.remove(&key);
                Ok(true)
            }
            Standing::Taken(checkpoint) => {
                resolve(suspect, &format!("the false quote is challenged in the checkpoint at {checkpoint}"));
                self.paged.remove(&key);
                Ok(true)
            }
            Standing::Open { checkpoint, .. } => {
                let Some(account) = &self.challenger else { return Ok(false) };
                match challenge::open(chain, observed.0, (self.vote, account), checkpoint, suspect).await? {
                    Opened::Landed => {
                        self.metrics.challenges.get_or_create(&MarketLabel { market: suspect.market }).inc();
                        info!(
                            seq = suspect.seq,
                            market = suspect.market,
                            source = suspect.source,
                            checkpoint,
                            "the watcher challenged the false quote"
                        );
                        Ok(false)
                    }
                    Opened::Refused { balance, bond } => {
                        warn!(alert = "watch_quote_challenge_refused", seq = suspect.seq, market = suspect.market,
                            source = suspect.source, %balance, %bond,
                            "the chain refuses the watcher's challenge of a false quote: the challenger holds \
                             {balance} USDC base units for a bond of {bond}");
                        Ok(false)
                    }
                }
            }
        }
    }

    /// Pages `suspect` as false: both its source's record and its published history put it outside its tolerance.
    fn page(&self, suspect: &Suspect, reference: &crate::vote::sources::Reference) {
        error!(
            alert = "watch_quote_false",
            seq = suspect.seq,
            market = suspect.market,
            source = suspect.source,
            "the log holds a quote of {} from {} at {} that lies outside both the watcher's record, {} to {}, and \
             the source's published history, {} to {}, by more than {} bps",
            suspect.mid,
            suspect.source,
            suspect.ts,
            suspect.record.0,
            suspect.record.1,
            reference.lo,
            reference.hi,
            suspect.tolerance_bps
        );
    }

    /// Pages each source the watcher does not record that a logged quote named in the last `UNRECORDED_QUIET_MS`, and
    /// resolves those quiet longer.
    fn assert_unrecorded(&mut self) {
        let now = self.clock.now_ms();
        self.unrecorded.retain(|(market, source), last| {
            if now.saturating_sub(*last) > UNRECORDED_QUIET_MS {
                info!(alert_resolved = "watch_source_unchecked", market, source, "no unchecked quote from the source");
                return false;
            }
            warn!(
                alert = "watch_source_unchecked",
                market, source, "the log holds quotes from a source the watcher does not record, which it cannot check"
            );
            true
        });
    }
}

impl<C: crate::watch::chain::WatchChain + AvailabilityChain> crate::watch::Watcher<'_, C> {
    /// The quote check's part of a poll, at the agreed block the poll read, over the postings its scan and its open
    /// postings name; none once a poll's read failed.
    /// Error cases:
    /// - the copy or the kept file cannot be read or written, or a venue connection's task ended (`Watch::step`)
    pub(crate) async fn quotes(&mut self) -> anyhow::Result<()> {
        let (Some(quotes), Some(observed)) = (self.quotes.as_mut(), self.observed) else { return Ok(()) };
        let mut postings: BTreeSet<u64> = self.scan.events().iter().map(|event| event.seq).collect();
        postings.extend(self.open_postings.keys().map(|(seq, _)| *seq));
        let postings: Vec<u64> = postings.into_iter().collect();
        quotes.step(&self.chain, observed, &postings).await
    }

    /// Counts the quote check's work in `metrics`, which a test reads.
    #[cfg(test)]
    pub(crate) fn count_quotes_in(&mut self, metrics: WatchQuoteMetrics) {
        if let Some(quotes) = self.quotes.as_mut() {
            quotes.count_in(metrics);
        }
    }
}
