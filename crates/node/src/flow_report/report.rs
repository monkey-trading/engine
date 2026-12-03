//! The report: each leg's fills and baseline, and each fill's markouts.

use engine_core::fixed::Rounding;
use engine_core::types::{MarketId, Millis, Side};
use engine_core::{Engine, Fixed};
use serde::Serialize;

use super::HORIZONS;
use super::collect::{Collector, Observed};

/// A value at each horizon.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Horizons<T> {
    #[serde(rename = "5s")]
    pub five_seconds: T,
    #[serde(rename = "1h")]
    pub one_hour: T,
    #[serde(rename = "1d")]
    pub one_day: T,
}

impl<T> Horizons<T> {
    /// Each horizon's value, from its number and its length.
    fn from_fn(mut each: impl FnMut(usize, Millis) -> T) -> Self {
        let [(_, a), (_, b), (_, c)] = HORIZONS;
        Self { five_seconds: each(0, a), one_hour: each(1, b), one_day: each(2, c) }
    }

    fn all(&self) -> [&T; 3] {
        [&self.five_seconds, &self.one_hour, &self.one_day]
    }
}

/// A fill's markout at one horizon, or why it has none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Markout {
    /// Basis points of the fill's index, positive when the index moved in the trader's favour, clamped to 1000
    /// either way as the toxicity score clamps it.
    Bps(Fixed),
    /// The market could not deal when the horizon passed: it was closed, or had no valid index.
    MarketClosed,
    /// The log ends before the horizon does.
    HorizonPending,
    /// A baseline fill whose horizon ends after the piece's publication, or was settled at or after it, against an
    /// index its effect could have moved.
    OverlapsPublication,
}

/// One fill. It carries no account.
#[derive(Debug, Serialize)]
pub struct FillRow {
    pub ts_ms: Millis,
    pub qty: Fixed,
    pub price: Fixed,
    pub index: Fixed,
    /// Whether the fill grew the account's position, as against closing some of it.
    pub increases: bool,
    pub markout_bps: Horizons<Markout>,
}

/// What a leg's fills in a span add up to at one horizon.
#[derive(Debug, Serialize)]
pub struct Summary {
    pub marked: u64,
    pub market_closed: u64,
    pub horizon_pending: u64,
    /// Baseline fills left out of the means for their horizon's ending after publication, or being settled by a
    /// command at or after it.
    pub overlaps_publication: u64,
    /// The mean of the marked fills' markouts, or none while none is marked.
    pub mean_bps: Option<Fixed>,
    /// The mean weighted by each fill's notional in its market's quote currency.
    pub weighted_mean_bps: Option<Fixed>,
}

#[derive(Debug, Serialize)]
pub struct Period {
    pub from_ms: Millis,
    pub to_ms: Millis,
    /// Whether the log covers the whole span, from its first command to its last.
    pub complete: bool,
    pub fill_count: u64,
    pub qty: Fixed,
    /// Close-outs left out, which the engine forced.
    pub close_outs_excluded: u64,
    pub markout_bps: Horizons<Summary>,
}

#[derive(Debug, Serialize)]
pub struct AfterPeriod {
    #[serde(flatten)]
    pub period: Period,
    pub fills: Vec<FillRow>,
}

#[derive(Debug, Serialize)]
pub struct LegReport {
    /// The market's symbol when the piece was published, or its first once listed if that is later.
    pub market: String,
    pub market_id: MarketId,
    pub side: Side,
    pub baseline: Period,
    pub after: AfterPeriod,
}

#[derive(Debug, Serialize)]
pub struct LogExtent {
    pub first_seq: u64,
    pub last_seq: u64,
    pub first_ts_ms: Millis,
    pub last_ts_ms: Millis,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub format: u32,
    pub published_ms: Millis,
    pub log: LogExtent,
    /// The horizons in milliseconds.
    pub horizons_ms: Horizons<Millis>,
    /// The toxicity score's own markout horizon in the log's parameters, which the 5 second figure matches while
    /// it is 5000.
    pub engine_toxicity_horizon_ms: Option<Millis>,
    pub legs: Vec<LegReport>,
}

