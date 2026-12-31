//! This module runs the provider backfill of a member while it follows.
//!
//! The member holds no enclave key while it follows, so it cannot write the cache's authenticated rows. The candles
//! it fetches, however, need nothing from its turn. A task therefore fetches what the cache lacks of each listed
//! market's depth while the member follows. The task stores the rows of each market that it fetches completely, and
//! `Following::finish` returns them. The marks task later seeds them with the rest of the member's history.
//!
//! The first answer after the member's start holds a market's depth where the staged rows and the earlier cache's
//! imported rows together cover it. The fetch plans only the gaps around the earlier cache, and the start drops that
//! cache's rows when they fail verification. A market left short is backfilled after the start, and the cache's
//! readers do not wait for it.
//!
//! This module does not write the cache. `marks::store::catch_up` seeds the staged rows once the member's node starts.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use engine_core::Engine;
use engine_core::types::{MarketId, Millis};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::{info, warn};

use crate::config::{BackfillSection, NodeConfig};
use crate::history::marks::Retentions;
use crate::history::marks::backfill::{
    self, Listing, Providers, Source, fetch_lacking, lacking_plan, listings, sources,
};
use crate::history::marks::run::coverage;
use crate::history::marks::store::{Coverage, Seed, held_in_file};
use crate::node::marks::prior_cache;
use crate::node::secrets::Delivered;

/// How often the task looks for a listed market still to fetch, every 10 seconds, or every 20 milliseconds in tests.
/// Each look fetches at most one market. The 34 launch markets therefore take at least 34 looks, which is nearly six
/// minutes. That is short beside the time a member follows between its daily turns. The pace is the same as the
/// operator's backfill (`BACKFILL_EVERY` in `run.rs`). Within a fetch, `PAGE_PACE` paces Coinbase's requests, and each
/// plan's `requests_per_minute` paces a vendor's requests.
const EVERY: Duration = if cfg!(test) { Duration::from_millis(20) } else { Duration::from_secs(10) };
/// How long after a failed fetch the market is tried again, 300 seconds, or 200 milliseconds in tests. Each failure
/// logs `marks_backfill_failed`, so the alert is logged at most once every five minutes for each market. The alert
/// router pages once while the failures repeat within its quiet period, which is 15 minutes in production
/// (`episode_quiet`). A retry under that period therefore pages once for a market that keeps failing. A plan's
/// per-minute rate limit (HTTP 429) has also refilled several times by the retry. The operator's backfill waits the
/// same time (`RETRY_AFTER` in `run.rs`), as the alerts runbook states.
const RETRY_AFTER: Duration = if cfg!(test) { Duration::from_millis(200) } else { Duration::from_secs(300) };

/// One market's completed fetch, as its marker in the cache records it.
#[derive(Debug)]
pub(crate) struct Done {
    pub market: MarketId,
    pub source: Source,
    pub at: Millis,
    pub coverage: Coverage,
}

/// The provider history fetched while following, for whole markets only. A market fetched only part way is dropped.
#[derive(Debug, Default)]
pub(crate) struct Staged {
    pub rows: Vec<Seed>,
    pub done: Vec<Done>,
}

#[derive(Default)]
struct Shared {
    /// The markets that the replica lists, the replica's time and each market's listing. The replica's time is the
    /// timestamp, in milliseconds since the epoch, that the fetch anchors on. A time of 0 means that no command has
    /// applied yet.
    listing: (Vec<MarketId>, Millis, BTreeMap<MarketId, Listing>),
    staged: Staged,
}

/// The fetch running while a member follows.
pub(crate) struct Following {
    shared: Arc<Mutex<Shared>>,
    task: JoinHandle<()>,
}

impl Following {
    /// Starts the fetch that `cfg` asks for, with the keys that `delivered` holds. Returns `None` when the backfill is
    /// off. It also returns `None` when no feed maps to a provider.
    /// Error cases:
    /// - a provider client or the retentions cannot be built
    pub(crate) fn start(cfg: &NodeConfig, delivered: Option<&Delivered>) -> anyhow::Result<Option<Self>> {
        let marks = cfg.history.marks.as_ref();
        let Some(backfill) = marks.and_then(|marks| marks.backfill.clone()).filter(|backfill| backfill.enabled) else {
            return Ok(None);
        };
        let keys = delivered.map(|delivered| delivered.backfill_keys(&cfg.feeds)).unwrap_or_default();
        let sources = sources(&cfg.feeds, &backfill, &keys);
        if sources.is_empty() {
            return Ok(None);
        }
        let providers = Providers::new(&backfill, keys)?;
        let cache = prior_cache(&cfg.history.dir);
        Ok(Some(Self::spawn(providers, backfill, sources, Retentions::of(marks)?, cache)))
    }

