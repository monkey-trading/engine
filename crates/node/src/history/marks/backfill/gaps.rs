//! What a backfill requests: the stretches of each resolution's depth that the cache does not hold.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::Context;
use engine_core::types::Millis;

use crate::history::marks::store::Coverage;
use crate::history::marks::{Resolution, Retentions};

/// The oldest and newest bucket a cache holds for one market at one resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub oldest: Millis,
    pub newest: Millis,
    /// Whether any of its buckets came from a provider. A retention and the log's own marks erase this at a series, so
    /// whether a market was fetched before is read across its series.
    pub seeded: bool,
}

/// What a cache holds of one market, by resolution; a resolution with no bucket is absent.
pub type Held = BTreeMap<Resolution, Span>;

/// The time ranges, each from its first bucket's start to its last, that one resolution lacks of its depth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lacking {
    pub resolution: Resolution,
    /// The depth asked of the resolution, held to its retention.
    pub depth: Millis,
    /// Newest first.
    pub ranges: Vec<(Millis, Millis)>,
    /// Whether the provider is expected to answer with bars: this is the market's first fetch, or the stretch is its
    /// whole depth, so an answer with none is a plan or a ticker the provider does not serve.
    pub expects_bars: bool,
}

/// The ranges `resolution` lacks of the `depth` before `now`, given what the cache `held` of it: the stretch from the
/// newest bucket held to `now` once a whole bucket past it has gone by, and the stretch from `depth` before `now` up
/// to the oldest bucket held, unless that reaches within a bucket of it. A cache that holds nothing within the depth
/// lacks the whole of it. `first` is whether the market has no provider-seeded bucket at any resolution, which makes
/// a gap's answer with no bars a refusal too.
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
    // The newest bucket held may have been cut short when it was written, and a seed never replaces a bucket, so the
    // stretch starts past it and runs to the bucket still forming.
    if now.saturating_sub(held.newest) >= 2 * width {
        ranges.push((held.newest + width, now));
    }
    if held.oldest > wanted + width {
        ranges.push((wanted, held.oldest - width));
    }
    Lacking { resolution, depth, ranges, expects_bars: first }
}

/// What each resolution of `depths` lacks, given what the cache `held`, each depth held to its resolution's retention,
/// which prunes what lies past it; a resolution that lacks nothing is left out.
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

/// `ranges` joined where they overlap or touch, oldest first.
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

/// Whether a cache holding `held` lacks any of what `covers` records a backfill as covering, as of `now`.
/// Error cases:
/// - a depth that does not fit in milliseconds
pub(crate) fn lacks(held: &Held, covers: &Coverage, now: Millis) -> anyhow::Result<bool> {
    let ms = |ms: Millis| Duration::from_millis(u64::try_from(ms).unwrap_or_default());
    let (m1, h1, d1) = covers.depths;
    let depths = [(Resolution::M1, ms(m1)), (Resolution::H1, ms(h1)), (Resolution::D1, ms(d1))];
    let (s1, m1, h1, d1) = covers.retentions;
    Ok(!plan(held, &depths, Some(Retentions { s1, m1, h1, d1 }), now)?.is_empty())
}