pub(super) fn assemble(collected: &Collector<'_>, engine: &Engine) -> Report {
    let window = collected.window;
    let extent = collected.extent.expect("a command was observed");
    let legs = (0..collected.legs().len())
        .map(|leg| {
            let market = collected.market_of(leg);
            let rows = |from: Millis, to: Millis| -> Vec<(&Observed, Horizons<Markout>)> {
                let observed = collected.fills.iter().filter(|f| f.leg == leg && f.ts >= from && f.ts < to);
                observed.map(|f| (f, markouts(f, window.published))).collect()
            };
            let period = |from: Millis, to: Millis, rows: &[(&Observed, Horizons<Markout>)]| Period {
                from_ms: from,
                to_ms: to,
                complete: extent.first_ts <= from && extent.last_ts >= to,
                fill_count: rows.len() as u64,
                qty: rows.iter().fold(Fixed::ZERO, |sum, (f, _)| sum + f.qty),
                close_outs_excluded: collected
                    .close_outs
                    .iter()
                    .filter(|(l, ts)| *l == leg && *ts >= from && *ts < to)
                    .count() as u64,
                markout_bps: Horizons::from_fn(|at, _| summary(rows, at)),
            };
            let (before, after) = (rows(window.from, window.published), rows(window.published, window.until));
            LegReport {
                market: collected.label_of(leg).expect("every leg's market is listed").to_owned(),
                market_id: market,
                side: collected.legs()[leg].side,
                baseline: period(window.from, window.published, &before),
                after: AfterPeriod {
                    period: period(window.published, window.until, &after),
                    fills: after
                        .iter()
                        .map(|(f, markout_bps)| FillRow {
                            ts_ms: f.ts,
                            qty: f.qty,
                            price: f.price,
                            index: f.index,
                            increases: f.increases,
                            markout_bps: *markout_bps,
                        })
                        .collect(),
                },
            }
        })
        .collect();
    Report {
        format: 1,
        published_ms: window.published,
        log: LogExtent {
            first_seq: extent.first_seq,
            last_seq: extent.last_seq,
            first_ts_ms: extent.first_ts,
            last_ts_ms: extent.last_ts,
        },
        horizons_ms: Horizons::from_fn(|_, ms| ms),
        engine_toxicity_horizon_ms: engine.params().map(|params| params.toxicity.horizon_ms),
        legs,
    }
}

/// `fill`'s markout at each horizon, with the ones the log ends before pending, and a baseline fill's set aside
/// when its horizon ends after `published` or the command that settled it came at or after it: a horizon due just
/// before publication is set aside when the next price, or the wait for one, falls at or after it.
fn markouts(fill: &Observed, published: Millis) -> Horizons<Markout> {
    Horizons::from_fn(|at, length| match fill.markouts[at] {
        _ if fill.ts < published
            && (fill.ts + length > published || fill.settled[at].is_some_and(|settled| settled >= published)) =>
        {
            Markout::OverlapsPublication
        }
        marked => marked.unwrap_or(Markout::HorizonPending),
    })
}

/// The markouts at horizon number `at` summed over `rows`.
fn summary(rows: &[(&Observed, Horizons<Markout>)], at: usize) -> Summary {
    let mut marked = Vec::new();
    let (mut market_closed, mut horizon_pending, mut overlaps_publication) = (0, 0, 0);
    for (fill, markouts) in rows {
        match markouts.all()[at] {
            Markout::Bps(bps) => marked.push((*bps, fill.qty.mul(fill.index))),
            Markout::MarketClosed => market_closed += 1,
            Markout::HorizonPending => horizon_pending += 1,
            Markout::OverlapsPublication => overlaps_publication += 1,
        }
    }
    let count = marked.len() as i64;
    let sum = marked.iter().fold(Fixed::ZERO, |sum, (bps, _)| sum + *bps);
    let weight = marked.iter().fold(Fixed::ZERO, |sum, (_, w)| sum + *w);
    Summary {
        marked: marked.len() as u64,
        market_closed,
        horizon_pending,
        overlaps_publication,
        mean_bps: (count > 0).then(|| sum.div_int_rounded(count, Rounding::TowardZero)),
        weighted_mean_bps: weight.is_positive().then(|| {
            let total = marked.iter().fold(Fixed::ZERO, |acc, (bps, w)| acc + bps.mul(*w));
            total.div_rounded(weight, Rounding::TowardZero)
        }),
    }
}