    /// Spawns the fetch task. `cache` is the marks cache that an earlier turn left, and its span shows what the fetch
    /// need not fetch. It is `None` when no earlier cache exists, and the fetch then plans the whole depth.
    fn spawn(
        providers: Providers,
        cfg: BackfillSection,
        sources: BTreeMap<MarketId, Source>,
        r: Retentions,
        cache: Option<PathBuf>,
    ) -> Self {
        let shared = Arc::<Mutex<Shared>>::default();
        let task = tokio::spawn(fetch(shared.clone(), providers, cfg, sources, (r, cache)));
        Self { shared, task }
    }

    /// Tells the task which markets `engine`, the replica's engine, lists and what time it has reached.
    pub(crate) fn observe(&self, engine: &Engine) {
        self.list(engine.markets().keys().copied().collect(), engine.now(), listings(engine));
    }

    fn list(&self, markets: Vec<MarketId>, now: Millis, listings: BTreeMap<MarketId, Listing>) {
        self.shared.lock().expect("the staged fetch is never poisoned").listing = (markets, now, listings);
    }

    /// Stops the fetch and returns what it completed. A market that the fetch was part way through is dropped.
    pub(crate) async fn finish(mut self) -> Staged {
        self.task.abort();
        let _ = (&mut self.task).await;
        std::mem::take(&mut self.shared.lock().expect("the staged fetch is never poisoned").staged)
    }
}

impl Drop for Following {
    /// Stops the fetch. A member whose wait is cancelled by a shutdown therefore fetches no more.
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Fetches, once for each listed market that maps to a provider, what the cache lacks of that market. The task
/// fetches one market at a time, and retries a failed market later.
async fn fetch(
    shared: Arc<Mutex<Shared>>,
    providers: Providers,
    cfg: BackfillSection,
    sources: BTreeMap<MarketId, Source>,
    (retentions, cache): (Retentions, Option<PathBuf>),
) {
    let mut retry_at: BTreeMap<MarketId, Instant> = BTreeMap::new();
    // This set holds the markets whose cache lacks nothing. Nothing is staged for them, and the cache's own markers
    // stand.
    let mut held: BTreeSet<MarketId> = BTreeSet::new();
    loop {
        tokio::time::sleep(EVERY).await;
        let next = {
            let shared = shared.lock().expect("the staged fetch is never poisoned");
            let (listed, now, listings) = &shared.listing;
            let waiting = |market: &MarketId| retry_at.get(market).is_some_and(|at| Instant::now() < *at);
            let done = |market: &MarketId| {
                held.contains(market) || shared.staged.done.iter().any(|done| done.market == *market)
            };
            // Until a command has applied, there is no proven time to anchor the windows on.
            listed.iter().filter(|market| *now != 0 && !done(market) && !waiting(market)).find_map(|market| {
                backfill::resolve(&sources, listings, *market)
                    .map(|(source, listing)| (*market, source.clone(), *now, listing.clone()))
            })
        };
        let Some((market, source, now, listing)) = next else { continue };
        let Some(depths) = cfg.depths(source.venue) else { continue };
        let covers = match coverage(depths, retentions) {
            Ok(covers) => covers,
            Err(e) => {
                warn!(alert = "marks_backfill_failed", market, venue = source.venue.name(), "{e:#}");
                retry_at.insert(market, Instant::now() + RETRY_AFTER);
                continue;
            }
        };
        let present = cache.as_deref().map(|path| held_in_file(path, market)).unwrap_or_default();
        let lacking = match lacking_plan(&present, &backfill::depths(&cfg, source.venue), Some(retentions), now) {
            Ok(lacking) => lacking,
            Err(e) => {
                warn!(alert = "marks_backfill_failed", market, venue = source.venue.name(), "{e:#}");
                retry_at.insert(market, Instant::now() + RETRY_AFTER);
                continue;
            }
        };
        if lacking.is_empty() {
            info!(market, venue = source.venue.name(), "the marks cache lacks no provider history, so none is fetched");
            held.insert(market);
            continue;
        }
        match fetch_lacking(&providers, &source, market, &listing, &lacking, now).await {
            Ok(rows) => {
                info!(
                    market,
                    venue = source.venue.name(),
                    rows = rows.len(),
                    "fetched provider history while following"
                );
                let mut shared = shared.lock().expect("the staged fetch is never poisoned");
                shared.staged.rows.extend(rows);
                shared.staged.done.push(Done { market, source, at: now, coverage: covers });
            }
            Err(e) => {
                warn!(alert = "marks_backfill_failed", market, venue = source.venue.name(), "{e:#}");
                retry_at.insert(market, Instant::now() + RETRY_AFTER);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
