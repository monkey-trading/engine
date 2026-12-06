//! What the worker does with one underlying's reading: the level it signs, or why it signs none now.

use engine_core::types::{MarketId, Millis};
use serde::Deserialize;
use tracing::info;

use crate::config::BinaryVolUnderlying;

/// `GET /v1/binaries`, as far as the worker reads it.
#[derive(Debug, Deserialize)]
pub(super) struct View {
    pub(super) now_ms: Millis,
    pub(super) min_set_interval_ms: Millis,
    pub(super) underlyings: Vec<Underlying>,
}

/// One underlying's level and what a set of it may take.
#[derive(Debug, Deserialize)]
pub(super) struct Underlying {
    pub(super) market: MarketId,
    pub(super) volatility: Option<Level>,
    pub(super) vol_range: Option<Range>,
}

/// The level in force.
#[derive(Debug, Deserialize)]
pub(super) struct Level {
    pub(super) level_bps: i64,
    pub(super) set_at_ms: Millis,
    pub(super) staleness_ms: Millis,
    /// The least staleness of the models the underlying is quoted under, the current one's and each listed series':
    /// the level must be set again within it, or the series that froze it stop trading.
    #[serde(default)]
    pub(super) shortest_staleness_ms: Option<Millis>,
    pub(super) prices: bool,
    pub(super) floor_bps: i64,
    pub(super) ceiling_bps: i64,
}

/// The least and most a set may take now.
#[derive(Clone, Copy, Debug, Deserialize)]
pub(super) struct Range {
    pub(super) min_bps: i64,
    pub(super) max_bps: i64,
}

/// The underlyings the worker keeps: each the node shows a range for, whether or not the terms still name it while
/// strikes on it are listed, with its source currency, and the markets with a range that `configured` gives no
/// currency.
pub(super) fn kept<'a>(
    view: &'a View,
    configured: &'a [BinaryVolUnderlying],
) -> (Vec<(&'a Underlying, &'a str)>, Vec<MarketId>) {
    let (mut targets, mut unmapped) = (Vec::new(), Vec::new());
    for underlying in view.underlyings.iter().filter(|underlying| underlying.vol_range.is_some()) {
        match configured.iter().find(|source| source.market == underlying.market) {
            Some(source) => targets.push((underlying, source.currency.as_str())),
            None => unmapped.push(underlying.market),
        }
    }
    (targets, unmapped)
}

/// A market the worker no longer keeps has no pass to resolve its pages: resolves, for each configured market that is
/// not among `targets`, what it may have paged, which a restart recovers too.
pub(super) fn resolve_unkept(configured: &[BinaryVolUnderlying], targets: &[(&Underlying, &str)]) {
    for source in configured.iter().filter(|source| !targets.iter().any(|(u, _)| u.market == source.market)) {
        let market = source.market;
        info!(alert_resolved = "binary_vol_sync_failed", market, "market {market} needs no level kept");
        info!(alert_resolved = "binary_vol_source_implausible", market, "market {market} needs no level kept");
    }
}

/// What a reading comes to.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Plan {
    /// Sign this level; `clamped` when the reading was outside what a set may take now.
    Set { level_bps: i64, clamped: bool },
    /// The last set is too recent: try again at this engine time.
    Wait { until_ms: Millis },
    /// The reading cannot be a real level: sign nothing and say why.
    Implausible(String),
    /// The terms name no model of the underlying, or leave no range to set within.
    NotSettable,
}

/// The sanity limits from `[binary_vol]`.
#[derive(Clone, Copy, Debug)]
pub(super) struct Sanity {
    pub(super) margin_bps: i64,
    pub(super) max_jump_bps: i64,
}

impl Underlying {
    /// What to do with `reading_bps` at the engine's time `now_ms`.
    pub(super) fn plan(&self, reading_bps: i64, now_ms: Millis, min_interval_ms: Millis, sanity: Sanity) -> Plan {
        let Some(range) = self.vol_range.filter(|range| range.min_bps <= range.max_bps) else {
            return Plan::NotSettable;
        };
        if let Some(level) = &self.volatility {
            let next = level.set_at_ms.saturating_add(min_interval_ms);
            if now_ms < next {
                return Plan::Wait { until_ms: next };
            }
        }
        let (floor, ceiling) = self
            .volatility
            .as_ref()
            .map_or((range.min_bps, range.max_bps), |level| (level.floor_bps, level.ceiling_bps));
        if reading_bps < floor.saturating_sub(sanity.margin_bps)
            || reading_bps > ceiling.saturating_add(sanity.margin_bps)
        {
            return Plan::Implausible(format!(
                "the source reads {reading_bps} bps, further than {} bps outside the bounds {floor} to {ceiling}",
                sanity.margin_bps
            ));
        }
        if let Some(level) = self.volatility.as_ref().filter(|level| level.prices) {
            let jump = (reading_bps - level.level_bps).abs();
            if jump > sanity.max_jump_bps {
                return Plan::Implausible(format!(
                    "the source reads {reading_bps} bps, {jump} bps from the level {} that still prices; the most \
                     the worker takes is {}",
                    level.level_bps, sanity.max_jump_bps
                ));
            }
        }
        let level_bps = reading_bps.clamp(range.min_bps, range.max_bps);
        Plan::Set { level_bps, clamped: level_bps != reading_bps }
    }

