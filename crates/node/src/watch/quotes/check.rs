//! This module makes the two checks of a logged quote, each under `PriceVote`'s current rule set.
//!
//! A rule set gives each quote a window, which spans a number of seconds on either side of the quote's time. The rule
//! set also gives each asset class a tolerance, in basis points. A quote's tolerance is the one for its market's asset
//! class.
//!
//! - The first check compares the quote with the watcher's own record of its source within the window (`first`).
//! - The second check runs only for a quote that the first check finds outside. The second check compares the quote
//!   with the venue's published history, read in the same way as `engine vote` reads it, once that history is
//!   published (`second`).
//!
//! A quote that both checks find outside is false. The watcher pages a false quote and, with a challenger, challenges
//! it. The first check also measures each quote's distance from the book that the record gives at the quote's time.
//! The checker counts that distance in the `engine_watch_quote*` metrics.
//!
//! A quote that the first check finds outside is a suspect. A suspect stores the asset class that it was judged under,
//! and its window and tolerance.
//!
//! At every poll, the current rule set gives the suspect a window and a tolerance by that class (`rebase`). The earlier
//! verdicts stand while the window and the tolerance stay the same, whatever the rule set's version. A new rule set
//! therefore clears them only when it moves the window or the tolerance. The same version with other terms also clears
//! them. A reorganisation of the chain can put other terms under the same version.
//!
//! A suspect whose verdicts are cleared is judged again on a range of the record over its window:
//!
//! - Under the window that the first check judged, that range is the one that the first check stored
//!   (`Suspect::record`). The record itself may not hold that window, because the record starts empty at each start
//!   and drops old books.
//! - Under a new window, the range is the one that the record holds over the new window. When the record holds no
//!   book of the new window, the first check counts as not made, and the suspect does not stand (`Rebased::Unjudged`).
//!   The published history alone therefore never finds a quote false.
//!
//! The checked copy that holds the quote can give its market another asset class. The suspect is then judged again
//! under that class (`reclass`). A class change always clears the earlier verdicts.
//!
//! Clearing the verdicts clears the suspect's `paged` and `refused` flags. They stay clear until both checks find the
//! suspect false again.
//!
//! This module only judges. The checker (`checker`) reads the published history, follows each suspect and sends the
//! challenges.

use engine_core::fixed::Fixed;
use engine_core::types::{AssetClass, Millis};
use serde::{Deserialize, Serialize};

use crate::config::VenuesSection;
use crate::vote::chain::Answer;
use crate::vote::decide::{Named, PUBLICATION_MARGIN_MS, judge};
use crate::vote::sources::{Product, Reference, Sources, Window, product_of};
use crate::watch::quotes::judged::CheckpointId;
use crate::watch::quotes::record::{Record, SeriesKey};
use crate::watch::quotes::tail::Logged;

/// The number of basis points in one, 10,000.
const BPS: i128 = 10_000;
/// The parts of the nearer end of the record's range in which a distance outside the range is ranked, one trillion.
/// Quotes a fraction of a basis point apart therefore rank apart.
const TRILLION: i128 = 1_000_000_000_000;

/// A rule set of `PriceVote`. It holds the seconds that a quote's window spans on either side of the quote's time.
/// It also holds each asset class's tolerance in basis points, in the engine's `AssetClass` order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Rules {
    pub version: u64,
    pub window_secs: u32,
    pub tolerance_bps: [u16; 8],
}

/// What the first check found of a logged quote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum First {
    /// No connection of the watcher quotes the source for the market and contract.
    Unrecorded,
    /// The record holds no book of the source in the quote's window.
    NoBook,
    /// No listing in the watcher's copy gives the market an asset class.
    NoClass,
    /// Within the tolerance of the record's range. `difference_bps` is the quote's distance from the book at the
    /// quote's time. It is `None` when the record gives no book at that time.
    Inside { difference_bps: Option<i64> },
    /// More than the tolerance outside the record's range.
    Outside { difference_bps: Option<i64>, suspect: Box<Suspect> },
}

