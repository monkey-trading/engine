//! Stress levels. Each market's automatic level rises at once when any reading meets a level's
//! trigger and steps down only after the cooldown; its effective level is the highest of that and
//! the operator's floors. From `V17`, a market's move window survives a halt: prices observed
//! within the window before the market closed still count after it reopens. In protocol version `V115` and later,
//! a move window holds at most 12 buckets (`MAX_MOVE_BUCKETS`), even after a notice lengthens the window. Past that
//! number, the window's oldest two buckets merge, keeping their lowest and highest mid. From `V46` an operator's
//! floor is at most `MAX_OPERATOR_STRESS_FLOOR` and lapses to the automatic level
//! `STRESS_FLOOR_LAPSE_MS` of sequenced time after it is set, so no floor reaches or holds the higher
//! levels. A signed `SetParams` still rewrites the levels and their triggers at once, which `V46`
//! does not bound. In protocol version `V49` and later, `SetParams` changes the stress parameters only as a
//! seven-day notice specifies them, or by a passed vote (`operator_bounds`). From `V56` a fast-path vote's stress
//! floor (`governance`) sits beside the operator's, at any level, and the operator's own floor neither lowers nor
//! clears it. From `V62` every market's readings include the house's marked loss over the trailing day
//! (`house_loss`).
//!
//! In protocol version `V13` and later, a market's level is re-evaluated before each fill priced at the market's
//! live index (`Engine::price_checked`). A command that reaches its stress refresh also re-evaluates every market's
//! level, all at one house NAV, in market order (`Engine::open_stress_refresh`). A command that ends before its stress
//! refresh does not. Such commands are an activation, a catch-up that the engine defers, a turn taken and a resumption
//! after a rollback. A micro-step re-evaluates one market in each unit
//! (`machine::program`). A market that is closed, or has no index or no live FX index, keeps its level.
//!
//! In protocol version `V103` and later, a knock-out market and its underlying read the same utilisation. That is the
//! combined use of the underlying's house cap by the underlying and all its knock-out markets. A knock-out market is
//! also held to its underlying's operator floor and fast-path vote floor. The reverse does not hold. A floor set on
//! the knock-out market alone raises only the knock-out market's level.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::command::Command;
use crate::engine::{Engine, MarketState};
use crate::event::{Event, Events};
use crate::fixed::Rounding;
use crate::machine::is_admin;
use crate::params::{ProtocolParams, StressLevel, StressTrigger};
use crate::protocol::ProtocolVersion;
use crate::types::{MarketId, Millis};

/// From `V13`, the move window keeps one low and high per tenth of `stress_move_window_ms`, so while
/// the window is unchanged it holds at most a dozen buckets per market, however often prices arrive.
const MOVE_BUCKETS: i64 = 10;
/// From `V115`, the most buckets a move window holds, a window lengthened by notice included: past them its oldest two
/// merge (`cap_move_window`).
pub(crate) const MAX_MOVE_BUCKETS: usize = MOVE_BUCKETS as usize + 2;
/// From `V46`, the highest stress floor the operator can set, in a market or in all of them.
pub const MAX_OPERATOR_STRESS_FLOOR: usize = 1;
/// From `V46`, how long an operator's stress floor lasts unless it is set again: 72 hours.
pub const STRESS_FLOOR_LAPSE_MS: Millis = 72 * 60 * 60 * 1000;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct StressState {
    /// Effective level: max(auto, floor, global floor).
    pub level: usize,
    pub auto: usize,
    pub auto_since: Millis,
    pub floor: usize,
    /// From `V46`, when a floor above level 0 was set, which starts its time to lapse. Left out of
    /// the encoding while empty, so earlier roots do not change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floor_set_at: Option<Millis>,
    /// Before `V13`, the time and index mid the current move window started at.
    pub move_ref: Option<(Millis, Fixed)>,
    /// From `V13`, the index mids of the trailing move window in time order, as the range of each
    /// bucket. Left out of the encoding while empty, so earlier roots do not change.
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    pub move_window: VecDeque<MoveBucket>,
}

/// The refresh of every market's stress level under way across a command's units: the house NAV each market reads,
/// and the admin outcome it re-appends once every market is refreshed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct StressRefresh {
    pub(crate) nav: Fixed,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) outcome: Option<Event>,
}

/// The lowest and highest index mid a market had from `from` to `to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct MoveBucket {
    pub from: Millis,
    pub to: Millis,
    pub low: Fixed,
    pub high: Fixed,
}

