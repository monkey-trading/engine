//! This module plans what a backfill requests, so that the backfill fetches only what the cache lacks. For each
//! resolution, it plans the stretch after the newest bucket that the cache holds and the stretch before the oldest,
//! within the resolution's depth. It reads only the oldest and the newest bucket, so a gap between them is not
//! planned. A backfill then fetches those stretches. A futures market's backfill also fetches the bars that measure
//! its roll gaps, as the `plan` module describes.
//!
//! This module does not fetch anything. `marks::backfill` fetches the stretches that this module plans.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::Context;
use engine_core::types::Millis;

use crate::history::marks::store::Coverage;
use crate::history::marks::{Resolution, Retentions};

/// The oldest and newest bucket that a cache holds for one market at one resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub oldest: Millis,
    pub newest: Millis,
    /// Whether any of the span's buckets came from a provider. A retention and the log's own marks can erase this
    /// evidence from one series. Whether a market was fetched before is therefore read across all of its series.
    pub seeded: bool,
}

/// What a cache holds of one market, by resolution. A resolution with no bucket is absent.
pub type Held = BTreeMap<Resolution, Span>;

/// The time ranges that one resolution lacks of its depth. A range that ends before the present runs from its first
/// bucket's start to its last bucket's start. A range that runs to the present ends at `now`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lacking {
    pub resolution: Resolution,
    /// The depth asked of the resolution, in milliseconds, limited to its retention.
    pub depth: Millis,
    /// The ranges, newest first. Each end of a range is a time in milliseconds since the epoch.
    pub ranges: Vec<(Millis, Millis)>,
    /// Whether the provider is expected to answer with bars. Bars are expected in two cases:
    ///
    /// - the fetch is the market's first;
    /// - the stretch is the whole depth.
    ///
    /// An answer with no bars may then show a subscription plan or a ticker that the provider does not serve. Only the
    /// Massive and Alpaca path rejects such an answer. It checks only the deepest series that the backfill requests, in
    /// `plan::first_served`. The Coinbase path does not read this field.
    pub expects_bars: bool,
}

/// Returns the ranges that `resolution` lacks of the `depth` before `now`, given what the cache `held` of it. There
/// are two possible ranges:
///
/// - the stretch from the bucket after the newest held to `now`, once that bucket has wholly gone by;
/// - the stretch from the bucket that holds `depth` before `now` to the bucket before the oldest held, unless that
///   start is within a bucket of the oldest.
///
/// A cache that holds nothing within the depth lacks the whole depth. `first` is whether the market has no
/// provider-seeded bucket at any resolution. When `first` is set, the returned `Lacking` expects bars for a gap too.
pub(super) fn lacking(
    held: Option<&Span>,
    resolution: Resolution,
    depth: Millis,
    (now, first): (Millis, bool),
) -> Lacking {
    let (width, wanted) = (resolution.ms(), resolution.bucket(now.saturating_sub(depth)));
    let Some(held) = held.filter(|held| held.newest >= wanted) else {
        return Lacking { resolution, depth, ranges: vec![(wanted, now)], expects_bars: true };
    };
    let mut ranges = Vec::new();
    // The newest bucket held may have been cut short when it was written, and a seed never replaces a bucket. The
    // stretch therefore starts past the newest bucket and runs to the bucket still forming.
    if now.saturating_sub(held.newest) >= 2 * width {
        ranges.push((held.newest + width, now));
    }
    if held.oldest > wanted + width {
        ranges.push((wanted, held.oldest - width));
    }
    Lacking { resolution, depth, ranges, expects_bars: first }
}

/// Returns what each resolution of `depths` lacks, given what the cache `held`. Each depth is limited to its
/// resolution's retention, which prunes what lies past it. This limit applies only when `retentions` is given. With
/// `None`, no retention limits a depth. A resolution that lacks nothing is left out.
/// Error cases:
/// - a depth that does not fit in milliseconds
pub(crate) fn plan(
    held: &Held,
    depths: &[(Resolution, Duration)],
    retentions: Option<Retentions>,
    now: Millis,
) -> anyhow::Result<Vec<Lacking>> {
    let first = !held.values().any(|span| span.seeded);
    let mut wanted = Vec::new();
    for (resolution, depth) in depths {
        let depth = Millis::try_from(depth.as_millis()).context("backfill depth")?;
        let depth = retentions.and_then(|r| r.of_resolution(*resolution)).map_or(depth, |keep| depth.min(keep));
        let lacking = lacking(held.get(resolution), *resolution, depth, (now, first));
        if !lacking.ranges.is_empty() {
            wanted.push(lacking);
        }
    }
    Ok(wanted)
}

/// Returns `ranges` joined where they overlap or touch, oldest first.
pub(super) fn merged(mut ranges: Vec<(Millis, Millis)>) -> Vec<(Millis, Millis)> {
    ranges.sort_unstable();
    let mut joined: Vec<(Millis, Millis)> = Vec::new();
    for (start, end) in ranges {
        match joined.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => joined.push((start, end)),
        }
    }
    joined
}

/// Returns whether a cache holding `held` lacks any of what `covers` records a backfill as covering, as of `now`.
/// Error cases:
/// - a depth that does not fit in milliseconds
pub(crate) fn lacks(held: &Held, covers: &Coverage, now: Millis) -> anyhow::Result<bool> {
    let ms = |ms: Millis| Duration::from_millis(u64::try_from(ms).unwrap_or_default());
    let (m1, h1, d1) = covers.depths;
    let depths = [(Resolution::M1, ms(m1)), (Resolution::H1, ms(h1)), (Resolution::D1, ms(d1))];
    let (s1, m1, h1, d1) = covers.retentions;
    Ok(!plan(held, &depths, Some(Retentions { s1, m1, h1, d1 }), now)?.is_empty())
}
