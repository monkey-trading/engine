//! The two checks of a logged quote, each by `PriceVote`'s current rule set: the window either side of the
//! quote's time and the tolerance of the market's asset class. The first compares the quote with the watcher's own
//! record of its source within the window; the second, only for a quote the first finds outside, compares it with the
//! venue's published history, read as `engine vote` reads it, once that history is published. A quote both find
//! outside is false: the watcher pages it and, with a challenger, challenges it. A suspect keeps the asset class it was
//! judged under, so a later rule set judges it again by that class (`rebase`), until the checked copy that holds its
//! quote gives its market another, under which it is judged again (`reclass`).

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

/// Basis points in one.
const BPS: i128 = 10_000;
/// The parts of the nearer end a distance outside the record is ranked in.
const TRILLION: i128 = 1_000_000_000_000;

/// A rule set of `PriceVote`: the seconds either side of a quote's time its window spans, and each asset class's
/// tolerance in basis points, in the engine's `AssetClass` order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Rules {
    pub version: u64,
    pub window_secs: u32,
    pub tolerance_bps: [u16; 8],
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
    /// Within the tolerance of the record's range; `difference_bps` is the quote's distance from the book at its time,
    /// none when the record holds no book before it.
    Inside { difference_bps: Option<i64> },
    /// More than the tolerance outside the record's range.
    Outside { difference_bps: Option<i64>, suspect: Box<Suspect> },
}

/// A quote the watcher's record finds outside its tolerance, waiting for the venue's published history or its
/// challenge: what a challenge names, what the first check saw, and what has become of it since.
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
    /// The market's asset class at the quote's seq, which picks its tolerance from any rule set.
    pub class: AssetClass,
    /// The rule set the window and the tolerance are of.
    pub rules_version: u64,
    pub window_from: Millis,
    pub window_to: Millis,
    pub tolerance_bps: u16,
    /// The least and greatest mid the record held in the window.
    pub record: (String, String),
    /// The agreed block's time, in seconds, at the poll that found it.
    pub found_at: u64,
    #[serde(default)]
    pub progress: Progress,
}

/// What has become of a suspect since the first check found it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Progress {
    /// The least and greatest price of the published history that puts it outside under the suspect's rule set; none
    /// until its second check finds it so.
    pub history: Option<(String, String)>,
    /// When its published history was last asked for, by the watcher's clock; none before the first time.
    pub history_tried_ms: Option<Millis>,
    /// It is false, and `watch_quote_false` is raised for its market and source while it stays so.
    pub paged: bool,
    /// The chain refuses the watcher's challenge of it, and `watch_quote_challenge_refused` is raised for its market and
    /// source while it does.
    pub refused: bool,
    /// The checkpoint that covers it, once one the judge agreed is found to.
    pub covered: Option<CheckpointId>,
    /// The id of the challenge of it a read last showed open, by which a vote's end is told from a challenge undone.
    pub challenge: Option<u64>,
    /// The vote's count of challenges at the latest block right before the watcher sent its challenge of it, moved on
    /// to the last id each read looked through, kept until a read finds that challenge's id or has looked through every
    /// id the vote counts, so a challenge sent before a restart that lost its landing is found among those after it.
    pub challenges_before: Option<u64>,
    /// When the watcher's own challenge of it landed, by the agreed block's time in seconds, until a read shows it.
    pub landed: Option<u64>,
    /// When a read first showed it challenged or decided, by the agreed block's time in seconds.
    pub taken_since: Option<u64>,
    /// Whether the watcher has warned that no checkpoint has covered it for an hour.
    pub uncovered_warned: bool,
    /// A check's finding that it should end, while the copy could not yet say its class: it ends so once the copy gives
    /// that class, and goes no further meanwhile, unless the rule set moves first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends: Option<Deferred>,
}

/// A check's finding that a suspect should end, kept while the copy cannot say the suspect's class.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Deferred {
    /// The rule set the check judged it under: under another, the finding no longer stands.
    pub rules: u64,
    /// Why it should end.
    pub how: String,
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

/// What a rule set other than a suspect's own, or another asset class, makes of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rebased {
    /// Its window and tolerance are those it already had.
    Unchanged,
    /// Its window, tolerance or class moved, and the record, where it holds a book of the new window, still puts it
    /// outside: the published history judges it again, and it is no longer paged or refused until both checks find it
    /// false.
    Moved,
    /// The record puts it within the new tolerance.
    Inside,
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

impl Suspect {
    /// The quote's window.
    pub(crate) fn window(&self) -> Window {
        Window { from: self.window_from, to: self.window_to }
    }

    /// When the quote's window's history is published, by the agreed block's time in milliseconds.
    pub(crate) fn published_at(&self) -> Millis {
        self.window_to.saturating_add(PUBLICATION_MARGIN_MS)
    }