/// A market's stress readings at one moment.
struct Readings {
    /// Venue divergence in bps of the index.
    divergence_bps: i64,
    /// Venue divergence as a share of the market's divergence bound, in bps.
    divergence_share_bps: i64,
    /// Largest move in bps within the move window.
    move_bps: i64,
    /// House net exposure in the market as a share of its cap, in bps.
    utilisation_bps: i64,
    /// From `V62`, the house's marked loss to its clients over the trailing day, in USD.
    house_loss: Option<Fixed>,
}

/// What a market's stress level steps on: its readings but the move, which the index mid sets as it
/// joins the move window, and the floor every level is held to.
struct StressReading {
    mid: Fixed,
    readings: Readings,
    global_floor: usize,
}

impl Engine {
    /// The floor every level of `market_id` is held to besides its own operator floor: every market's, a fast-path
    /// vote's for it and, from `V103`, for a knock-out market its underlying's, operator's and vote's, as a
    /// knock-out takes the stress its underlying does.
    fn floor_held_for(&self, market_id: MarketId) -> usize {
        let held = self.global_stress_floor.max(self.governance.stress_floor(market_id));
        match self.knock_out_spec(market_id) {
            Some(knock_out) => {
                let root = &self.markets[&knock_out.underlying];
                held.max(self.governance.stress_floor(knock_out.underlying)).max(root.stress.floor)
            }
            None => held,
        }
    }

    /// Before `V13`: recomputes a market's automatic stress level from the latest index, then its
    /// effective level. A raised automatic level steps down only after the cooldown.
    pub(crate) fn update_stress(&mut self, market_id: MarketId, mid: Fixed, divergence_bps: i64, events: &mut Events) {
        let cap = self.market_cap(&self.markets[&market_id].spec, self.house_nav());
        let now = self.now;
        let global_floor = self.floor_held_for(market_id);
        let params = self.params.as_ref().expect("callers check params are set");
        let market = self.markets.get_mut(&market_id).expect("callers pass a listed market");

        let move_bps = match market.stress.move_ref {
            Some((t, p)) if now - t < params.stress_move_window_ms => (mid - p).abs().bps_of(p),
            _ => {
                market.stress.move_ref = Some((now, mid));
                0
            }
        };
        let readings = Readings {
            divergence_bps,
            divergence_share_bps: divergence_share_bps(market, divergence_bps),
            move_bps,
            utilisation_bps: utilisation_bps(market, market.client_qty, mid, market.fx_mark, cap),
            house_loss: None,
        };
        let target = auto_stress_target(&params.stress_levels, &readings);
        step_auto(&mut market.stress, target, now, params.stress_cooldown_ms);
        let max_level = params.stress_levels.len() - 1;
        set_stress_level(market_id, market, global_floor, max_level, events);
    }

    /// From `V13`: re-evaluates a market's automatic stress level from its index now, its house
    /// exposure at that index in USD at the live FX index, and its cap at house NAV `nav`, then its
    /// effective level. The index mid joins the move window. A raised automatic level steps down
    /// only after the cooldown. A market that is closed, or has no index or no live FX index, keeps
    /// its level, since nothing fills there but a weekend close-out, which from `V67` pays at least the level the
    /// house's loss sets (`close_out_stress_level`). From `V62` the readings include the house's loss at `nav`.
    pub(crate) fn refresh_stress(&mut self, market_id: MarketId, nav: Fixed, events: &mut Events) {
        let Some(reading) = self.stress_reading(market_id, nav, &[]) else { return };
        let params = self.params.as_ref().expect("a reading needs parameters");
        // Only a market with a reading is handed out for change, so the state root rehashes no other.
        let market = self.markets.get_mut(&market_id).expect("listed");
        let capped = self.protocol_version >= ProtocolVersion::V115;
        step_stress(&mut market.stress, reading.readings, reading.mid, (params, capped), self.now);
        let max_level = params.stress_levels.len() - 1;
        set_stress_level(market_id, market, reading.global_floor, max_level, events);
    }

    /// The stress level a fill in `market_id` would pay if it ran now, at house NAV `nav`: from `V13` the
    /// level `refresh_stress` would set first, stepped on a copy of the market's stress state, so nothing
    /// is recorded; before it, the level as it stands. Once each position in `closed`, a market and the quantity its
    /// holder closes in it, is closed: from `V105` a market's exposure counts its knock-out markets' too, so a close
    /// in one moves the utilisation another reads.
    pub(crate) fn projected_stress_level_after(
        &self,
        market_id: MarketId,
        nav: Fixed,
        closed: &[(MarketId, Fixed)],
    ) -> usize {
        let stress = &self.markets[&market_id].stress;
        let reading =
            self.stress_reading(market_id, nav, closed).filter(|_| self.protocol_version >= ProtocolVersion::V13);
        let (Some(reading), Some(params)) = (reading, self.params.as_ref()) else { return stress.level };
        let mut stress = stress.clone();
        let capped = self.protocol_version >= ProtocolVersion::V115;
        step_stress(&mut stress, reading.readings, reading.mid, (params, capped), self.now);
        stress.auto.max(stress.floor).max(reading.global_floor).min(params.stress_levels.len() - 1)
    }