/// A quote that the watcher's record finds outside its tolerance, waiting for the venue's published history or for its
/// challenge. It holds what a challenge names, what the first check saw, and what has happened to the quote since.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Suspect {
    pub seq: u64,
    pub market: u32,
    pub source: String,
    /// The mid as the log spells it. A challenge names the mid in this form.
    pub mid: String,
    pub ts: u64,
    pub contract: Option<String>,
    /// The market's asset class at the quote's seq. The class selects the quote's tolerance from any rule set.
    pub class: AssetClass,
    /// The version of the rule set that gave the window and the tolerance.
    pub rules_version: u64,
    pub window_from: Millis,
    pub window_to: Millis,
    pub tolerance_bps: u16,
    /// The lowest and the highest mid that the record held in the window.
    pub record: (String, String),
    /// The agreed block's time, in seconds, at the poll that found the suspect.
    pub found_at: u64,
    #[serde(default)]
    pub progress: Progress,
}

/// What has happened to a suspect since the first check found it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Progress {
    /// The lowest and the highest price of the published history, which put the quote outside under the suspect's
    /// rule set. It is `None` until the second check finds the quote outside.
    pub history: Option<(String, String)>,
    /// When the watcher last asked for the published history, by the watcher's clock. It is `None` before the first
    /// request.
    pub history_tried_ms: Option<Millis>,
    /// Whether the quote is false. While it is, `watch_quote_false` is raised for the quote's market and source.
    pub paged: bool,
    /// Whether the chain rejects the watcher's challenge of the quote. While it does, `watch_quote_challenge_refused`
    /// is raised for the quote's market and source.
    pub refused: bool,
    /// The checkpoint that covers the quote, once the watcher finds one that the judge agreed.
    pub covered: Option<CheckpointId>,
    /// The id of the challenge of the quote that a read last showed open. The id tells a vote's end apart from a
    /// challenge that was undone.
    pub challenge: Option<u64>,
    /// The vote's count of challenges at the latest block, read right before the watcher sent its challenge of the
    /// quote. Each read advances it to the last id that the read looked through. It is stored until a read finds the
    /// challenge's id, or has looked through every id that the vote counts. A challenge sent before a restart that
    /// lost its landing is therefore found among the ids after this count.
    pub challenges_before: Option<u64>,
    /// When the watcher's own challenge of the quote landed, by the agreed block's time in seconds. It is stored until
    /// a read shows the challenge.
    pub landed: Option<u64>,
    /// When a read first showed the quote challenged or decided, by the agreed block's time in seconds.
    pub taken_since: Option<u64>,
    /// Whether the watcher has warned that no checkpoint has covered the quote for an hour.
    pub uncovered_warned: bool,
    /// A check's finding that the suspect should end, made while the copy could not yet say the suspect's class. The
    /// suspect ends in that way once the copy gives that class. Until then, the suspect goes no further, unless the
    /// rule set's version, the suspect's window or its tolerance moves first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends: Option<Deferred>,
    /// The version of the rule set that the last false-quote line named (`alerts::page`). It is `None` until that line
    /// is first logged. A paged suspect whose current version differs logs the line again, once the copy confirms the
    /// quote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logged_rules: Option<u64>,
    /// Whether the last check of the published history could not judge the quote. The quote then counts as unchecked
    /// once, when the copy confirms that the suspect ends (`Checker::decided`). Judging the suspect again on the record
    /// clears the flag.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unjudged: bool,
}

/// A check's finding that a suspect should end, stored while the copy cannot say the suspect's class.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Deferred {
    /// The version of the rule set that the check judged the suspect under. The finding stands only while that version
    /// is current, and gives the suspect the window and the tolerance that the suspect stores (`Suspect::same_terms`).
    /// A reorganisation of the chain can put other terms under the same version.
    pub rules: u64,
    /// Why the suspect should end.
    pub how: String,
}