    /// The quote as a challenge and the voters name it.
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

    /// The record's key of the quote.
    fn key(&self) -> SeriesKey {
        SeriesKey { source: self.source.clone(), market: self.market, contract: self.contract.clone() }
    }
}

/// The first check of `logged`, by `rules` and the market's asset class at its seq, `class`, against `record`; a
/// suspect it finds is found at `found_at`, the agreed block's time in seconds.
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

/// Moves `suspect` onto `rules` when they are another rule set's than its own: its window, tolerance and publication
/// time rebuilt by its class, and, where `record` holds a book of the new window, judged again on it. A suspect whose
/// window or tolerance moved is judged again on the published history, and is neither paged nor refused until it is.
pub(crate) fn rebase(record: &Record, suspect: &mut Suspect, rules: &Rules) -> Rebased {
    if suspect.rules_version == rules.version {
        return Rebased::Unchanged;
    }
    let ts = Millis::try_from(suspect.ts).unwrap_or(Millis::MAX);
    let (window, tolerance_bps) = (rules.window(ts), rules.tolerance(suspect.class));
    suspect.rules_version = rules.version;
    if window == suspect.window() && tolerance_bps == suspect.tolerance_bps {
        return Rebased::Unchanged;
    }
    rejudge(record, suspect, (window, tolerance_bps))
}

/// Judges `suspect` again on `record` under `rules`, its window and tolerance rebuilt by its class whether or not they
/// moved, as a check made under another rule set no longer stands; judged as a suspect `rebase` moves is.
pub(crate) fn recheck(record: &Record, suspect: &mut Suspect, rules: &Rules) -> Rebased {
    let ts = Millis::try_from(suspect.ts).unwrap_or(Millis::MAX);
    suspect.rules_version = rules.version;
    rejudge(record, suspect, (rules.window(ts), rules.tolerance(suspect.class)))
}

/// Moves `suspect` onto `class`, the asset class the checked copy that holds its quote now gives its market at its seq:
/// its tolerance rebuilt by `rules`, its own rule set's, and judged again as a suspect `rebase` moves is.
pub(crate) fn reclass(record: &Record, suspect: &mut Suspect, rules: &Rules, class: AssetClass) -> Rebased {
    suspect.class = class;
    let tolerance_bps = rules.tolerance(class);
    rejudge(record, suspect, (suspect.window(), tolerance_bps))
}

/// Gives `suspect` `window` and `tolerance_bps`, withdraws what the checks found of it, and judges it again on
/// `record` where it holds a book of the window.
fn rejudge(record: &Record, suspect: &mut Suspect, (window, tolerance_bps): (Window, u16)) -> Rebased {
    (suspect.window_from, suspect.window_to, suspect.tolerance_bps) = (window.from, window.to, tolerance_bps);
    // The old verdicts no longer stand: the checks must find the quote false again.
    (suspect.progress.history, suspect.progress.paged, suspect.progress.refused) = (None, false, false);
    let ts = Millis::try_from(suspect.ts).unwrap_or(Millis::MAX);
    let Ok(mid) = suspect.mid.parse::<Fixed>() else { return Rebased::Moved };
    let Some(seen) = record.seen(&suspect.key(), window, ts) else { return Rebased::Moved };
    if judge(mid, (seen.lo, seen.hi), tolerance_bps).0 != Answer::Outside {
        return Rebased::Inside;
    }
    suspect.record = (seen.lo.to_string(), seen.hi.to_string());
    Rebased::Moved
}

/// How far outside the record's range, as the first check saw it, `suspect`'s quote lies, in trillionths of the nearer
/// end, so quotes a fraction of a basis point apart rank apart; one that does not parse counts as at the edge, and one
/// too far to scale as furthest.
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

/// The product whose published history the second check of `suspect` reads, of those `venues` gives its source, or
/// why none can judge it: no product of the source for the market, or a venue `sources` does not read.
pub(crate) fn history_of(sources: &Sources, venues: &VenuesSection, suspect: &Suspect) -> Result<Product, Second> {
    let Some(product) = product_of(venues, &suspect.source, suspect.market, suspect.contract.as_deref()) else {
        return Err(Second::Unjudged("no product of the source for the market"));
    };
    if !sources.reads(product.venue) {
        return Err(Second::Unjudged("a venue whose history the watcher does not read"));
    }
    Ok(product)
}

/// The second check of `suspect` on `reference`, the published range its window holds, none when the window holds no
/// published price.
/// Error cases:
/// - the suspect's mid does not parse
pub(crate) fn second(suspect: &Suspect, reference: Option<Reference>) -> anyhow::Result<Second> {
    let Some(reference) = reference else { return Ok(Second::Unjudged("no published price in the window")) };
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