    /// What `refresh_stress` steps `market_id`'s level on now, at house NAV `nav`; `None` for a market
    /// that keeps its level: one closed, or with no index or no live FX index, or before parameters.
    fn stress_reading(&self, market_id: MarketId, nav: Fixed, closed: &[(MarketId, Fixed)]) -> Option<StressReading> {
        let market = self.markets.get(&market_id).expect("callers pass a listed market");
        if !market.open {
            return None;
        }
        let index = market.index(self.now).ok()?;
        // A fill converts at the live FX index, so the reading does too.
        let fx = self.live_fx(market_id).ok()?;
        self.params.as_ref()?;
        // From `V103` a knock-out market reads its underlying's combined utilisation of its underlying's cap, and an
        // underlying the same, so a market and its knock-outs take one stress level.
        let root = self.exposure_root(market_id);
        let held = self.exposure_group_qty(root);
        let closed_qty = closed
            .iter()
            .filter(|(id, _)| self.exposure_root(*id) == root)
            .fold(Fixed::ZERO, |sum, (_, qty)| sum + *qty);
        let (qty, cap) = (held - closed_qty, self.market_cap(&self.markets[&root].spec, nav));
        let readings = Readings {
            divergence_bps: index.divergence_bps,
            divergence_share_bps: divergence_share_bps(market, index.divergence_bps),
            move_bps: 0,
            utilisation_bps: utilisation_bps(market, qty, index.mid, fx, cap),
            house_loss: (self.protocol_version >= ProtocolVersion::V62).then(|| self.house_loss_at(nav)),
        };
        let global_floor = self.floor_held_for(market_id);
        Some(StressReading { mid: index.mid, readings, global_floor })
    }

    /// From `V13`, opens the re-evaluation of every market's stress level after `cmd`, at one house NAV, since any
    /// command can move a stress input: time, prices, exposure, house NAV, or the rules; from `V62` after recording
    /// the house's trading result at that NAV. An admin command's outcome is taken back, to stay its last event once
    /// each market's level is refreshed (`refresh_stress`, in market order). None before `V13`.
    pub(crate) fn open_stress_refresh(&mut self, cmd: &Command, events: &mut Events) -> Option<StressRefresh> {
        if self.protocol_version < ProtocolVersion::V13 {
            return None;
        }
        let outcome = if is_admin(cmd) { events.take_last() } else { None };
        let nav = self.house_nav();
        self.record_house_loss(nav, events);
        Some(StressRefresh { nav, outcome })
    }

    /// Sets the operator's stress floor in `market`, or in every market, starting from `V46` its time
    /// to lapse.
    /// Error cases:
    /// - from `V46`, a level above `MAX_OPERATOR_STRESS_FLOOR`
    /// - an unknown market
    pub(crate) fn set_stress_floor(&mut self, market: Option<MarketId>, level: usize) -> Result<(), String> {
        let bounded = self.protocol_version >= ProtocolVersion::V46;
        if bounded && level > MAX_OPERATOR_STRESS_FLOOR {
            return Err(format!("the operator's stress floor is at most level {MAX_OPERATOR_STRESS_FLOOR}"));
        }
        let set_at = (bounded && level > 0).then_some(self.now);
        match market {
            None => {
                self.global_stress_floor = level;
                self.operator_bounds.global_floor_set_at = set_at;
            }
            Some(id) => {
                let stress = &mut self.markets.get_mut(&id).ok_or("unknown market")?.stress;
                stress.floor = level;
                stress.floor_set_at = set_at;
            }
        }
        Ok(())
    }

    /// When `V46` activates, which walks every market holding a floor, then sets every level again: `market`'s floor,
    /// above `MAX_OPERATOR_STRESS_FLOOR`, drops to it, and starts its time to lapse from now, since no earlier rule
    /// recorded when it was set.
    pub(crate) fn bound_stress_floor(&mut self, market: MarketId) {
        let now = self.now;
        let stress = &mut self.markets.get_mut(&market).expect("the walk takes a listed market").stress;
        stress.floor = stress.floor.min(MAX_OPERATOR_STRESS_FLOOR);
        stress.floor_set_at = Some(now);
    }

