//! Provider backfill: seeding the marks cache from a provider's historical bars before the log has
//! depth of its own. Coinbase's public candles serve crypto without a key; Massive's aggregates
//! serve forex, futures and stocks, and Alpaca's bars serve shares, each with the key its feed
//! connection uses. The config pins each endpoint to the provider's own domain over TLS. Seeded
//! buckets carry `seeded_from_provider` provenance, and a log mark re-labels its bucket, so a
//! client can weigh seeded history against what the public log proves.
//!
//! A futures market's history before the log is shifted by the roll gaps that the provider's minute closes give,
//! not by the adjustments the log records. Once the log has recorded a roll, that history can sit above or below the
//! log's prices by the difference of the two measurements. Nothing the engine trades on reads seeded buckets, and
//! each says where it came from (`roll.rs`).

use std::collections::BTreeMap;
use std::time::Duration;

use crate::config::{BackfillSection, Depths, FeedsSection, Venue};
use crate::history::marks::Resolution;
use crate::history::marks::run::{BATCH, FLUSH_EVERY, Live, write_freezes};
use crate::history::marks::store::{Seed, Store};
use anyhow::{Context, ensure};
use engine_core::Fixed;
use engine_core::types::{MarketId, Millis};

/// Marks an error as the cache's own: a write that failed may have left tagged rows in host-readable
/// pages, so the backfill's retry loop must not carry on under the same run key, and the marks task
/// stops instead.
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

/// The source and listing `market` backfills from: its own, or its underlying's for a knock-out market, which
/// no feed quotes and whose index is its underlying's.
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

/// What a market's instrument is, which decides the endpoint that serves its bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Crypto,
    Forex,
    Futures,
    Stock,
}

/// A market's backfill source: the venue, the venue's own name for the instrument and what kind of
/// instrument it is. A futures market's symbol is one of its contracts: the contracts it was
/// priced from come from its listing (`Listing`).
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub venue: Venue,
    pub symbol: String,
    pub kind: Kind,
}

impl Source {
    /// A crypto market on Coinbase.
    #[cfg(test)]
    pub fn coinbase(symbol: &str) -> Self {
        Self { venue: Venue::Coinbase, symbol: symbol.to_owned(), kind: Kind::Crypto }
    }
}

/// One provider candle: the bucket start and its OHLC.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Candle {
    pub ts: Millis,
    pub open: Fixed,
    pub high: Fixed,
    pub low: Fixed,
    pub close: Fixed,
}

/// The markets a config's feeds can backfill, one source per market: Coinbase's candles for its
/// crypto, Alpaca's bars for a share its connection quotes, and Massive's aggregates for what its
/// forex, futures and stocks connections quote, in that order of preference. A vendor counts only
/// with a backfill section and the key its connection uses, so a share falls to Massive's stock bars
/// only when no Alpaca key serves it.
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
            // A futures market lists one symbol a contract; its first stands for the market.
            let better = chosen.get(&s.market).is_none_or(|held| preference(conn.venue) < preference(held.venue));
            if better {
                chosen.insert(s.market, source);
            }
        }
    }
    chosen
}

/// Seeds the stretches of every backfillable resolution of `market` that the cache lacks of its depth from its
/// provider, paging back from `now` — the engine's admitted time, never the host clock — and pacing requests. While
/// fetching, and between pages, it drains live samples into `buffered`, flushing at `BATCH` or the one-second
/// deadline — a slow page cannot overflow the queue and drop marks, and cannot delay a quiet
/// market's newest mark past the same second it would flush without a backfill. Returns how many
/// buckets were added. A fetch failure stops the seeding with nothing recorded as complete: a
/// later run inserts the missing rows over the ones already there.
/// Error cases:
/// - a page fetch fails, or the store rejects a seed or a flush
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

/// Fetches every backfillable resolution of `market`, whole, as `seed_market` does into an empty cache, but writes
/// nothing.
/// Error cases:
/// - a page fetch fails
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

/// Fetches the stretches `lacking` names of `market`, writing nothing.
/// Error cases:
/// - a page fetch fails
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

/// The resolutions `venue` backfills, with the depth the config asks of each; none for a venue the
/// config has no backfill for.
pub(crate) fn depths(cfg: &BackfillSection, venue: Venue) -> Vec<(Resolution, Duration)> {
    let Some((m1, h1, d1)): Option<Depths> = cfg.depths(venue) else { return Vec::new() };
    vec![(Resolution::M1, m1), (Resolution::H1, h1), (Resolution::D1, d1)]
}

/// One resolution's Coinbase seed rows for `market` over the ranges it lacks, paged and paced, calling `between` as
/// the fetch makes progress.
/// Error cases:
/// - a page fetch fails, the ranges are over the page bound, or `between` fails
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
            // A conforming endpoint answers within the window; a bucket past `now` is the
            // endpoint's noise, not history, and is never seeded.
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
        // The run loop's service between pages too, for the last page of a resolution and
        // the pace itself.
        between()?;
    }
    Ok(rows)
}

/// How often a backfill receives the queue while a freeze's copy is written.
const FREEZE_POLL: Duration = Duration::from_millis(5);

/// The run loop's live-sample service, shared with a backfill's slow fetches: drain the queue
/// into the buffer, and flush at the batch or the one-second deadline, so a quiet market's
/// newest mark reaches the cache within the same second it would without a backfill running. A
/// daily snapshot's freeze is written here, after the samples before it, so a backfill of minutes
/// does not hold its snapshot's anchors past the writer's wait; the copy is written on a thread of
/// its own while the queue is received into the buffer, so the sequencer's queue never fills and
/// drops a sample, as the run loop's freeze does.
/// Error cases:
/// - the store rejects the flush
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
        // The copy takes as long as the cache's size sets: the runtime moves its other tasks off this worker meanwhile.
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