/// What the second check found of a suspect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Second {
    /// More than the tolerance outside the published range. The quote is false.
    Outside(Reference),
    /// Within the tolerance of the published range.
    Inside(Reference),
    /// The history cannot judge the quote. The source has no product for the market, the watcher does not read the
    /// venue, or the window holds no published price.
    Unjudged(&'static str),
}

/// What the current rule set, or another asset class, makes of a suspect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rebased {
    /// The suspect's window and tolerance are those it already had.
    Unchanged,
    /// The suspect's window, tolerance or class moved, and the record's range over its window still puts the quote
    /// outside. The published history judges the quote again. Until both checks find it false, its `paged` and
    /// `refused` flags stay clear.
    Moved,
    /// The record puts the quote within the new tolerance.
    Inside,
    /// The suspect's window moved, and the record holds no book of the new window. The first check therefore counts as
    /// not made, and the suspect does not stand. A suspect whose mid or stored range does not parse is also unjudged.
    Unjudged,
}

impl Rules {
    /// Returns the window of a quote whose time is `ts`.
    pub(crate) fn window(&self, ts: Millis) -> Window {
        let half = Millis::from(self.window_secs) * 1_000;
        Window { from: ts.saturating_sub(half), to: ts.saturating_add(half) }
    }

    /// Returns the tolerance of `class`, in basis points.
    pub(crate) fn tolerance(&self, class: AssetClass) -> u16 {
        self.tolerance_bps[class as usize]
    }
}

impl Suspect {
    /// Returns whether `rules` gives the quote the window and the tolerance that the suspect stores.
    pub(crate) fn same_terms(&self, rules: &Rules) -> bool {
        let ts = Millis::try_from(self.ts).unwrap_or(Millis::MAX);
        rules.window(ts) == self.window() && rules.tolerance(self.class) == self.tolerance_bps
    }

    /// Returns the quote's window.
    pub(crate) fn window(&self) -> Window {
        Window { from: self.window_from, to: self.window_to }
    }

    /// Returns when the history of the quote's window counts as published, by the agreed block's time in
    /// milliseconds. That time is `PUBLICATION_MARGIN_MS` after the window's end.
    pub(crate) fn published_at(&self) -> Millis {
        self.window_to.saturating_add(PUBLICATION_MARGIN_MS)
    }

    /// Returns the quote in the form in which a challenge and the voters name it.
    pub(crate) fn named(&self) -> Named {
        Named {
            seq: self.seq,
            market: self.market,
            source: self.source.clone(),
            mid: self.mid.clone(),
            ts: self.ts,
            contract: self.contract.clone().unwrap_or_default(),
        }
    }

    /// Returns the record's key of the quote.
    fn key(&self) -> SeriesKey {
        SeriesKey { source: self.source.clone(), market: self.market, contract: self.contract.clone() }
    }
}

/// Runs the first check of `logged` against `record`, under `rules` and `class`, the market's asset class at the
/// quote's seq. A suspect that the check finds records `found_at`, the agreed block's time in seconds.
pub(crate) fn first(
    record: &Record,
    logged: &Logged,
    class: Option<AssetClass>,
    rules: &Rules,
    found_at: u64,
) -> First {
    let key = key_of(logged);
    if !record.records(&key) {
        return First::Unrecorded;
    }
    let window = rules.window(logged.quote.ts);
    let Some(seen) = record.seen(&key, window, logged.quote.ts) else { return First::NoBook };
    let Some(class) = class else { return First::NoClass };
    let mid = logged.quote.mid;
    let difference_bps = seen.at.map(|at| difference_bps(mid, at));
    let tolerance_bps = rules.tolerance(class);
    match judge(mid, (seen.lo, seen.hi), tolerance_bps) {
        (Answer::Outside, _) => First::Outside {
            difference_bps,
            suspect: Box::new(Suspect {
                seq: logged.seq,
                market: logged.market,
                source: logged.quote.source.clone(),
                mid: mid.to_string(),
                ts: u64::try_from(logged.quote.ts).expect("a quote whose time the engine refuses is not checked"),
                contract: logged.quote.contract.clone(),
                class,
                rules_version: rules.version,
                window_from: window.from,
                window_to: window.to,
                tolerance_bps,
                record: (seen.lo.to_string(), seen.hi.to_string()),
                found_at,
                progress: Progress::default(),
            }),
        },
        _ => First::Inside { difference_bps },
    }
}

