//! This module defines the log watcher's metrics for its check of the trading server's venue quotes (`watch::quotes`),
//! labelled by market.

use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::Histogram;
use prometheus_client::registry::Registry;

use crate::metrics::MarketLabel;

/// The histogram's buckets, in basis points, into which a checked quote's distance is counted.
const DIFFERENCE_BUCKETS: [f64; 10] = [1.0, 2.0, 5.0, 10.0, 15.0, 20.0, 50.0, 100.0, 200.0, 500.0];

/// A market and the venue that a quote of it named. Both are `other` for a quote that the watcher counts under its
/// `other` label (`watch::quotes::unchecked`).
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct SourceLabel {
    pub market: String,
    pub source: String,
}

/// What the watcher counts of the quotes that it checks.
#[derive(Clone)]
pub struct WatchQuoteMetrics {
    pub checked: Family<MarketLabel, Counter>,
    pub unchecked: Family<SourceLabel, Counter>,
    pub difference_bps: Family<MarketLabel, Histogram>,
    pub largest_difference_bps: Family<MarketLabel, Gauge>,
    pub challenges: Family<MarketLabel, Counter>,
}

impl Default for WatchQuoteMetrics {
    fn default() -> Self {
        Self {
            checked: Family::default(),
            unchecked: Family::default(),
            difference_bps: Family::new_with_constructor(|| Histogram::new(DIFFERENCE_BUCKETS)),
            largest_difference_bps: Family::default(),
            challenges: Family::default(),
        }
    }
}

impl WatchQuoteMetrics {
    /// Registers each metric in `r`.
    pub(super) fn register(&self, r: &mut Registry) {
        r.register(
            "watch_quote_checked",
            "Venue quotes the log holds that the watcher compared with its own record of their source, by market",
            self.checked.clone(),
        );
        r.register(
            "watch_quote_unchecked",
            "Venue quotes the log holds that the watcher could not check, by market and source, those of sources it \
             neither records nor names one by one under other: a source it does not record, no book of it in the \
             quote's window, no listing that gives the market an asset class, a time the engine refuses, or a quote \
             let go past the most that wait or the most suspects kept. A quote outside the record also counts here \
             when its published history cannot judge it. So does one whose window a new rule set moves to one in \
             which the record holds no book. Each such quote counts once, as the watcher lets it go, and also counts \
             as checked",
            self.unchecked.clone(),
        );
        r.register(
            "watch_quote_difference_bps",
            "How far each checked quote's mid lay from the book the watcher's record holds at its time, in basis \
             points, by market",
            self.difference_bps.clone(),
        );
        r.register(
            "watch_quote_largest_difference_bps",
            "The largest distance, in basis points, of any quote the watcher has checked since it started from the \
             book its record holds at that quote's time, by market",
            self.largest_difference_bps.clone(),
        );
        r.register(
            "watch_quote_challenges",
            "Price challenges the watcher sent, whether or not their landing was confirmed, on quotes both its record \
             and the venue's published history put outside their tolerance, by market",
            self.challenges.clone(),
        );
    }
}
