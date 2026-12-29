//! Booking a priced fill: its position, cash and results at once, then the round trips it matches one markout a
//! unit (`toxicity::marking`), then its markout and volume. A fill's caller prices it and calls its booking as a task
//! (`Task::Book`), or books it at once (`Engine::book`).

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::engine::Engine;
use crate::event::Fill;
use crate::execution::{Exec, Priced, profit_fee};
use crate::fixed::Rounding;
use crate::holding_fee;
use crate::machine::work::{Outcome, Step};
use crate::toxicity::{FillMark, Marking};
use crate::types::Millis;

/// A priced fill being booked.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Booking {
    pub(crate) exec: Exec,
    pub(crate) priced: Priced,
    /// Once its position and cash are booked: what its event and markout are built from, and the round trips
    /// it is matching.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) booked: Option<Booked>,
}

/// What a fill's booking has set and the event it ends with reads.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Booked {
    /// The account's position in the market before the fill, and after it.
    pub(crate) held: Fixed,
    pub(crate) position: Fixed,
    pub(crate) realised_pnl: Fixed,
    pub(crate) fee: Fixed,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) hold_ms: Option<Millis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) profit_fee_bps: Option<i64>,
    pub(crate) marking: Marking,
}

impl Booking {
    /// The booking of `exec` at `priced`, not yet begun.
    pub(crate) fn new(exec: Exec, priced: Priced) -> Self {
        Self { exec, priced, booked: None }
    }
}

impl Booked {
    /// What the fill tells the score about itself.
    pub(crate) fn mark(&self, priced: &Priced) -> FillMark {
        FillMark { held: self.held, qty: priced.qty, index: priced.mid, price: priced.price, fx: priced.fx }
    }
}

impl Engine {
    /// Books a priced fill at once: the position, from `V55` its open time, the market aggregates, realised PnL in
    /// USD (rounded down) and the profit fee at the closed slice's hold against house cash, the PnL in the account's
    /// emission period result, a markout to score the flow later (`Engine::mark_fill`), and from `V59` its notional
    /// in the account's volume (`Engine::count_volume`).
    pub(crate) fn book(&mut self, exec: &Exec, priced: Priced) -> Fill {
        let mut booked = self.book_start(exec, &priced);
        let mark = booked.mark(&priced);
        while self.mark_next(exec, mark, &mut booked.marking) {}
        self.book_finish(exec, &priced, &booked)
    }

    /// Books `booking`'s position and cash, its round trips left to match.
    pub(crate) fn begin_booking(&mut self, booking: &mut Booking) {
        booking.booked = Some(self.book_start(&booking.exec, &booking.priced));
    }

    /// One step of a fill's booking: its position and cash first, then one markout it matches a unit, then its
    /// markout and volume, handing back the fill.
    pub(crate) fn step_booking(&mut self, booking: &mut Booking) -> Step {
        let Booking { exec, priced, booked } = booking;
        let booked = booked.get_or_insert_with(|| self.book_start(exec, priced));
        let mark = booked.mark(priced);
        if self.mark_next(exec, mark, &mut booked.marking) {
            return Step::Yield;
        }
        Step::Return(Outcome::Booked(Box::new(self.book_finish(exec, priced, booked))))
    }

    /// Books the fill's position, open time, market aggregates, realised PnL, profit fee and emission period result,
    /// and begins its round-trip matching.
    fn book_start(&mut self, exec: &Exec, priced: &Priced) -> Booked {
        let guaranteed_before = self.guaranteed_contribution(exec.account, exec.market);
        let (hold, fee_bps) = self.close_fee_terms(exec.account, exec.market);
        let (version, now, clamp_hold) = (self.protocol_version, self.hold_clock_time(), self.add_clamp_hold());
        let market = self.markets.get_mut(&exec.market).expect("priced against this market");
        let acct = self.accounts.get_mut(&exec.account).expect("priced for this account");

        let pos = acct.positions.entry(exec.market).or_default();
        let held = pos.qty;
        market.client_qty -= pos.qty;
        market.client_cost -= pos.cost();
        let realised = pos.apply(priced.delta, priced.price, version);
        let realised_pnl = market.spec.quote_currency().to_usd(realised, priced.fx, Rounding::Down);
        market.client_qty += pos.qty;
        market.client_cost += pos.cost();
        // A position the fill closes stays, at no units, until the booking ends (`book_finish`), so the levels its
        // caller removes then are never left without it at a unit's end.
        let position = pos.qty;
        holding_fee::move_open_time(version, &mut acct.opened_at, exec.market, (held, position), (now, clamp_hold));
        let (hold_ms, profit_fee_bps) = holding_fee::closed_terms(held, priced.delta, hold, fee_bps);
        let fee = profit_fee(realised_pnl, fee_bps, version);
        acct.balance += realised_pnl - fee;
        self.house_cash -= realised_pnl - fee;

        self.record_position(exec.account, exec.market);
        self.record_period_result(exec.account, realised_pnl, Fixed::ZERO);
        let guaranteed_after = self.guaranteed_contribution(exec.account, exec.market);
        self.move_guaranteed(exec.market, guaranteed_before, guaranteed_after);
        let mark = FillMark { held, qty: priced.qty, index: priced.mid, price: priced.price, fx: priced.fx };
        let marking = self.begin_marking(exec, mark);
        Booked { held, position, realised_pnl, fee, hold_ms, profit_fee_bps, marking }
    }

    /// Removes the position the fill closed, queues the fill's markout once its round trips are matched, counts its
    /// volume and gives its event.
    fn book_finish(&mut self, exec: &Exec, priced: &Priced, booked: &Booked) -> Fill {
        if booked.position.is_zero() {
            let acct = self.accounts.get_mut(&exec.account).expect("priced for this account");
            acct.positions.remove(&exec.market);
            self.record_position(exec.account, exec.market);
        }
        let mark = booked.mark(priced);
        let closed_matched = self.end_marking(exec, mark, &booked.marking);
        self.count_volume(exec, &mark, closed_matched);
        Fill {
            account: exec.account,
            order_id: exec.order_id,
            market: exec.market,
            side: exec.side,
            qty: priced.qty,
            price: priced.price,
            index: priced.mid,
            spread_bps: priced.spread_bps,
            realised_pnl: booked.realised_pnl,
            fx_index: priced.fx,
            profit_fee: booked.fee,
            hold_ms: booked.hold_ms,
            profit_fee_bps: booked.profit_fee_bps,
            position: booked.position,
            liquidation: exec.liquidation,
        }
    }
}