/// Moves `suspect` onto `rules`. Returns `Rebased::Unchanged` when `rules` gives the quote the suspect's own window and
/// tolerance, whatever its version. Otherwise rebuilds the window and the tolerance by the suspect's class, which also
/// moves the publication time. Then judges the suspect again on a range of the record over its window (`rejudge`).
///
/// The terms are compared even under the suspect's own version. A reorganisation of the chain can put other terms under
/// the same version.
///
/// A suspect whose window or tolerance moved is judged again on the published history. Until then, its `paged` and
/// `refused` flags stay clear.
pub(crate) fn rebase(record: &Record, suspect: &mut Suspect, rules: &Rules) -> Rebased {
    suspect.rules_version = rules.version;
    if suspect.same_terms(rules) {
        return Rebased::Unchanged;
    }
    let ts = Millis::try_from(suspect.ts).unwrap_or(Millis::MAX);
    rejudge(record, suspect, (rules.window(ts), rules.tolerance(suspect.class)))
}

/// Judges `suspect` again on `record` under `rules`. Rebuilds its window and tolerance by its class, whether or not
/// they moved. A check made under another rule set does not stand, nor does one made under other terms of the same
/// version. The suspect is judged in the same way as one that `rebase` moves.
pub(crate) fn recheck(record: &Record, suspect: &mut Suspect, rules: &Rules) -> Rebased {
    let ts = Millis::try_from(suspect.ts).unwrap_or(Millis::MAX);
    suspect.rules_version = rules.version;
    rejudge(record, suspect, (rules.window(ts), rules.tolerance(suspect.class)))
}

/// Moves `suspect` onto `class`, the asset class that the checked copy holding its quote gives its market at its seq.
/// Rebuilds its tolerance from `rules`, which is the suspect's own rule set. Then judges it again in the same way as a
/// suspect that `rebase` moves.
pub(crate) fn reclass(record: &Record, suspect: &mut Suspect, rules: &Rules, class: AssetClass) -> Rebased {
    suspect.class = class;
    let tolerance_bps = rules.tolerance(class);
    rejudge(record, suspect, (suspect.window(), tolerance_bps))
}

/// Gives `suspect` the window `window` and the tolerance `tolerance_bps`, and withdraws what the checks found of it.
/// Then judges it again on a range of the record over the window. Where that range still puts the quote outside, stores
/// the range in `Suspect::record`.
///
/// When `window` is the suspect's own window, the range is the one that the first check stored. The record may not
/// hold that window, because it starts empty at each start and drops old books. When `window` is a new window, the
/// range is the one that `record` holds over it.
///
/// Returns `Rebased::Unjudged` when the window is new and `record` holds no book of it. Also returns
/// `Rebased::Unjudged` when the suspect's mid or its stored range does not parse.
fn rejudge(record: &Record, suspect: &mut Suspect, (window, tolerance_bps): (Window, u16)) -> Rebased {
    // The stored range is the record's range over the suspect's own window. It says nothing of another window.
    let stored = (window == suspect.window()).then(|| suspect.record.clone());
    (suspect.window_from, suspect.window_to, suspect.tolerance_bps) = (window.from, window.to, tolerance_bps);
    // The earlier verdicts do not stand under the new window or tolerance. Both checks must find the quote false
    // again.
    let progress = &mut suspect.progress;
    (progress.history, progress.paged, progress.refused, progress.unjudged) = (None, false, false, false);
    let ts = Millis::try_from(suspect.ts).unwrap_or(Millis::MAX);
    let range = match stored {
        Some((lo, hi)) => lo.parse::<Fixed>().ok().zip(hi.parse::<Fixed>().ok()),
        None => record.seen(&suspect.key(), window, ts).map(|seen| (seen.lo, seen.hi)),
    };
    let (Ok(mid), Some((lo, hi))) = (suspect.mid.parse::<Fixed>(), range) else { return Rebased::Unjudged };
    if judge(mid, (lo, hi), tolerance_bps).0 != Answer::Outside {
        return Rebased::Inside;
    }
    suspect.record = (lo.to_string(), hi.to_string());
    Rebased::Moved
}

