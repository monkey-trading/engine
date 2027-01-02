//! Venue prices and marks: storing a market's quotes, and marking it and the markets that convert
//! at its index from them. What the marks set off, a market's guaranteed stops, resting orders, levels and
//! close-outs, runs as a task (`Indices`), one market's walk after another.

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::bounds::{MAX_QUOTE_SOURCES, check_quotes};
use crate::closeout::{CloseoutWalk, Site};
use crate::corporate::Adjustment;
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::execution::RestingWalk;
use crate::levels::LevelRound;
use crate::machine::work::{Outcome, Step, Task};
use crate::market::QuoteCurrency;
use crate::pre_open::Reopening;
use crate::price::{Index, MAX_QUOTE_LEAD_MS, SourceQuote};
use crate::protocol::ProtocolVersion;
use crate::types::MarketId;

/// What new marks set off, under way: the markets marked, in the order they were, each with its index mid, and those
/// whose close-outs the marks call for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Indices {
    pub(crate) marked: Vec<(MarketId, Fixed)>,
    pub(crate) closeouts: Vec<MarketId>,
    pub(crate) stage: IndicesStage,
    /// The market of its stage it is at.
    #[serde(default)]
    pub(crate) at: usize,
}

/// Which of the marks' consequences is under way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum IndicesStage {
    Guarantees,
    Derived,
    Triggers(MarketStep),
    Closeouts,
}

/// Where one marked market's triggers are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MarketStep {
    Begin,
    Resting,
    Levels,
    Done,
}

impl Engine {
    /// Before `V12`, stores venue quotes, then marks the market from them (`reprice`). From `V12`,
    /// `apply` stores them and brings every market to the sequenced time instead.
    pub(crate) fn on_prices(
        &mut self,
        market_id: MarketId,
        quotes: &[SourceQuote],
        events: &mut Events,
    ) -> Option<Task> {
        if self.store_quotes(market_id, quotes, events) { self.reprice(market_id, events) } else { None }
    }