    /// When `V46` activates, after every market's floor: the global floor likewise.
    pub(crate) fn bound_global_stress_floor(&mut self) {
        if self.global_stress_floor > 0 {
            self.global_stress_floor = self.global_stress_floor.min(MAX_OPERATOR_STRESS_FLOOR);
            self.operator_bounds.global_floor_set_at = Some(self.now);
        }
    }

    /// From `V46`: drops each floor whose `STRESS_FLOOR_LAPSE_MS` has run by the engine's time, leaving
    /// the automatic level. The corporate timeline runs it at each boundary it walks and at the
    /// command's own time, before the command acts, so a boundary before the lapse is priced with the
    /// floor. The bound on the work is the listed markets, which the stress refresh (`open_stress_refresh`) walks for every
    /// command anyway.
    pub(crate) fn lapse_stress_floors(&mut self, events: &mut Events) {
        if self.protocol_version < ProtocolVersion::V46 {
            return;
        }
        let now = self.now;
        let due = |set_at: Option<Millis>| set_at.is_some_and(|at| now - at >= STRESS_FLOOR_LAPSE_MS);
        let lapsed: Vec<MarketId> =
            self.markets.iter().filter(|(_, market)| due(market.stress.floor_set_at)).map(|(id, _)| *id).collect();
        let global = due(self.operator_bounds.global_floor_set_at);
        if lapsed.is_empty() && !global {
            return;
        }
        for id in lapsed {
            let stress = &mut self.markets.get_mut(&id).expect("listed").stress;
            stress.floor = 0;
            stress.floor_set_at = None;
        }
        if global {
            self.global_stress_floor = 0;
            self.operator_bounds.global_floor_set_at = None;
        }
        self.restress_all(events);
    }

    /// Recomputes every market's effective stress level after a floor or parameter change, in market order. A level
    /// is set from the floors alone, so each market's reads the floors as they were before the first.
    pub(crate) fn restress_all(&mut self, events: &mut Events) {
        let ids: Vec<MarketId> = self.markets.keys().copied().collect();
        ids.into_iter().for_each(|market_id| self.restress_market(market_id, events));
    }

    /// Recomputes `market_id`'s effective stress level, which needs parameters set. It borrows the market mutably only
    /// when the level changes. The call therefore adds no unchanged market to those the next root writes.
    pub(crate) fn restress_market(&mut self, market_id: MarketId, events: &mut Events) {
        let Some(params) = &self.params else { return };
        let max_level = params.stress_levels.len() - 1;
        // A knock-out market's floor reads its underlying's too, as the stress reading does.
        let floor = self.floor_held_for(market_id);
        let stress = &self.markets[&market_id].stress;
        if effective_level(stress, floor, max_level) == stress.level {
            return;
        }
        let market = self.markets.get_mut(&market_id).expect("listed");
        set_stress_level(market_id, market, floor, max_level, events);
    }
}

/// The highest stress level whose trigger any current reading meets, or 0.
fn auto_stress_target(levels: &[StressLevel], readings: &Readings) -> usize {
    levels
        .iter()
        .enumerate()
        .skip(1)
        .rev()
        .find(|(_, level)| level.trigger.as_ref().is_some_and(|t| is_met(t, readings)))
        .map_or(0, |(i, _)| i)
}

/// Whether any of the trigger's thresholds is met: a reading at or above it, or a house loss above it.
fn is_met(trigger: &StressTrigger, readings: &Readings) -> bool {
    trigger.divergence_bps.is_some_and(|x| readings.divergence_bps >= x)
        || trigger.divergence_share_bps.is_some_and(|x| readings.divergence_share_bps >= x)
        || trigger.move_bps.is_some_and(|x| readings.move_bps >= x)
        || trigger.utilisation_bps.is_some_and(|x| readings.utilisation_bps >= x)
        || trigger.house_loss.is_some_and(|x| readings.house_loss.is_some_and(|loss| loss > x))
}

/// `divergence_bps` as a share of the market's divergence bound. A market with a zero bound
/// prices only while its venues agree, so its share is zero.
fn divergence_share_bps(market: &MarketState, divergence_bps: i64) -> i64 {
    let bound = market.spec.price_rules().max_divergence_bps;
    if bound > 0 { divergence_bps * 10_000 / bound } else { 0 }
}

