//! This module runs the provider backfill, which seeds the marks cache from a provider's historical bars before the
//! log has depth of its own.
//!
//! Three providers serve the backfill:
//!
//! - Coinbase's public candles serve crypto markets, without a key.
//! - Massive's aggregates serve forex, futures and stocks, with the key that Massive's feed connection uses.
//! - Alpaca's bars serve shares, with the key that Alpaca's feed connection uses.
//!
//! The config pins each endpoint to the provider's own domain over TLS. Seeded buckets carry the
//! `seeded_from_provider` provenance, and a log mark re-labels its bucket. A client can therefore weigh seeded
//! history against what the public log proves.
//!
//! A futures market's history before the log is shifted by the engine's current adjustment less the roll gaps that the
//! provider's minute closes give. The earlier adjustments that the log records are not used. Once the log has
//! recorded a roll, that history can sit above or below the log's prices. The difference is the one between the
//! provider's gap at the roll and the gap that the engine measured on its own quotes. Nothing that the engine trades
//! on reads seeded buckets, and each bucket states where it came from.
//!
//! This module does not read the providers' wire formats. `candles`, `massive` and `alpaca` read them.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::config::{BackfillSection, Depths, FeedsSection, Venue};
use crate::history::marks::Resolution;
use crate::history::marks::run::{BATCH, FLUSH_EVERY, Live, write_freezes};
use crate::history::marks::store::{Seed, Store};
use anyhow::{Context, ensure};
use engine_core::Fixed;
use engine_core::types::{MarketId, Millis};

/// Marks an error as the cache's own. A write that failed may have left tagged rows in pages that the host can read.
/// The backfill's retry loop therefore must not continue under the same run key, and the marks task stops instead.
#[derive(Debug)]
pub(super) struct StoreFault;

impl std::fmt::Display for StoreFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the marks cache rejected a write")
    }
}

mod alpaca;
mod candles;
mod gaps;
mod massive;
mod plan;
mod roll;
mod vendor;

pub use candles::Candles;
pub use gaps::{Held, Lacking, Span};
pub(crate) use gaps::{lacks, plan as lacking_plan};
pub use plan::Listing;
pub(crate) use plan::listings;
pub use vendor::{Keys, Providers};

use candles::{MAX_PAGES, PAGE_PACE, windows_between};

/// Returns the source and listing that `market` backfills from. A market uses its own source and listing when it has
/// them. Otherwise, a knock-out market uses its underlying's. No feed quotes a knock-out market, and its index is its
/// underlying's. Returns `None` when neither the market nor its underlying has both a source and a listing.
pub(crate) fn resolve<'a>(
    sources: &'a BTreeMap<MarketId, Source>,
    listings: &'a BTreeMap<MarketId, Listing>,
    market: MarketId,
) -> Option<(&'a Source, &'a Listing)> {
    let own = sources.get(&market).zip(listings.get(&market));
    own.or_else(|| {
        let underlying = listings.get(&market)?.underlying?;
        sources.get(&underlying).zip(listings.get(&underlying))
    })
}

/// The kind of a market's instrument, which decides the endpoint that serves its bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Crypto,
    Forex,
    Futures,
    Stock,
}

/// A market's backfill source. It holds the venue, the venue's own name for the instrument, and the instrument's
/// kind. A futures market's symbol is one of its contracts. The contracts that the market was priced from come from
/// its listing, `Listing`.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub venue: Venue,
    pub symbol: String,
    pub kind: Kind,
}

impl Source {
    /// Returns the source of a crypto market on Coinbase.
    #[cfg(test)]
    pub fn coinbase(symbol: &str) -> Self {
        Self { venue: Venue::Coinbase, symbol: symbol.to_owned(), kind: Kind::Crypto }
    }
}

/// One provider candle, with the bucket start and its OHLC prices.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Candle {
    pub ts: Millis,
    pub open: Fixed,
    pub high: Fixed,
    pub low: Fixed,
    pub close: Fixed,
}