    /// Stores venue quotes, refusing one by one the malformed ones, those stamped more than
    /// `MAX_QUOTE_LEAD_MS` after the sequenced time, and those for a futures contract the market
    /// does not take (`MarketState::quotes_for`); a quote for the contract the market has just
    /// rolled off is dropped without a rejection, as feeds send it until they learn of the roll.
    /// From `V12`, a quote stamped ahead is stored as stamped at the sequenced time. From `V21`, a
    /// quote is refused unless its market stays open from its venue stamp to the sequenced time
    /// (`MarketState::in_session`), so no quote from outside the session it prices ever counts.
    /// From `V114` a price with more quotes, or a source's name or contract's code longer, than its cap stores
    /// none, and a quote from a new source the market has no room for, once the quotes past its freshness window have
    /// given theirs up, is refused (`bounds`). From `V122` a quote from a source the market's listing does not name,
    /// or for a contract the market takes that its listing does not map to the source, is refused (`market::sources`).
    /// Returns whether the market is listed.
    pub(crate) fn store_quotes(&mut self, market_id: MarketId, quotes: &[SourceQuote], events: &mut Events) -> bool {
        let now = self.now;
        let v12 = self.protocol_version >= ProtocolVersion::V12;
        let v21 = self.protocol_version >= ProtocolVersion::V21;
        let v114 = self.protocol_version >= ProtocolVersion::V114;
        let v122 = self.protocol_version >= ProtocolVersion::V122;
        let pending_split = self
            .pending_corporate()
            .map(|(_, p)| p)
            .filter(|p| {
                p.instruction.market == market_id
                    && p.failure.is_none()
                    && matches!(p.instruction.adjustment, Adjustment::Split { .. })
                    && p.instruction.ex_open > now
            })
            .map(|p| (p.instruction.previous_close, p.instruction.ex_open))
            .min();
        let Some(market) = self.markets.get_mut(&market_id) else {
            events.push(Event::PricesRejected { market: market_id, reason: "unknown market".into() });
            return false;
        };
        if market.corporate_action_blocked {
            events.push(Event::PricesRejected {
                market: market_id,
                reason: "quote units are blocked by a failed split".into(),
            });
            return false;
        }
        if market.spec.derived_mark() {
            let kind = if market.spec.option().is_some() { "an option series" } else { "a binary" };
            events.push(Event::PricesRejected { market: market_id, reason: format!("{kind} takes no venue quotes") });
            return false;
        }
        // From `V114` a price past a cap stores none of its quotes, and its refusal names the cap alone (`bounds`).
        if v114 && let Err(reason) = check_quotes(quotes) {
            events.push(Event::PricesRejected { market: market_id, reason });
            return true;
        }
        for quote in quotes {
            if pending_split.is_some_and(|(close, open)| now >= close || quote.ts >= open) {
                events.push(Event::PricesRejected {
                    market: market_id,
                    reason: "quote units are ambiguous during a pending split closure".into(),
                });
                continue;
            }
            if market.last_split_at.is_some_and(|at| quote.ts < at) {
                events
                    .push(Event::PricesRejected { market: market_id, reason: "quote predates the last split".into() });
                continue;
            }
            if !quote.is_well_formed() {
                let reason = format!("malformed quote from {}", quote.source);
                events.push(Event::PricesRejected { market: market_id, reason });
                continue;
            }
            if v122 && let Some(reason) = market.spec.unlisted_source(quote) {
                events.push(Event::PricesRejected { market: market_id, reason });
                continue;
            }
            let lead_ms = quote.ts.saturating_sub(now);
            if lead_ms > MAX_QUOTE_LEAD_MS {
                let reason = format!("quote from {} stamped {lead_ms}ms ahead of the sequenced time", quote.source);
                events.push(Event::PricesRejected { market: market_id, reason });
                continue;
            }
            if v21 && !market.in_session(quote.ts, now) {
                let reason = format!("quote from {} stamped or sequenced outside one open session", quote.source);
                events.push(Event::PricesRejected { market: market_id, reason });
                continue;
            }
            // From `V12`, a quote stamped ahead counts from the sequenced time it arrived by, so a
            // venue whose clock leads still counts.
            let quote = SourceQuote { ts: if v12 { quote.ts.min(now) } else { quote.ts }, ..quote.clone() };
            if market.rolled_off(quote.contract.as_deref()) {
                continue;
            }
            // From `V122` a contract the market takes is taken only from a source its listing maps it to.
            let taken = market.quotes_for(quote.contract.as_deref()).is_some();
            if v122
                && taken
                && let Some(reason) = market.spec.unmapped_contract(&quote)
            {
                events.push(Event::PricesRejected { market: market_id, reason });
                continue;
            }
            let max_age_ms = market.spec.price_rules().max_age_ms;
            let Some(held) = market.quotes_for_mut(quote.contract.as_deref()) else {
                let contract = quote.contract.as_deref().unwrap_or("none");
                let reason =
                    format!("quote from {} for contract {contract}, which the market does not take", quote.source);
                events.push(Event::PricesRejected { market: market_id, reason });
                continue;
            };
            // A stored quote stamped after the sequenced time does not count yet, so it never holds
            // back a replacement.
            if v114 && !held.contains_key(&quote.source) && held.len() >= MAX_QUOTE_SOURCES {
                // A quote older than the freshness window never counts again, so it gives its place up.
                held.retain(|_, old| old.ts >= now.saturating_sub(max_age_ms));
                if held.len() >= MAX_QUOTE_SOURCES {
                    let reason = format!("a market holds quotes from at most {MAX_QUOTE_SOURCES} sources a contract");
                    events.push(Event::PricesRejected { market: market_id, reason });
                    continue;
                }
            }
            if held.get(&quote.source).is_none_or(|old| quote.ts >= old.ts || old.ts > now) {
                held.insert(quote.source.clone(), quote);
            }
        }
        true
    }

    /// Marks a market from its stored quotes, as a price update does: if it is open with a valid
    /// index, processes it at that index (`process_indices`), whose consequences the task it gives runs.
    pub(crate) fn reprice(&mut self, market_id: MarketId, events: &mut Events) -> Option<Task> {
        self.refresh_session(market_id, events);
        let market = &self.markets[&market_id];
        if !market.open || self.params.is_none() {
            return None;
        }
        let index = market.index(self.now).ok()?;
        Some(Task::Indices(self.process_indices(&[(market_id, index)], events)))
    }