/// The house's net exposure of `qty` units at `mid`, in USD at `fx` and rounded up, as a share of `cap`, with
/// `qty` the market's clients' net quantity (before `V103`, and for a market that has no knock-outs, `market`'s
/// own); full when the cap is not positive.
fn utilisation_bps(market: &MarketState, qty: Fixed, mid: Fixed, fx: Option<Fixed>, cap: Fixed) -> i64 {
    let exposure = market.spec.quote_currency().to_usd(qty.abs().mul(mid), fx, Rounding::Up);
    if cap.is_positive() { exposure.bps_of(cap) } else { i64::MAX }
}

/// Steps `stress` on `readings` at `now`: the window takes over the move reference the rules before `V13`
/// keep, `mid` joins it and sets the move reading, and the automatic level moves to the readings' target. With
/// `capped`, from `V115`, the window holds at most `MAX_MOVE_BUCKETS`.
fn step_stress(
    stress: &mut StressState,
    mut readings: Readings,
    mid: Fixed,
    (params, capped): (&ProtocolParams, bool),
    now: Millis,
) {
    if let Some((from, mid)) = stress.move_ref.take() {
        stress.move_window.push_front(MoveBucket { from, to: from, low: mid, high: mid });
    }
    readings.move_bps = record_move(&mut stress.move_window, now, mid, params.stress_move_window_ms);
    if capped {
        cap_move_window(&mut stress.move_window);
    }
    let target = auto_stress_target(&params.stress_levels, &readings);
    step_auto(stress, target, now, params.stress_cooldown_ms);
}

/// Moves the automatic level to `target`: up at once, down only after the cooldown.
fn step_auto(stress: &mut StressState, target: usize, now: Millis, cooldown_ms: i64) {
    if target > stress.auto || (target < stress.auto && now - stress.auto_since >= cooldown_ms) {
        stress.auto = target;
        stress.auto_since = now;
    }
}

/// Adds `mid` at `now` to the move window, drops each bucket whose newest mid is more than
/// `window_ms` old, and returns the largest move in bps to `mid` from the window's lowest or
/// highest mid. A mid counts as long as its bucket does, so the window reaches back at least
/// `window_ms` and less than one bucket, as wide as when it was made, further.
fn record_move(window: &mut VecDeque<MoveBucket>, now: Millis, mid: Fixed, window_ms: i64) -> i64 {
    while window.front().is_some_and(|bucket| now - bucket.to > window_ms) {
        window.pop_front();
    }
    let width = (window_ms / MOVE_BUCKETS).max(1);
    match window.back_mut() {
        Some(bucket) if now - bucket.from < width => {
            bucket.to = now;
            bucket.low = bucket.low.min(mid);
            bucket.high = bucket.high.max(mid);
        }
        _ => window.push_back(MoveBucket { from: now, to: now, low: mid, high: mid }),
    }
    let low = window.iter().map(|bucket| bucket.low).min().expect("the window holds mid");
    let high = window.iter().map(|bucket| bucket.high).max().expect("the window holds mid");
    (mid - low).bps_of(low).max((high - mid).bps_of(high))
}

/// Merges `window`'s oldest two buckets while it holds more than `MAX_MOVE_BUCKETS`, keeping their lowest and highest
/// mid, so the reading the window gave stands. A window lengthened by notice keeps its narrow buckets beside the new
/// wide ones until they age out, and this bounds it meanwhile.
fn cap_move_window(window: &mut VecDeque<MoveBucket>) {
    while window.len() > MAX_MOVE_BUCKETS {
        let oldest = window.pop_front().expect("more buckets than the cap");
        let next = window.front_mut().expect("more buckets than the cap");
        (next.from, next.low, next.high) = (oldest.from, next.low.min(oldest.low), next.high.max(oldest.high));
    }
}

/// Sets a market's effective stress level to the highest of its automatic level, its own floor and
/// `global_floor`, every market's (with, from `V56`, the restrictions' floor in it), capped at the top
/// level, emitting a change.
fn set_stress_level(
    market_id: MarketId,
    market: &mut MarketState,
    global_floor: usize,
    max_level: usize,
    events: &mut Events,
) {
    let stress = &mut market.stress;
    let level = effective_level(stress, global_floor, max_level);
    if level != stress.level {
        stress.level = level;
        events.push(Event::StressChanged { market: market_id, level });
    }
}

/// Returns a market's effective stress level. It is the highest of the market's automatic level, its own floor and
/// `global_floor`, and at most `max_level`.
fn effective_level(stress: &StressState, global_floor: usize, max_level: usize) -> usize {
    stress.auto.max(stress.floor).max(global_floor).min(max_level)
}