/// Returns the markets that a config's feeds can backfill, with one source for each market. The sources, in order of
/// preference, are:
///
/// - Coinbase's candles, for its crypto markets;
/// - Alpaca's bars, for a share that Alpaca's connection quotes;
/// - Massive's aggregates, for what Massive's forex, futures and stocks connections quote.
///
/// A vendor counts only when it has a backfill section and the key that its connection uses. A share therefore falls
/// to Massive's stock bars only when no Alpaca key serves it. The map is empty when the feeds name no venues.
pub fn sources(feeds: &FeedsSection, cfg: &BackfillSection, keys: &Keys) -> BTreeMap<MarketId, Source> {
    let Some(venues) = &feeds.venues else { return BTreeMap::new() };
    let served = |venue: Venue| match venue {
        Venue::Coinbase => true,
        Venue::Massive => cfg.massive.is_some() && keys.massive.is_some(),
        Venue::Alpaca => cfg.alpaca.is_some() && keys.alpaca.is_some(),
        _ => false,
    };
    let preference = |venue: Venue| match venue {
        Venue::Coinbase => 0,
        Venue::Alpaca => 1,
        _ => 2,
    };
    let mut chosen: BTreeMap<MarketId, Source> = BTreeMap::new();
    for conn in venues.connections.iter().filter(|conn| served(conn.venue)) {
        let kind = match (conn.venue, reqwest::Url::parse(&conn.url.replacen("wss://", "https://", 1)).ok()) {
            (Venue::Coinbase, _) => Kind::Crypto,
            (Venue::Alpaca, _) => Kind::Stock,
            (_, Some(url)) if url.path() == "/forex" => Kind::Forex,
            (_, Some(url)) if url.path() == "/futures" => Kind::Futures,
            (_, Some(url)) if url.path() == "/stocks" => Kind::Stock,
            _ => continue,
        };
        for s in &conn.symbols {
            let source = Source { venue: conn.venue, symbol: s.symbol.clone(), kind };
            // A futures market lists one symbol for each contract, and its first symbol stands for the market.
            let better = chosen.get(&s.market).is_none_or(|held| preference(conn.venue) < preference(held.venue));
            if better {
                chosen.insert(s.market, source);
            }
        }
    }
    chosen
}

/// Seeds, from `market`'s provider, the stretches of each backfillable resolution that the cache lacks of its depth.
/// Returns how many buckets were added.
///
/// The fetch measures each depth back from `now`. `now` is the engine's admitted time, never the host clock. The fetch
/// paces its requests.
///
/// While fetching, and between pages, the function drains live samples into `live`'s buffer. It flushes them at `BATCH`
/// or at the one-second deadline. A slow page therefore keeps the queue draining. While a freeze's copy is written,
/// the live samples wait for the copy, as `service_live` describes.
///
/// A fetch failure stops the seeding, with nothing recorded as complete. A later run inserts the missing rows over
/// the ones already there.
/// Error cases:
/// - the store cannot read what it holds of the market
/// - a depth does not fit in milliseconds
/// - the venue has no client
/// - a page fetch fails
/// - the ranges need more pages than the limit allows
/// - a futures market has no listing to follow
/// - a roll's gap cannot be measured
/// - on the Massive and Alpaca path, the deepest series expects bars and the provider answers with no bar in the
///   market's hours for it
/// - `massive::bars` or `alpaca::bars` fails in a case that its documentation lists
/// - servicing the live samples fails, as `service_live` lists
/// - the store rejects a seed
pub async fn seed_market(
    providers: &Providers,
    source: &Source,
    market: MarketId,
    (cfg, listing): (&BackfillSection, &Listing),
    now: Millis,
    store: &mut Store,
    live: &mut Live,
) -> anyhow::Result<usize> {
    let held = store.held(market).context(StoreFault)?;
    let lacking = gaps::plan(&held, &depths(cfg, source.venue), Some(store.retentions()), now)?;
    if source.venue != Venue::Coinbase {
        let rows =
            plan::rows(providers, (source, listing), (market, &lacking), now, || service_live(live, store)).await?;
        return store.seed(&rows, now).context(StoreFault);
    }
    let mut seeded = 0;
    for lacking in &lacking {
        let rows = fetch_rows(providers, source, (market, lacking), now, || service_live(live, store)).await?;
        seeded += store.seed(&rows, now).context(StoreFault)?;
    }
    Ok(seeded)
}

/// Fetches every backfillable resolution of `market` whole, in the same way as `seed_market` fetches it for an empty
/// cache, but writes nothing. Each depth is fetched as the config asks for it. No retention limits it.
/// Error cases:
/// - a depth does not fit in milliseconds
/// - as for `fetch_lacking`
#[cfg(test)]
pub async fn fetch_market(
    providers: &Providers,
    source: &Source,
    market: MarketId,
    (cfg, listing): (&BackfillSection, &Listing),
    now: Millis,
) -> anyhow::Result<Vec<Seed>> {
    let lacking = gaps::plan(&Held::new(), &depths(cfg, source.venue), None, now)?;
    fetch_lacking(providers, source, market, listing, &lacking, now).await
}

/// Fetches the stretches of `market` that `lacking` lists, and writes nothing.
/// Error cases:
/// - the venue has no client
/// - a page fetch fails
/// - the ranges need more pages than the limit allows
/// - a futures market has no listing to follow
/// - a roll's gap cannot be measured
/// - on the Massive and Alpaca path, the deepest series expects bars and the provider answers with no bar in the
///   market's hours for it
/// - `massive::bars` or `alpaca::bars` fails in a case that its documentation lists
pub async fn fetch_lacking(
    providers: &Providers,
    source: &Source,
    market: MarketId,
    listing: &Listing,
    lacking: &[Lacking],
    now: Millis,
) -> anyhow::Result<Vec<Seed>> {
    if source.venue != Venue::Coinbase {
        return plan::rows(providers, (source, listing), (market, lacking), now, || Ok(())).await;
    }
    let mut rows = Vec::new();
    for lacking in lacking {
        rows.extend(fetch_rows(providers, source, (market, lacking), now, || Ok(())).await?);
    }
    Ok(rows)
}

