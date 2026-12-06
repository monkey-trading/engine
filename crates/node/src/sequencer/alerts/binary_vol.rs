//! The alert for a binary options underlying whose volatility level no longer prices, from `V107`: one the parameters
//! name, or one a listed series is quoted under after the parameters dropped it.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::Engine;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{MarketId, Millis};
use tracing::{info, warn};

/// A level that does not price for an underlying the parameters or a listed series name, from `V107`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::sequencer) struct StaleLevel {
    pub(in crate::sequencer) symbol: String,
    /// The level in force and when it was set, `None` while none has ever been set.
    pub(in crate::sequencer) set: Option<(i64, Millis)>,
    pub(in crate::sequencer) staleness_ms: Millis,
}

/// What the engine's binary levels stand at after a command.
#[derive(Debug, Default, PartialEq, Eq)]
pub(in crate::sequencer) struct Levels {
    /// The underlyings the parameters or a listed series name, by market, whose level is unset or stale, whether or
    /// not strikes are listed.
    pub(in crate::sequencer) stale: BTreeMap<MarketId, StaleLevel>,
    /// The underlyings the parameters or a listed series name whose level prices.
    pub(in crate::sequencer) priced: BTreeSet<MarketId>,
    /// Every other listed market that is not a strike or an option series, whose episode a process that did not see
    /// it end may still hold open: one an operator once set a level for, or one the parameters named with none set,
    /// that neither the parameters nor a listed series name any more.
    pub(in crate::sequencer) retired: BTreeSet<MarketId>,
}

impl Levels {
    /// Whether no underlying is named, levelled or listed, so no episode of this alert can be open.
    pub(in crate::sequencer) fn none_set(&self) -> bool {
        self.priced.is_empty() && self.retired.is_empty()
    }

    /// The levels `engine` holds: nothing before `V107`, then each underlying the parameters name and each a listed
    /// series is quoted under, against the least staleness among the models that quote it, since a series keeps the
    /// model it was listed with.
    pub(in crate::sequencer) fn read(engine: &Engine) -> Self {
        let mut levels = Levels::default();
        if engine.protocol_version() < ProtocolVersion::V107 {
            return levels;
        }
        let params = engine.params().and_then(|params| params.binaries.as_ref());
        let named = params.into_iter().flat_map(|params| &params.underlyings);
        let frozen = engine.binary_models().map(|model| &model.underlying);
        let mut watched: BTreeMap<MarketId, Millis> = BTreeMap::new();
        for terms in named.chain(frozen) {
            let least = watched.entry(terms.market).or_insert(terms.staleness_ms);
            *least = (*least).min(terms.staleness_ms);
        }
        levels.retired = engine
            .markets()
            .iter()
            .filter(|(market, state)| {
                state.spec.binary.is_none() && state.spec.option.is_none() && !watched.contains_key(market)
            })
            .map(|(market, _)| *market)
            .collect();
        for (market, staleness_ms) in watched {
            let level = engine.binary_vol(market);
            if level.is_some_and(|level| engine.now() - level.set_at_ms <= staleness_ms) {
                levels.priced.insert(market);
                continue;
            }
            let symbol = engine.markets().get(&market).map_or_else(String::new, |m| m.spec.symbol.clone());
            let set = level.map(|level| (level.level_bps, level.set_at_ms));
            levels.stale.insert(market, StaleLevel { symbol, set, staleness_ms });
        }
        levels
    }
}

/// The underlyings `binary_vol_stale` watches that are stale and those that price, for the scenarios that read a node.
#[cfg(test)]
pub(crate) fn watched(engine: &Engine) -> (BTreeSet<MarketId>, BTreeSet<MarketId>) {
    let levels = Levels::read(engine);
    (levels.stale.keys().copied().collect(), levels.priced)
}

/// The underlyings a start on `engine` resolves, as the log lines of the first command's note show them.
#[cfg(test)]
pub(crate) fn resolved_at_start(engine: &Engine) -> BTreeSet<String> {
    let levels = Levels::read(engine);
    let lines = crate::alerts::capture(|| BinaryVolAlert::after_start(!levels.none_set()).note(&levels));
    lines.iter().filter(|line| line.severity.is_none()).map(|line| line.key()).collect()
}

/// The alert's state: the underlyings with an episode open, and whether episodes from before this process started
/// may be open that it does not know.
#[derive(Default)]
pub(in crate::sequencer) struct BinaryVolAlert {
    open: BTreeSet<MarketId>,
    unknown: bool,
}

impl BinaryVolAlert {
    /// The alert of a process that starts on a log where `priced` says some level prices: an episode from before the
    /// start may be open, so the first command resolves every underlying whose level prices and every one no longer named, and an underlying still
    /// without one pages again, which the router takes as a repeat.
    pub(in crate::sequencer) fn after_start(priced: bool) -> Self {
        Self { open: BTreeSet::new(), unknown: priced }
    }

    /// Takes the levels after a command: raises `binary_vol_stale` once for each underlying the parameters or a listed
    /// series name whose level is unset or stops pricing, whether or not strikes are listed, pages nothing more however
    /// many commands find it still so, and resolves the episode once a level that prices is set, or neither the
    /// parameters nor a listed series name the underlying any more. A listing running out while the parameters name
    /// the underlying resolves nothing.
    pub(in crate::sequencer) fn note(&mut self, levels: &Levels) {
        for (market, stale) in &levels.stale {
            if self.open.insert(*market) {
                let held = stale.set.map_or_else(
                    || "has none set".to_owned(),
                    |(level_bps, set_at_ms)| {
                        format!("is {level_bps} bps, was set at {set_at_ms} and prices for {} ms", stale.staleness_ms)
                    },
                );
                warn!(
                    alert = "binary_vol_stale",
                    market = *market,
                    "binary options on {} take no order: its volatility level {held}; the worker \
                     (`engine admin sync-binary-vol --watch`) keeps it, or set one with `engine admin set-binary-vol`",
                    stale.symbol,
                );
            }
        }
        let ended: Vec<MarketId> = if std::mem::take(&mut self.unknown) {
            levels
                .priced
                .iter()
                .chain(&levels.retired)
                .filter(|market| !levels.stale.contains_key(market))
                .copied()
                .collect()
        } else {
            self.open.iter().filter(|market| !levels.stale.contains_key(market)).copied().collect()
        };
        for market in ended {
            self.open.remove(&market);
            info!(
                alert_resolved = "binary_vol_stale",
                market, "binary options on market {market} price again or are no longer named"
            );
        }
    }
}