    /// How soon the level must be set again to keep pricing with room for two misses: a third of its staleness.
    pub(super) fn refresh_ms(&self) -> Option<Millis> {
        self.volatility
            .as_ref()
            .map(|level| level.shortest_staleness_ms.unwrap_or(level.staleness_ms).min(level.staleness_ms) / 3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SANITY: Sanity = Sanity { margin_bps: 2000, max_jump_bps: 3000 };

    fn underlying(level: Option<(i64, Millis, bool)>, range: (i64, i64)) -> Underlying {
        Underlying {
            market: 1,
            volatility: level.map(|(level_bps, set_at_ms, prices)| Level {
                level_bps,
                set_at_ms,
                staleness_ms: 600_000,
                shortest_staleness_ms: None,
                prices,
                floor_bps: 1000,
                ceiling_bps: 17_500,
            }),
            vol_range: Some(Range { min_bps: range.0, max_bps: range.1 }),
        }
    }

    #[test]
    fn a_reading_inside_the_range_is_signed_and_one_outside_is_clamped_to_it() {
        let u = underlying(Some((4500, 0, true)), (4425, 4575));
        assert_eq!(u.plan(4510, 100_000, 5000, SANITY), Plan::Set { level_bps: 4510, clamped: false });
        assert_eq!(u.plan(5000, 100_000, 5000, SANITY), Plan::Set { level_bps: 4575, clamped: true });
        assert_eq!(u.plan(4000, 100_000, 5000, SANITY), Plan::Set { level_bps: 4425, clamped: true });
    }

    #[test]
    fn a_set_waits_out_the_minimum_interval_since_the_last() {
        let u = underlying(Some((4500, 100_000, true)), (4425, 4575));
        assert_eq!(u.plan(4500, 104_999, 5000, SANITY), Plan::Wait { until_ms: 105_000 });
        assert!(matches!(u.plan(4500, 105_000, 5000, SANITY), Plan::Set { .. }));
    }

    #[test]
    fn a_reading_outside_the_bounds_by_more_than_the_margin_or_far_from_a_live_level_signs_nothing() {
        let live = underlying(Some((4500, 0, true)), (4425, 4575));
        assert!(matches!(live.plan(7600, 100_000, 5000, SANITY), Plan::Implausible(_)), "a jump past the maximum");
        assert!(matches!(live.plan(0, 100_000, 5000, SANITY), Plan::Implausible(_)), "below the bounds' margin");
        assert!(matches!(live.plan(20_000, 100_000, 5000, SANITY), Plan::Implausible(_)), "past the ceiling's");
        let stale = underlying(Some((4500, 0, false)), (1000, 17_500));
        assert_eq!(stale.plan(9000, 1_000_000, 5000, SANITY), Plan::Set { level_bps: 9000, clamped: false });
        assert!(matches!(stale.plan(19_600, 1_000_000, 5000, SANITY), Plan::Implausible(_)));
        let unset = underlying(None, (1000, 17_500));
        assert_eq!(unset.plan(900, 0, 5000, SANITY), Plan::Set { level_bps: 1000, clamped: true });
        assert!(matches!(unset.plan(-1500, 0, 5000, SANITY), Plan::Implausible(_)));
    }

    #[test]
    fn an_underlying_with_no_range_is_not_settable() {
        let mut u = underlying(None, (1000, 17_500));
        u.vol_range = None;
        assert_eq!(u.plan(4500, 0, 5000, SANITY), Plan::NotSettable);
        assert_eq!(underlying(Some((1, 0, true)), (1, 1)).refresh_ms(), Some(200_000));
        assert_eq!(u.refresh_ms(), None);
    }

    #[test]
    fn a_configured_market_the_node_shows_no_range_for_has_its_pages_resolved_and_a_kept_one_has_none_resolved() {
        let (kept_market, retired) = (underlying(Some((4500, 0, true)), (4425, 4575)), 7);
        let configured = [
            BinaryVolUnderlying { market: kept_market.market, currency: "BTC".into() },
            BinaryVolUnderlying { market: retired, currency: "ETH".into() },
        ];
        let lines = crate::alerts::capture(|| resolve_unkept(&configured, &[(&kept_market, "BTC")]));
        let keys: Vec<_> = lines.iter().map(|line| (line.key(), line.severity.is_none())).collect();
        assert_eq!(
            keys,
            [
                ("binary_vol_sync_failed{market=7}".to_owned(), true),
                ("binary_vol_source_implausible{market=7}".to_owned(), true)
            ]
        );
    }

    #[test]
    fn the_level_is_refreshed_inside_the_shortest_staleness_of_any_model_listed() {
        let mut u = underlying(Some((1, 0, true)), (1, 1));
        u.volatility.as_mut().unwrap().shortest_staleness_ms = Some(300_000);
        assert_eq!(u.refresh_ms(), Some(100_000));
    }

    #[test]
    fn an_underlying_the_terms_dropped_is_kept_while_the_node_shows_a_range_for_it() {
        let view: View = serde_json::from_str(
            r#"{"now_ms":0,"min_set_interval_ms":5000,"underlyings":[
                {"market":1,"named":true,"vol_range":{"min_bps":1000,"max_bps":2000}},
                {"market":2,"named":false,"vol_range":{"min_bps":1000,"max_bps":2000}},
                {"market":3,"named":false},
                {"market":4,"named":true,"vol_range":{"min_bps":1000,"max_bps":2000}}]}"#,
        )
        .unwrap();
        let source = |market, currency: &str| BinaryVolUnderlying { market, currency: currency.into() };
        let configured = [source(1, "BTC"), source(2, "ETH"), source(3, "SOL")];
        let (targets, unmapped) = kept(&view, &configured);
        let seen: Vec<_> = targets.iter().map(|(underlying, currency)| (underlying.market, *currency)).collect();
        assert_eq!(
            seen,
            [(1, "BTC"), (2, "ETH")],
            "a dropped underlying with listed strikes is kept, one with none is not"
        );
        assert_eq!(unmapped, [4], "a range with no source currency is reported");
    }
}