/// Returns how far `suspect`'s quote lies outside the record's range, as the first check saw it, in trillionths of the
/// nearer end. Quotes a fraction of a basis point apart therefore rank apart. Returns 0 for a quote within the range.
/// A quote whose mid or range does not parse counts as at the edge, and also returns 0. A quote too far to scale, or
/// whose nearer end is zero or less, counts as furthest and returns `i128::MAX`.
pub(crate) fn outside(suspect: &Suspect) -> i128 {
    let parse = |text: &str| text.parse::<Fixed>().ok();
    let (Some(mid), Some(lo), Some(hi)) = (parse(&suspect.mid), parse(&suspect.record.0), parse(&suspect.record.1))
    else {
        return 0;
    };
    let (gap, base) = match mid {
        mid if mid < lo => (lo.raw().checked_sub(mid.raw()), lo.raw()),
        mid if mid > hi => (mid.raw().checked_sub(hi.raw()), hi.raw()),
        _ => return 0,
    };
    if base <= 0 {
        return i128::MAX;
    }
    gap.and_then(|gap| gap.checked_mul(TRILLION)).map_or(i128::MAX, |scaled| scaled / base)
}

/// Returns the product whose published history the second check of `suspect` reads, from the products that `venues`
/// gives the suspect's source. Returns `Second::Unjudged` when the source has no product for the market. Also returns
/// `Second::Unjudged` when `sources` does not read the product's venue.
pub(crate) fn history_of(sources: &Sources, venues: &VenuesSection, suspect: &Suspect) -> Result<Product, Second> {
    let Some(product) = product_of(venues, &suspect.source, suspect.market, suspect.contract.as_deref()) else {
        return Err(Second::Unjudged("no product of the source for the market"));
    };
    if !sources.reads(product.venue) {
        return Err(Second::Unjudged("a venue whose history the watcher does not read"));
    }
    Ok(product)
}

/// Runs the second check of `suspect` on `reference`, the published range that its window holds. `reference` is
/// `None` when the window holds no published price, and the check then returns `Second::Unjudged`.
/// Error cases:
/// - The suspect's mid does not parse.
pub(crate) fn second(suspect: &Suspect, reference: Option<Reference>) -> anyhow::Result<Second> {
    let Some(reference) = reference else { return Ok(Second::Unjudged("no published price in the window")) };
    let mid: Fixed = suspect.mid.parse().map_err(|e| anyhow::anyhow!("a suspect's mid {}: {e}", suspect.mid))?;
    Ok(match judge(mid, (reference.lo, reference.hi), suspect.tolerance_bps) {
        (Answer::Outside, _) => Second::Outside(reference),
        _ => Second::Inside(reference),
    })
}

/// Returns the record's key of `logged`'s quote.
pub(crate) fn key_of(logged: &Logged) -> SeriesKey {
    SeriesKey { source: logged.quote.source.clone(), market: logged.market, contract: logged.quote.contract.clone() }
}

/// Returns how far `mid` lies from `at`, in whole basis points of `at`, signed. Returns 0 when `at` is zero. Returns
/// `i64::MAX` when the distance does not fit an `i64`.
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