    /// From `V12`, brings every market to the sequenced time: refreshes every session, then
    /// processes each market whose index differs from the one it was last processed at, as when it
    /// opens, a quote ages out, its FX market gains or loses a price, or its listing or the
    /// parameters change, and `priced`, whose quotes a price command has just stored or whose
    /// listing others convert at, whenever it has an index, as a price update does, and from `V112`
    /// a market whose pre-open window has ended, at its reopening. From `V21`, markets priced from
    /// futures roll first where a roll is due. Its cost per command grows with the listed markets,
    /// which only operator commands add. What the marks set off is left to the task it gives.
    pub(crate) fn begin_advance(&mut self, priced: &[MarketId], events: &mut Events) -> Indices {
        self.refresh_all_sessions(events);
        if self.protocol_version >= ProtocolVersion::V21 {
            self.roll_futures(events);
        }
        self.open_reopenings(events);
        let ids: Vec<MarketId> = self.markets.keys().copied().collect();
        let changed: Vec<(MarketId, Index)> = ids
            .into_iter()
            .filter_map(|market_id| {
                let index = self.live_index(market_id);
                if self.markets[&market_id].processed_index != index {
                    // Taken for change only when it moves, so the state root rehashes those alone.
                    self.markets.get_mut(&market_id).expect("listed above").processed_index = index;
                } else if !priced.contains(&market_id) && !self.reopens(market_id) {
                    return None;
                }
                index.map(|index| (market_id, index))
            })
            .collect();
        self.process_indices(&changed, events)
    }

    /// The index a fill in the market would use at the sequenced time, from its own quotes, or
    /// `None` while it is closed, before parameters are set, while its quotes give no valid index,
    /// or while its FX market has no price. A market that converts at its own index has an FX price
    /// whenever that index converts, as processing it takes its FX mark from that index.
    pub(crate) fn live_index(&self, market_id: MarketId) -> Option<Index> {
        if !self.markets[&market_id].open {
            return None;
        }
        self.priced_index(market_id)
    }

    /// The index `live_index` gives, whether or not the market is open: its own quotes' index, once the parameters
    /// are set, while its FX market has a price.
    pub(crate) fn priced_index(&self, market_id: MarketId) -> Option<Index> {
        self.params.as_ref()?;
        let market = &self.markets[&market_id];
        let index = market.index(self.now).ok()?;
        let currency = market.spec.quote_currency();
        let fx_priced = if currency.fx_market() == Some(market_id) {
            currency.converts_at(index.mid)
        } else {
            self.live_fx(market_id).is_ok()
        };
        fx_priced.then_some(index)
    }

    /// Marks markets at new indices, as a price update does: each index becomes the FX mark of the
    /// markets that convert at it, and each market in `indices`, and each other one whose FX mark
    /// moved and that has a price from its own quotes, takes its mark, unless its FX market has no
    /// price. Each step runs over every market before the next: only once every mark is set does
    /// each marked market update its stress (before `V13`), then trigger its resting orders and, from
    /// `V79`, its levels, and then close-outs run in every market whose value moved: the task it gives,
    /// run as `Engine::step_indices` says.
    fn process_indices(&mut self, indices: &[(MarketId, Index)], events: &mut Events) -> Indices {
        let ids: Vec<MarketId> = indices.iter().map(|(id, _)| *id).collect();
        // The markets each index converts, apart from the FX market itself: those outside `indices`
        // are marked below from their own quotes, and those in it already have their index.
        let mut dependents: Vec<MarketId> = Vec::new();
        let mut fx_moved: Vec<MarketId> = Vec::new();
        for (market_id, index) in indices {
            for dependent in self.mark_fx(*market_id, index.mid) {
                let moved = if ids.contains(&dependent) { &mut fx_moved } else { &mut dependents };
                if dependent != *market_id && !moved.contains(&dependent) {
                    moved.push(dependent);
                }
            }
        }
        let mut marked: Vec<(MarketId, Index)> =
            indices.iter().copied().filter(|(id, index)| self.set_mark(*id, *index)).collect();
        for &dependent in &dependents {
            self.refresh_session(dependent, events);
            if let Some(index) = self.live_index(dependent)
                && self.set_mark(dependent, index)
            {
                marked.push((dependent, index));
            }
        }
        // From `V12`, a market an FX index made dealable is processed at its index as of now.
        if self.protocol_version >= ProtocolVersion::V12 {
            for (id, index) in &marked {
                if self.markets[id].processed_index != Some(*index) {
                    self.markets.get_mut(id).expect("marked above").processed_index = Some(*index);
                }
            }
        }
        // From V13 each fill and the end of each command re-evaluate stress instead.
        if self.protocol_version < ProtocolVersion::V13 {
            for (id, index) in &marked {
                self.update_stress(*id, index.mid, index.divergence_bps, events);
            }
        }
        // A new FX mark moves the USD value of every market that took it, marked or not.
        let moved = |id: &MarketId| marked.iter().any(|(m, _)| m == id) || fx_moved.contains(id);
        let closeouts: Vec<MarketId> = ids.iter().copied().filter(moved).chain(dependents.iter().copied()).collect();
        let marked = marked.into_iter().map(|(id, index)| (id, index.mid)).collect();
        Indices { marked, closeouts, stage: IndicesStage::Guarantees, at: 0 }
    }

