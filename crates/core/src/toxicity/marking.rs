//! A fill's markout from booking to its score: before `V54` as `markouts` queues it, and from `V54`
//! with its index, its quantity and the round trips it is part of.
//!
//! A fill's markout is there for matching while it is within the horizon: its due time is after the
//! sequenced time. The part of a fill that closes quantity matches the account's markouts in the
//! market newest-first, up to the quantity it closes, taking from each the quantity it still has
//! open; the part that opens quantity takes, the same way, from the quantity the account's opposite
//! fills just closed, so a close and the reopening after it are a round trip as an open and the close
//! after it are. Where a markout's fill was at the new fill's index, the quantity taken is a round
//! trip, and counts as matched on both. The quantity open on a markout is the part of its fill that
//! opened the position, so the open markouts are always the newest part of the position; a close-out
//! closes quantity too, but matches none and is not marked. A split ends matching for the fills
//! before it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::engine::Engine;
use crate::execution::Exec;
use crate::fixed::Rounding;
use crate::markouts::{Markout, markout_bps};
use crate::protocol::ProtocolVersion;
use crate::toxicity::HORIZON_MS;
use crate::toxicity::legs::Leg;
use crate::types::{MarketId, Side};

/// What booking a fill tells the score about it.
#[derive(Clone, Copy)]
pub(crate) struct FillMark {
    /// The account's position in the market before the fill.
    pub(crate) held: Fixed,
    pub(crate) qty: Fixed,
    /// The index the fill priced from.
    pub(crate) index: Fixed,
    pub(crate) price: Fixed,
    /// The FX index the fill converts to USD at; `None` for a USD market.
    pub(crate) fx: Option<Fixed>,
}

/// A fill's round-trip matching under way: the leg it is taking from, the quantity of the fill left to match there
/// and what it has matched there, and once the closing part is matched, what that matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Marking {
    leg: Leg,
    left: Fixed,
    matched: Fixed,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    closed_matched: Option<Fixed>,
}

impl Marking {
    /// Whether this is a matching of a fill on `side` that `mark` tells of, at a place its steps reach: on the part
    /// that closes, nothing matched yet of the part that opens, and on the part that opens, what the closing part
    /// matched within it; on either, what is left and what it matched within the part, as each markout it takes moves
    /// the one by the most it moves the other. Its quantities then sum to the fill's at most, as its end adds them.
    pub(crate) fn fits(&self, side: Side, mark: FillMark) -> bool {
        let closing = closing_of(side, mark);
        let within = |part: Fixed, value: Fixed| !value.is_negative() && value <= part;
        let (part, closed_fits) = match self.leg {
            Leg::Open => (closing, self.closed_matched.is_none()),
            Leg::Closed => (mark.qty - closing, self.closed_matched.is_some_and(|matched| within(closing, matched))),
        };
        let taken = self.left.raw().checked_add(self.matched.raw()).map(Fixed::from_raw);
        closed_fits && within(part, self.left) && within(part, self.matched) && taken.is_some_and(|taken| taken <= part)
    }
}

/// What a market's markouts are scored against in one pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MarkoutUnit {
    /// The market's listing names no floor, which none does from `V54`: its markouts score nothing.
    Unscored,
    /// No tradeable index yet: its due markouts wait.
    Waiting,
    /// The tradeable index, and the markout spread in bps.
    Ready(Fixed, Fixed),
}

impl Engine {
    /// Begins marking a booked fill (see the module docs), as booking it does (`execution::book`): from `V54`, a fill
    /// first matches round trips with the part that closes and then the part that opens, one markout at a time
    /// (`mark_next`); its markout is measured from its index, carries its quantity, the quantity it matched and the
    /// quantities it opened and closed that are left to match, and falls due `HORIZON_MS` later (`end_marking`). A
    /// close-out is not marked, though from `V54` the quantity it closes is no longer open. Before `V54` this queues
    /// the fill's markout, which matches nothing.
    pub(crate) fn begin_marking(&mut self, exec: &Exec, mark: FillMark) -> Marking {
        let (account, market, side) = (exec.account, exec.market, exec.side);
        if self.protocol_version >= ProtocolVersion::V54 {
            let closing = closing_of(side, mark);
            return Marking { leg: Leg::Open, left: closing, matched: Fixed::ZERO, closed_matched: None };
        }
        if !exec.liquidation {
            let quote = self.markets[&market].spec.quote_currency();
            let notional = quote.to_usd(mark.qty.mul(mark.price), mark.fx, Rounding::Down);
            let horizon_ms = self.params.as_ref().expect("callers check params are set").toxicity.horizon_ms;
            let (due, price, zero) = (self.now + horizon_ms, mark.price, Fixed::ZERO);
            let (qty, matched, open, closed) = (zero, zero, zero, zero);
            let elided = false;
            let markout = Markout { due, account, market, side, price, notional, qty, matched, open, closed, elided };
            self.record_markout(markout);
        }
        Marking { leg: Leg::Closed, left: Fixed::ZERO, matched: Fixed::ZERO, closed_matched: Some(Fixed::ZERO) }
    }

