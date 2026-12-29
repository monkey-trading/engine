//! The two checks of a logged quote, each by the rule set `PriceVote` holds in force: the window either side of the
//! quote's time and the tolerance of the market's asset class. The first compares the quote with the watcher's own
//! record of its source within the window; the second, only for a quote the first finds outside, compares it with the
//! venue's published history, read as `engine vote` reads it, once that history is published. A quote both find
//! outside is false: the watcher pages it and, with a challenger, challenges it.

use engine_core::fixed::Fixed;
use engine_core::types::{AssetClass, Millis};
use serde::{Deserialize, Serialize};

use super::record::{Record, SeriesKey};
use super::tail::Logged;
use crate::config::VenuesSection;
use crate::vote::chain::Answer;
use crate::vote::decide::judge;
use crate::vote::sources::{Reference, Sources, Window, product_of};

/// Basis points in one.
const BPS: i128 = 10_000;

/// A rule set of `PriceVote`: the seconds either side of a quote's time its window spans, and each asset class's
/// tolerance in basis points, in the engine's `AssetClass` order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Rules {
    pub version: u64,
    pub window_secs: u32,
    pub tolerance_bps: [u16; 8],
}

impl Rules {
    /// The window of `ts`, a quote's time.
    pub(crate) fn window(&self, ts: Millis) -> Window {
        let half = Millis::from(self.window_secs) * 1_000;
        Window { from: ts.saturating_sub(half), to: ts.saturating_add(half) }
    }

    /// The tolerance of `class`.
    pub(crate) fn tolerance(&self, class: AssetClass) -> u16 {
        self.tolerance_bps[class as usize]
    }
}

/// What the first check found of a logged quote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum First {
    /// No connection of the watcher's quotes the source for the market.
    Unrecorded,
    /// The record holds no book of the source in the quote's window.
    NoBook,
    /// No listing the watcher's copy holds gives the market an asset class.
    NoClass,
    /// Within the tolerance of the record's range; `difference_bps` is the quote's distance from the book at its time.
    Inside { difference_bps: i64 },
    /// More than the tolerance outside the record's range.
    Outside { difference_bps: i64, suspect: Suspect },
}

/// A quote the watcher's record finds outside its tolerance, waiting for the venue's published history: what a
/// challenge names, and what the first check saw.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Suspect {
    pub seq: u64,
    pub market: u32,
    pub source: String,
    /// The mid as the log spells it, which a challenge names.
    pub mid: String,
    pub ts: u64,
    pub contract: Option<String>,
    pub rules_version: u64,
    pub window_from: Millis,
    pub window_to: Millis,
    pub tolerance_bps: u16,
    /// The least and greatest mid the record held in the window.
    pub record: (String, String),
}

impl Suspect {
    /// The quote's window.
    pub(crate) fn window(&self) -> Window {
        Window { from: self.window_from, to: self.window_to }
    }
}

/// What the second check found of a suspect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Second {
    /// More than the tolerance outside the published range: the quote is false.
    Outside(Reference),
    /// Within the tolerance of the published range.
    Inside(Reference),
    /// The history cannot judge it: no product of the source for the market, a venue the watcher does not read, or no
    /// published price in the window.
    Unjudged(&'static str),
}

/// The first check of `logged`, by `rules` and the market's asset class at its seq, `class`, against `record`.
pub(crate) fn first(record: &Record, logged: &Logged, class: Option<AssetClass>, rules: &Rules) -> First {
    let key = key_of(logged);
    if !record.records(&key) {
        return First::Unrecorded;
    }
    let window = rules.window(logged.quote.ts);
    let Some(seen) = record.seen(&key, window, logged.quote.ts) else { return First::NoBook };
    let Some(class) = class else { return First::NoClass };
    let mid = logged.quote.mid;
    let difference_bps = seen.at.map_or(0, |at| difference_bps(mid, at));
    let tolerance_bps = rules.tolerance(class);
    match judge(mid, (seen.lo, seen.hi), tolerance_bps) {
        (Answer::Outside, _) => First::Outside {
            difference_bps,
            suspect: Suspect {
                seq: logged.seq,
                market: logged.market,
                source: logged.quote.source.clone(),
                mid: mid.to_string(),
                ts: u64::try_from(logged.quote.ts).unwrap_or_default(),
                contract: logged.quote.contract.clone(),
                rules_version: rules.version,
                window_from: window.from,
                window_to: window.to,
                tolerance_bps,
                record: (seen.lo.to_string(), seen.hi.to_string()),
            },
        },
        _ => First::Inside { difference_bps },
    }
}

/// The second check of `suspect` on the published history `sources` reads, for the product `venues` gives the source.
/// Error cases:
/// - the venue's history cannot be read now
pub(crate) async fn second(sources: &Sources, venues: &VenuesSection, suspect: &Suspect) -> anyhow::Result<Second> {
    let Some(product) = product_of(venues, &suspect.source, suspect.market, suspect.contract.as_deref()) else {
        return Ok(Second::Unjudged("no product of the source for the market"));
    };
    if !sources.reads(product.venue) {
        return Ok(Second::Unjudged("a venue whose history the watcher does not read"));
    }
    let Some(reference) = sources.reference(&product, suspect.window()).await? else {
        return Ok(Second::Unjudged("no published price in the window"));
    };
    let mid: Fixed = suspect.mid.parse().map_err(|e| anyhow::anyhow!("a suspect's mid {}: {e}", suspect.mid))?;
    Ok(match judge(mid, (reference.lo, reference.hi), suspect.tolerance_bps) {
        (Answer::Outside, _) => Second::Outside(reference),
        _ => Second::Inside(reference),
    })
}

/// The record's key of `logged`'s quote.
pub(crate) fn key_of(logged: &Logged) -> SeriesKey {
    SeriesKey { source: logged.quote.source.clone(), market: logged.market, contract: logged.quote.contract.clone() }
}

/// How far `mid` lies from `at`, in whole basis points of `at`, signed; the most an `i64` holds when it is past that.
fn difference_bps(mid: Fixed, at: Fixed) -> i64 {
    let base = at.raw();
    if base == 0 {
        return 0;
    }
    let scaled = mid.raw().checked_sub(base).and_then(|gap| gap.checked_mul(BPS));
    scaled.map_or(i64::MAX, |scaled| i64::try_from(scaled / base).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests;
