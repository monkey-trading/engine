//! This module decides which bars a Massive or Alpaca market requests, and builds the market's buckets from them.
//!
//! A share or a futures market is read as minute bars. The minute bars are fetched once for the deepest series and
//! cut into every series from there. The reason is that a session's edge or a roll falls inside an hour or a day. A
//! forex pair is read as minute bars for its minute series, and as hour bars for its hour and day series, because
//! its sessions are whole hours.
//!
//! A bar outside the market's trading hours is dropped. A series with no bar is left out. A series with no bar fails
//! the market only when it is the deepest series.
//!
//! This module does not fetch bars. `massive` and `alpaca` fetch them.

use std::collections::BTreeMap;

use anyhow::{Context, ensure};
use engine_core::session::Schedule;
use engine_core::types::{MarketId, Millis};

use crate::config::Venue;
use crate::history::marks::Resolution;
use crate::history::marks::backfill::gaps::merged;
use crate::history::marks::backfill::massive::Step;
use crate::history::marks::backfill::roll::{self, GAP_LOOKBACK_MS, Roll};
use crate::history::marks::backfill::vendor::{Providers, Vendor};
use crate::history::marks::backfill::{Candle, Kind, Lacking, Source, alpaca, massive};
use crate::history::marks::store::Seed;

/// The parts of the engine's listing of a market that decide how its bars are read.
#[derive(Clone, Debug)]
pub struct Listing {
    /// A futures market's contracts and the market's position among them.
    pub roll: Option<Roll>,
    /// When the market prices. A bar outside these hours is not history of the market's index.
    pub hours: Schedule,
    /// The market that a knock-out market follows. The knock-out market's history is its underlying's history.
    pub underlying: Option<MarketId>,
}

impl Listing {
    /// Returns the listing of a market that is always open and priced from one instrument.
    #[cfg(test)]
    pub fn always_open() -> Self {
        Self { roll: None, hours: Schedule::AlwaysOpen, underlying: None }
    }
}

/// Returns the listing of each market that `engine` lists.
pub(crate) fn listings(engine: &engine_core::Engine) -> BTreeMap<MarketId, Listing> {
    engine
        .markets()
        .iter()
        .map(|(id, market)| {
            let roll = market.futures.as_ref().map(|futures| Roll {
                contracts: market
                    .spec
                    .contracts
                    .iter()
                    .map(|c| (c.contract.clone(), c.from.timestamp_millis()))
                    .collect(),
                front: futures.contract.clone(),
                adjustment: futures.adjustment,
            });
            let underlying = market.spec.knock_out.map(|knock_out| knock_out.underlying);
            (*id, Listing { roll, hours: market.spec.schedule.clone(), underlying })
        })
        .collect()
}

