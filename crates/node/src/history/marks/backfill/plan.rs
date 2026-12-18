//! What a Massive or Alpaca market's bars are asked for and built from. A share or a futures market is read
//! as minute bars, fetched once for its deepest series and cut into every series from there, because a
//! session's edge or a roll falls inside an hour or a day; a forex pair is read as minute bars for its minutes and
//! hour bars for its hours and days, its sessions being whole hours. A bar outside the market's trading hours is
//! dropped, and a series with no bar is left out, which fails the market only when its deepest series has none.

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

/// What the engine's listing says of a market that decides how its bars are read.
#[derive(Clone, Debug)]
pub struct Listing {
    /// A futures market's contracts and where it stands in them.
    pub roll: Option<Roll>,
    /// When the market prices: a bar outside its hours is not history of its index.
    pub hours: Schedule,
    /// The market a knock-out market follows: its history is its underlying's.
    pub underlying: Option<MarketId>,
}

impl Listing {
    /// A market that is always open and priced from one instrument.
    #[cfg(test)]
    pub fn always_open() -> Self {
        Self { roll: None, hours: Schedule::AlwaysOpen, underlying: None }
    }
}

/// The listing of each market `engine` lists.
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

/// The seed rows of the stretches `lacking` names, from `source`'s provider, none past `now`.
/// Error cases:
/// - a request fails, a futures market has no listing to follow, a roll's gap cannot be measured, or the
///   provider answers with no bar in the market's hours for a series whose whole depth is asked for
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
    let mut seeds = Vec::new();
    if matches!(source.kind, Kind::Futures | Kind::Stock) {
        // The minute bars of every stretch, fetched once over the ranges joined, and cut into each series from there.
        let joined = merged(lacking.iter().flat_map(|lacking| lacking.ranges.iter().copied()).collect());
        let mut minutes = Vec::new();
        for window in joined {
            minutes.extend(self::minutes(vendor, source, listing, window, &mut between).await?);
        }
        minutes.retain(|bar| listing.hours.is_open(bar.ts));
        for lacking in lacking {
            let within = |bar: &Candle| lacking.ranges.iter().any(|&(from, to)| bar.ts >= from && bar.ts <= to);
            let bars: Vec<Candle> = minutes.iter().filter(|bar| within(bar)).cloned().collect();
            seeds.extend(aggregate(market, lacking.resolution, now, bars));
        }
        return deepest_served(source, lacking, seeds);
    }
    for lacking in lacking {
        let step = if lacking.resolution == Resolution::M1 { Step::Minute } else { Step::Hour };
        for &window in &lacking.ranges {
            let mut bars = massive::bars(vendor, (source.kind, &source.symbol), step, window, &mut between).await?;
            bars.retain(|bar| listing.hours.is_open(bar.ts));
            seeds.extend(aggregate(market, lacking.resolution, now, bars));
        }
    }
    deepest_served(source, lacking, seeds)
}

/// `seeds` once the deepest series is known to have a bar, when its whole depth was asked for: a shorter series, or
/// a stretch of the deepest one, may fall wholly in a closure, but an empty whole depth is a plan or a ticker the
/// provider does not serve, not history of nothing.
/// Error cases:
/// - the deepest series was asked for whole and has no seed
fn deepest_served(source: &Source, lacking: &[Lacking], seeds: Vec<Seed>) -> anyhow::Result<Vec<Seed>> {
    let deepest =
        lacking.iter().max_by_key(|lacking| (lacking.depth, lacking.resolution)).map(|lacking| lacking.resolution);
    let Some(deepest) = deepest else { return Ok(seeds) };
    let whole = lacking.iter().any(|lacking| lacking.resolution == deepest && lacking.whole);
    ensure!(
        !whole || seeds.iter().any(|seed| seed.resolution == deepest),
        "{} returned no bars of {} in the market's hours for the {deepest:?} depth",
        source.venue.name(),
        source.symbol
    );
    Ok(seeds)
}

/// The minute bars of a share or a futures market over `window`, oldest first.
/// Error cases:
/// - a request fails, a futures market's listing is unknown, or a roll's gap cannot be measured
async fn minutes(
    vendor: &Vendor,
    source: &Source,
    listing: &Listing,
    window: (Millis, Millis),
    between: &mut impl FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<Vec<Candle>> {
    match (source.venue, source.kind) {
        (Venue::Massive, Kind::Futures) => futures(vendor, listing, window, between).await,
        (Venue::Massive, kind) => massive::bars(vendor, (kind, &source.symbol), Step::Minute, window, between).await,
        _ => alpaca::bars(vendor, &source.symbol, Step::Minute, window, between).await,
    }
}

/// A futures market's minute bars: each contract's for the time it held the index, shifted to the engine's index.
/// Error cases:
/// - the market's listing is unknown, a request fails, or a roll's gap cannot be measured
async fn futures(
    vendor: &Vendor,
    listing: &Listing,
    (oldest, end): (Millis, Millis),
    between: &mut impl FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<Vec<Candle>> {
    let roll = listing.roll.as_ref().context("the futures market's listing is unknown")?;
    let (segments, mut parts) = (roll::segments(roll, oldest, end), Vec::new());
    for segment in &segments {
        let window = (segment.from, segment.to);
        let bars =
            massive::bars(vendor, (Kind::Futures, &segment.contract), Step::Minute, window, &mut *between).await?;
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

/// `bars`, oldest first, as `resolution`'s buckets: each bucket opens on its first bar, closes on its
/// last, and spans their extremes. A bucket past `now` is the endpoint's noise and is left out.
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