/// Returns the resolutions that `venue` backfills, with the depth that the config asks for at each. Returns an empty
/// list for a venue that the config has no backfill for.
pub(crate) fn depths(cfg: &BackfillSection, venue: Venue) -> Vec<(Resolution, Duration)> {
    let Some((m1, h1, d1)): Option<Depths> = cfg.depths(venue) else { return Vec::new() };
    vec![(Resolution::M1, m1), (Resolution::H1, h1), (Resolution::D1, d1)]
}

/// Returns one resolution's Coinbase seed rows for `market` over the ranges that it lacks, paged and paced. The
/// function calls `between` as the fetch makes progress.
/// Error cases:
/// - the source's venue is not Coinbase
/// - a page fetch fails
/// - the ranges need more pages than the limit allows
/// - `between` fails
async fn fetch_rows(
    providers: &Providers,
    source: &Source,
    (market, lacking): (MarketId, &Lacking),
    now: Millis,
    mut between: impl FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<Vec<Seed>> {
    ensure!(source.venue == Venue::Coinbase, "{} is read by the vendors' backfill", source.venue.name());
    let (candles, resolution) = (&providers.coinbase, lacking.resolution);
    let pages: Vec<_> =
        lacking.ranges.iter().flat_map(|&(from, to)| windows_between(from, to, resolution.ms())).collect();
    ensure!(
        pages.len() <= MAX_PAGES,
        "the {resolution:?} depth asks for {} pages, over the {MAX_PAGES}-page bound",
        pages.len()
    );
    let mut rows = Vec::new();
    for (start, end) in pages {
        let granularity = (resolution.ms() / 1_000) as u32;
        for candle in
            candles.fetch_with(&source.symbol, granularity, start, end, Some(FLUSH_EVERY), &mut between).await?
        {
            // A conforming endpoint answers within the window. A bucket past `now` is the endpoint's noise, not
            // history, and it is never seeded.
            if candle.ts > now {
                continue;
            }
            rows.push(Seed {
                market,
                resolution,
                ts: resolution.bucket(candle.ts),
                open: candle.open,
                high: candle.high,
                low: candle.low,
                close: candle.close,
            });
        }
        tokio::time::sleep(PAGE_PACE).await;
        // Service the live samples between pages too, in the same way as the run loop. This call also covers the last
        // page of a resolution and the pause itself.
        between()?;
    }
    Ok(rows)
}

/// How often a backfill receives from the queue while a freeze's copy is written, every 5 milliseconds.
const FREEZE_POLL: Duration = Duration::from_millis(5);

/// Services the live samples while a backfill holds the task. The function drains the queue into the buffer, and
/// flushes at the batch size or the one-second deadline. Samples received while a freeze's copy is written are not
/// flushed until the copy ends.
///
/// A daily snapshot's freeze is written here, after the samples before it. The copy is written on a thread of its own
/// while the queue is received into the buffer, in the same way as the run loop's freeze. The sequencer's queue
/// therefore keeps draining during the copy.
/// Error cases:
/// - the store rejects a flush
/// - the freeze's thread panics
/// - the samples after a freeze cannot be written
fn service_live(live: &mut Live, store: &mut Store) -> anyhow::Result<()> {
    while let Ok(report) = live.samples.try_recv() {
        live.take(report);
    }
    if !live.freezes.is_empty() {
        store.observe(&live.buffered).context(StoreFault)?;
        live.buffered.clear();
        let freezes = std::mem::take(&mut live.freezes);
        let write = || {
            std::thread::scope(|scope| {
                let copy = scope.spawn(|| write_freezes(store, freezes));
                while !copy.is_finished() {
                    while let Ok(report) = live.samples.try_recv() {
                        live.take(report);
                    }
                    std::thread::sleep(FREEZE_POLL);
                }
                copy.join().map_err(|_| anyhow::anyhow!("the marks freeze's thread panicked"))?
            })
        };
        // The copy takes as long as the cache's size requires. On a multi-thread runtime, the runtime moves its other
        // tasks off this worker meanwhile. On another runtime, the copy blocks the runtime.
        let flavor = tokio::runtime::Handle::try_current().map(|runtime| runtime.runtime_flavor());
        match flavor {
            Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(write),
            _ => write(),
        }
        .context(StoreFault)?;
        live.flushed_at = tokio::time::Instant::now();
    }
    if !live.buffered.is_empty() && (live.buffered.len() >= BATCH || live.flushed_at.elapsed() >= FLUSH_EVERY) {
        store.observe(&live.buffered).context(StoreFault)?;
        live.buffered.clear();
        live.flushed_at = tokio::time::Instant::now();
    }
    Ok(())
}

#[cfg(test)]
mod gaps_tests;
#[cfg(test)]
mod gaps_vendor_tests;
#[cfg(test)]
mod market_tests;
#[cfg(test)]
mod paging_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod vendor_tests;