/// Returns the seed rows of the stretches that `lacking` lists, from `source`'s provider, with none past `now`.
/// Error cases:
/// - a request fails
/// - a futures market has no listing to follow
/// - a roll's gap cannot be measured
/// - the provider answers with no bar in the market's hours for a series of a market it has not seeded before
pub(super) async fn rows(
    providers: &Providers,
    (source, listing): (&Source, &Listing),
    (market, lacking): (MarketId, &[Lacking]),
    now: Millis,
    mut between: impl FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<Vec<Seed>> {
    let vendor = match source.venue {
        Venue::Massive => providers.massive.as_ref(),
        _ => providers.alpaca.as_ref(),
    }
    .context("no backfill client for the venue")?;
    // The providers read a window as half-open. Each range ends at the start of its last bucket, so it is read to the
    // end of that bucket. A range that runs to `now` ends at `now`.
    let windows: Vec<(Resolution, Vec<(Millis, Millis)>)> = lacking
        .iter()
        .map(|lacking| {
            let width = lacking.resolution.ms();
            let ranges = lacking.ranges.iter().map(|&(from, to)| (from, if to >= now { now } else { to + width }));
            (lacking.resolution, ranges.collect())
        })
        .collect();
    let mut seeds = Vec::new();
    if matches!(source.kind, Kind::Futures | Kind::Stock) {
        // Fetch the minute bars of every stretch once, over the joined ranges, and cut them into each series from
        // there.
        let joined = merged(windows.iter().flat_map(|(_, ranges)| ranges.iter().copied()).collect());
        let mut minutes = Vec::new();
        for window in joined {
            minutes.extend(self::minutes(vendor, source, listing, (window, now), &mut between).await?);
        }
        minutes.retain(|bar| listing.hours.is_open(bar.ts));
        for (resolution, ranges) in &windows {
            let within = |bar: &Candle| ranges.iter().any(|&(from, end)| bar.ts >= from && bar.ts < end);
            let bars: Vec<Candle> = minutes.iter().filter(|bar| within(bar)).cloned().collect();
            seeds.extend(aggregate(market, *resolution, now, bars));
        }
        return first_served(source, lacking, seeds);
    }
    for (resolution, ranges) in &windows {
        let step = if *resolution == Resolution::M1 { Step::Minute } else { Step::Hour };
        for &window in ranges {
            let mut bars = massive::bars(vendor, (source.kind, &source.symbol), step, window, &mut between).await?;
            bars.retain(|bar| listing.hours.is_open(bar.ts));
            seeds.extend(aggregate(market, *resolution, now, bars));
        }
    }
    first_served(source, lacking, seeds)
}

/// Returns `seeds`, after checking that the deepest series has a bar when the provider is expected to answer with
/// bars.
/// A shorter series, or a stretch past a cache's newest bucket, may fall wholly in a closure. However, no bars at all,
/// for a market that the provider has not seeded before, show a plan or a ticker that the provider does not serve.
/// Such an answer is not a history of nothing.
/// Error cases:
/// - the deepest series is expected to have bars and has no seed
fn first_served(source: &Source, lacking: &[Lacking], seeds: Vec<Seed>) -> anyhow::Result<Vec<Seed>> {
    let deepest = lacking.iter().max_by_key(|lacking| (lacking.depth, lacking.resolution));
    let Some(deepest) = deepest.filter(|deepest| deepest.expects_bars) else { return Ok(seeds) };
    let resolution = deepest.resolution;
    ensure!(
        seeds.iter().any(|seed| seed.resolution == resolution),
        "{} returned no bars of {} in the market's hours for the {resolution:?} depth",
        source.venue.name(),
        source.symbol
    );
    Ok(seeds)
}

/// Returns the minute bars of a share or a futures market over `window`, oldest first.
/// Error cases:
/// - a request fails
/// - a futures market's listing is unknown
/// - a roll's gap cannot be measured
async fn minutes(
    vendor: &Vendor,
    source: &Source,
    listing: &Listing,
    (window, now): ((Millis, Millis), Millis),
    between: &mut impl FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<Vec<Candle>> {
    match (source.venue, source.kind) {
        (Venue::Massive, Kind::Futures) => futures(vendor, listing, (window, now), between).await,
        (Venue::Massive, kind) => massive::bars(vendor, (kind, &source.symbol), Step::Minute, window, between).await,
        _ => alpaca::bars(vendor, &source.symbol, Step::Minute, window, between).await,
    }
}

/// Returns a futures market's minute bars. Each contract's bars cover the time that the contract held the index, and
/// they are shifted to the engine's index.
/// Error cases:
/// - the market's listing is unknown
/// - a request fails
/// - a roll's gap cannot be measured
async fn futures(
    vendor: &Vendor,
    listing: &Listing,
    ((from, end), now): ((Millis, Millis), Millis),
    between: &mut impl FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<Vec<Candle>> {
    let roll = listing.roll.as_ref().context("the futures market's listing is unknown")?;
    // Read the contracts from the window's start to `now`, because a roll after the window moves the adjustment that
    // applies to the window's bars. The history uses only the window's own bars. For every roll after the window's
    // start, up to `now`, both contracts' bars are also fetched over `GAP_LOOKBACK_MS` before the roll, to measure its
    // gap.
    let (segments, mut parts) = (roll::segments(roll, from, now.max(end)), Vec::new());
    for segment in &segments {
        let window = (segment.from.max(from), segment.to.min(end));
        let bars = match window.0 < window.1 {
            true => {
                massive::bars(vendor, (Kind::Futures, &segment.contract), Step::Minute, window, &mut *between).await?
            }
            false => Vec::new(),
        };
        parts.push((segment.clone(), bars));
    }
    let mut gaps = Vec::new();
    for pair in segments.windows(2) {
        let at = pair[1].from;
        let mut before = Vec::new();
        for contract in [&pair[0].contract, &pair[1].contract] {
            let window = (at - GAP_LOOKBACK_MS, at);
            before.push(massive::bars(vendor, (Kind::Futures, contract), Step::Minute, window, &mut *between).await?);
        }
        gaps.push(roll::gap((&pair[0].contract, &before[0]), (&pair[1].contract, &before[1]), at)?);
    }
    Ok(roll::shift(parts, &gaps, roll.adjustment))
}

/// Returns `bars`, oldest first, as `resolution`'s buckets. Each bucket opens on its first bar, closes on its last
/// bar, and spans their extremes. A bucket past `now` is the endpoint's noise and is left out.
pub(super) fn aggregate(market: MarketId, resolution: Resolution, now: Millis, bars: Vec<Candle>) -> Vec<Seed> {
    let mut buckets: BTreeMap<Millis, Seed> = BTreeMap::new();
    for bar in bars.into_iter().filter(|bar| bar.ts <= now) {
        let ts = resolution.bucket(bar.ts);
        buckets
            .entry(ts)
            .and_modify(|seed| {
                seed.high = seed.high.max(bar.high);
                seed.low = seed.low.min(bar.low);
                seed.close = bar.close;
            })
            .or_insert(Seed { market, resolution, ts, open: bar.open, high: bar.high, low: bar.low, close: bar.close });
    }
    buckets.into_values().collect()
}