    /// Matches one more markout to the fill's round trips, newest first, the next taken from the lists' markout keys
    /// (`toxicity::legs`): whether it took one, so the matching goes on; once a leg has none left to take, the part
    /// that opens follows the part that closes, but for a close-out, which opens nothing and matches nothing.
    pub(crate) fn mark_next(&mut self, exec: &Exec, mark: FillMark, marking: &mut Marking) -> bool {
        loop {
            let at = (!exec.liquidation).then_some(mark.index);
            let key = (exec.account, exec.market, exec.side);
            if let Some(matched) = self.match_one(key, &mut marking.left, at, marking.leg) {
                marking.matched += matched;
                return true;
            }
            if marking.closed_matched.is_some() {
                return false;
            }
            // The closing part is matched: the fill's closed leg is what it did not match.
            marking.closed_matched = Some(marking.matched);
            if exec.liquidation {
                return false;
            }
            let opening = mark.qty - closing_of(exec.side, mark);
            (marking.leg, marking.left, marking.matched) = (Leg::Closed, opening, Fixed::ZERO);
        }
    }

    /// The queue index of the markout `mark_next` takes from next, as it would decide now, or `None` when it takes
    /// none.
    pub(crate) fn next_match(&self, exec: &Exec, mark: FillMark, marking: &Marking) -> Option<u64> {
        let key = (exec.account, exec.market, exec.side);
        let (mut leg, mut left, mut closed) = (marking.leg, marking.left, marking.closed_matched);
        loop {
            if left.is_positive()
                && let Some(at) = self.match_target(key, leg)
            {
                return Some(at);
            }
            if closed.is_some() || exec.liquidation {
                return None;
            }
            (leg, left, closed) = (Leg::Closed, mark.qty - closing_of(exec.side, mark), Some(Fixed::ZERO));
        }
    }

    /// Ends marking a fill whose round trips are matched: from `V54` queues its markout, but for a close-out's, and
    /// returns the quantity it closes that it matched as a round trip.
    pub(crate) fn end_marking(&mut self, exec: &Exec, mark: FillMark, marking: &Marking) -> Fixed {
        let closed_matched = marking.closed_matched.expect("a fill's matching is done");
        if self.protocol_version < ProtocolVersion::V54 || exec.liquidation {
            return closed_matched;
        }
        let (account, market, side) = (exec.account, exec.market, exec.side);
        let quote = self.markets[&market].spec.quote_currency();
        let notional = quote.to_usd(mark.qty.mul(mark.price), mark.fx, Rounding::Down);
        let closing = closing_of(side, mark);
        let (opening, opened_matched) = (mark.qty - closing, marking.matched);
        let (due, price, qty) = (self.now + HORIZON_MS, mark.index, mark.qty);
        let (matched, open, closed) =
            (closed_matched + opened_matched, opening - opened_matched, closing - closed_matched);
        let newest = self.markouts.back().is_none_or(|last| last.due <= due);
        let elided = false;
        self.record_markout(Markout {
            due,
            account,
            market,
            side,
            price,
            notional,
            qty,
            matched,
            open,
            closed,
            elided,
        });
        self.index_markout(newest);
        closed_matched
    }

    /// From `V54`, scores `markout`, taken from the front of the queue once it has fallen due: the share of its fill
    /// no round trip matched, against its market's tradeable index now, in standard errors of the market's markout
    /// spread (see `toxicity`), into its account's score, from `V98` its standing account's. A markout with no
    /// tradeable index waits for one, and is handed back; one still waiting a horizon after it fell due, or one fully
    /// matched, is dropped unscored. `units` holds each market's unit as the pass has worked it out.
    pub(crate) fn score_toxicity_markout(
        &mut self,
        markout: Markout,
        units: &mut BTreeMap<MarketId, MarkoutUnit>,
    ) -> Option<Markout> {
        let now = self.now;
        self.retire_markout(&markout);
        let unmatched = markout.qty - markout.matched;
        if now - markout.due > HORIZON_MS || !unmatched.is_positive() {
            return None;
        }
        let unit = *units.entry(markout.market).or_insert_with(|| self.markout_unit(markout.market));
        let (index, spread) = match unit {
            MarkoutUnit::Unscored => return None,
            MarkoutUnit::Waiting => return Some(markout),
            MarkoutUnit::Ready(index, spread) => (index, spread),
        };
        let errors = markout_bps(&markout, index).div_rounded(spread, Rounding::Up);
        let notional = markout.notional.mul_div(unmatched, markout.qty, Rounding::Down);
        let share = unmatched.div_rounded(markout.qty, Rounding::Down);
        // From `V98` a sub-account's markout scores its owner (`sub_accounts::standing`).
        let scored = self.standing(markout.account);
        let score = self.toxicity_scores.entry(scored).or_default();
        *score = score.decayed_to(now);
        score.fold(notional, share, errors);
        // From `V79` the score may move the add-on of every account it prices, which their levels' keys read.
        self.refresh_level_inputs(scored);
        None
    }

    /// What `market`'s markouts score against now.
    fn markout_unit(&self, market: MarketId) -> MarkoutUnit {
        let Some(spread) = self.markout_spread_bps(market) else { return MarkoutUnit::Unscored };
        match self.tradeable_index(market) {
            Some((index, _)) => MarkoutUnit::Ready(index, spread),
            None => MarkoutUnit::Waiting,
        }
    }
}

/// The part of a fill on `side` that closes the position `mark` holds before it.
fn closing_of(side: Side, mark: FillMark) -> Fixed {
    let closes = !mark.held.is_zero() && mark.held.signum() != side.sign();
    if closes { mark.qty.min(mark.held.abs()) } else { Fixed::ZERO }
}