    /// One step of what new marks set off. From `V103` every marked market's guaranteed stops settle before any
    /// market's resting orders are checked, so a knock-out's level fires before an order of its underlying, which
    /// could not otherwise see the knock-out closed at its level, is judged against its marked loss. Then each
    /// marked market's derived marks, from `V104` its option series' and from `V107` its binaries'. Then each marked
    /// market in turn reopens from its pre-open window, from `V112`, or fires its guaranteed stops (from `V97`, before
    /// `V103`), its resting orders and its levels. Then the close-outs of each market whose value moved.
    pub(crate) fn step_indices(&mut self, task: &mut Indices) -> Step {
        loop {
            let market = task.marked.get(task.at).map(|(id, _)| *id);
            match task.stage {
                IndicesStage::Guarantees if self.protocol_version >= ProtocolVersion::V103 => {
                    let Some(id) = market else {
                        (task.stage, task.at) = (IndicesStage::Derived, 0);
                        continue;
                    };
                    task.at += 1;
                    if !self.markets[&id].guaranteed_notional.is_zero() {
                        return Step::Call(LevelRound::task(id, true));
                    }
                }
                IndicesStage::Guarantees => task.stage = IndicesStage::Derived,
                IndicesStage::Derived => {
                    if self.protocol_version >= ProtocolVersion::V104 {
                        for (id, mid) in &task.marked {
                            self.mark_options(*id, *mid, None);
                        }
                    }
                    if self.protocol_version >= ProtocolVersion::V107 {
                        task.marked.iter().for_each(|(id, _)| self.mark_binaries(*id));
                    }
                    (task.stage, task.at) = (IndicesStage::Triggers(MarketStep::Begin), 0);
                }
                IndicesStage::Triggers(step) => {
                    let Some(id) = market else {
                        (task.stage, task.at) = (IndicesStage::Closeouts, 0);
                        continue;
                    };
                    let next = |step| IndicesStage::Triggers(step);
                    match step {
                        MarketStep::Begin => {
                            // From `V112` a market whose pre-open window has ended reopens at its index (`pre_open`).
                            if self.reopens(id) {
                                task.stage = next(MarketStep::Done);
                                return Step::Call(Reopening::task(id));
                            }
                            task.stage = next(MarketStep::Resting);
                            let guarded = self.protocol_version >= ProtocolVersion::V97
                                && !self.markets[&id].guaranteed_notional.is_zero();
                            if guarded && self.protocol_version < ProtocolVersion::V103 {
                                return Step::Call(LevelRound::task(id, true));
                            }
                        }
                        MarketStep::Resting => {
                            task.stage = next(MarketStep::Levels);
                            return Step::Call(RestingWalk::task(id));
                        }
                        MarketStep::Levels => {
                            task.stage = next(MarketStep::Done);
                            return Step::Call(LevelRound::task(id, false));
                        }
                        MarketStep::Done => (task.stage, task.at) = (next(MarketStep::Begin), task.at + 1),
                    }
                }
                IndicesStage::Closeouts => {
                    let Some(id) = task.closeouts.get(task.at).copied() else { return Step::Return(Outcome::Done) };
                    task.at += 1;
                    return Step::Call(Task::Closeouts(CloseoutWalk::new(Site::Market(id))));
                }
            }
        }
    }

    /// Marks a market at `index`, its live index, and returns true, unless its FX market has no
    /// price: then it has none either, keeps its last mark, and this returns false.
    fn set_mark(&mut self, market_id: MarketId, index: Index) -> bool {
        if self.live_fx(market_id).is_err() {
            return false;
        }
        self.markets.get_mut(&market_id).expect("market exists").mark = Some(index.mid);
        self.note_fresh_mark(market_id);
        true
    }

    /// Sets `mid` as the FX mark of every market that converts at `fx_market`'s index and that `mid`
    /// can convert, and returns those markets.
    fn mark_fx(&mut self, fx_market: MarketId, mid: Fixed) -> Vec<MarketId> {
        let converts = |currency: QuoteCurrency| currency.fx_market() == Some(fx_market) && currency.converts_at(mid);
        let marked: Vec<MarketId> =
            self.markets.iter().filter(|(_, m)| converts(m.spec.quote_currency())).map(|(id, _)| *id).collect();
        // Only the markets it marks are taken for change, so the state root rehashes those alone.
        marked.iter().for_each(|id| self.markets.get_mut(id).expect("found above").fx_mark = Some(mid));
        marked
    }
}
