//! A trader's order in a binary market: a market order, filled at the live quote.
//!
//! A buy takes yes contracts up, or no contracts down, at the quote's ask; a sell takes yes down, or no up, at its
//! bid, so a contract held long is yes and one held short is no. The price of a yes contract is the yes price, the
//! price of a no contract one less it. An order that would cross zero is refused: a sell never turns a yes holding
//! into a no one. The price paid is the most a holder can lose, and it leaves the account's cash when the fill books
//! (`withdrawable`), with no margin, close-out or financing. A fill also pays no fee and adds nothing to the account's
//! weight in the MONKEY emissions.
//!
//! A binary market's cut-off comes the duration `BinaryExpiry::cutoff_ms` before its expiry, and
//! `BinarySpec::cutoff_ms` gives that instant. Nothing trades in the market from its cut-off until it
//! settles. When a close-out sells an account's bets back, it leaves each bet that is past its cut-off, or that has no
//! quote, to settle (`Engine::sell_back_bets`).

use std::ops::Bound;

use serde::{Deserialize, Serialize};

use super::caps::StrikeBook;
use super::{BinaryFilled, BinaryQuote};
use crate::Fixed;
use crate::account::Position;
use crate::command::{OrderKind, OrderRequest};
use crate::engine::Engine;
use crate::event::{Event, Events, Reject};
use crate::fixed::Rounding;
use crate::machine::Progress;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId, Side};

/// The sale of an account's bets back at the quote, in market order: the last market it sold or tried.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BetSale {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) after: Option<MarketId>,
}

fn unavailable(reason: impl Into<String>) -> Reject {
    Reject::BinaryUnavailable { reason: reason.into() }
}

/// What a fill does to a holding and the cash around it.
struct Booking {
    after: Position,
    /// Contracts the fill opens or adds.
    opens: Fixed,
    /// The premium the account pays in, or the cash it is paid out.
    paid_in: Fixed,
    paid_out: Fixed,
    /// The premiums outstanding after it, and the clients' holdings of the market after it.
    book: StrikeBook,
}

/// The collateral behind a holding: the price paid per contract, or one less it for a no holding, over its contracts.
pub(super) fn collateral(holding: &Position) -> Fixed {
    let per = if holding.qty.is_negative() { Fixed::from_int(1) - holding.entry } else { holding.entry };
    holding.qty.abs().mul(per)
}

impl Engine {
    /// Checks the shape of an order in a binary market.
    /// Error cases:
    /// - an order that is not a market order, or names a take profit, stop loss, trail or guaranteed stop
    /// - a quantity that is not a whole number of contracts, or is at most zero or above `Fixed::MAX_INPUT`
    /// - a quoted price that is not in (0, 1)
    /// - an account that has never been credited
    pub(crate) fn check_binary_order(&self, req: &OrderRequest) -> Result<(), Reject> {
        let OrderKind::Market { quoted, .. } = req.kind else {
            return Err(unavailable("a binary takes market orders only"));
        };
        if req.take_profit.is_some() || req.stop_loss.is_some() || req.trail_bps.is_some() || req.guaranteed_stop {
            return Err(unavailable("a binary takes no level"));
        }
        let whole = req.qty.raw() % Fixed::from_int(1).raw() == 0;
        if !whole || !req.qty.is_positive() || !req.qty.is_valid_input() {
            return Err(unavailable("a binary is bought in whole contracts of at least one"));
        }
        if !quoted.is_positive() || quoted >= Fixed::from_int(1) {
            return Err(unavailable("the quoted yes price is between 0 and 1"));
        }
        if !self.accounts.contains_key(&req.account) {
            return Err(Reject::InvalidOrder { reason: "account has never been credited".into() });
        }
        Ok(())
    }

    /// Fills the order `req` in a binary market, emitting its acceptance and fill or its refusal.
    pub(crate) fn fill_binary(&mut self, req: &OrderRequest, events: &mut Events) {
        match self.book_binary(req, false) {
            Ok(filled) => {
                let order_id = self.alloc_order_id();
                events.push(Event::OrderAccepted { account: req.account, client_id: req.client_id, order_id });
                events.push(Event::BinaryFilled(filled));
            }
            Err(reason) => events.push(Event::OrderRejected { account: req.account, client_id: req.client_id, reason }),
        }
    }

    /// The holding after `qty` contracts are bought or sold at `quote`, the cash it moves and the market's holdings.
    fn price_binary(&self, req: &OrderRequest, held: &Position, quote: &BinaryQuote) -> Result<Booking, Reject> {
        let one = Fixed::from_int(1);
        let market = &self.markets[&req.market];
        let delta = if req.side == Side::Buy { req.qty } else { -req.qty };
        let new_qty = held.qty + delta;
        if !held.qty.is_zero() && !new_qty.is_zero() && held.qty.signum() != new_qty.signum() {
            return Err(unavailable("a sell does not turn yes into no, nor a buy no into yes: close first"));
        }
        let mut book = market.strike_book();
        let (mut opens, mut paid_in, mut paid_out) = (Fixed::ZERO, Fixed::ZERO, Fixed::ZERO);
        let after = if new_qty.abs() > held.qty.abs() {
            // Opens or adds: yes at the ask, no at one less the bid.
            opens = req.qty;
            let per = if delta.is_positive() { quote.ask } else { one - quote.bid };
            paid_in = req.qty.mul(per);
            let total = collateral(held) + paid_in;
            // The entry averages in the house's favour: a yes entry down, so a no entry up.
            let per_held = total.div_rounded(new_qty.abs(), Rounding::Down);
            let entry = if delta.is_positive() { per_held } else { one - per_held };
            Position { qty: new_qty, entry }
        } else {
            let (per_out, per_held) =
                if held.qty.is_positive() { (quote.bid, held.entry) } else { (one - quote.ask, one - held.entry) };
            paid_out = req.qty.mul(per_out);
            let released = req.qty.mul(per_held);
            if held.qty.is_positive() {
                book.yes_paid -= released;
            } else {
                book.no_paid -= released;
            }
            Position { qty: new_qty, entry: held.entry }
        };
        if opens.is_positive() {
            let added = collateral(&after) - collateral(held);
            if delta.is_positive() {
                book.yes += opens;
                book.yes_paid += added;
            } else {
                book.no += opens;
                book.no_paid += added;
            }
        } else if held.qty.is_positive() {
            book.yes -= req.qty;
        } else {
            book.no -= req.qty;
        }
        Ok(Booking { after, opens, paid_in, paid_out, book })
    }

    /// Prices, checks and books one order in a binary market.
    /// Error cases:
    /// - past the market's cut-off, or with no quote: the volatility level stale, the index missing or the spread
    ///   past the expiry's largest
    /// - a quote past the client's bound: the ask above the quoted price plus the bound for a buy, the bid below it
    ///   less the bound for a sell
    /// - an order that crosses zero, or one that adds in a reduce-only market or is reduce-only and adds
    /// - an addition the account's withdrawable cash does not cover, or any fill that raises a measure of the house's
    ///   loss past its cap
    ///
    /// A `forced` sale, a close-out's, takes the quote as it stands and is never refused for a bound, a reduce-only
    /// market, cash or a cap.
    fn book_binary(&mut self, req: &OrderRequest, forced: bool) -> Result<BinaryFilled, Reject> {
        let spec = self.binary_spec(req.market).ok_or_else(|| unavailable("not a binary market"))?;
        if self.now >= spec.cutoff_ms() {
            return Err(unavailable("past the cut-off: nothing trades until settlement"));
        }
        let quote = self.binary_quote(req.market).map_err(unavailable)?;
        let OrderKind::Market { quoted, max_slippage_bps } = req.kind else {
            return Err(unavailable("a binary takes market orders only"));
        };
        let house_bound = self.markets[&req.market].spec.max_slippage_bps;
        let bound = Fixed::from_bps(max_slippage_bps.map_or(house_bound, |client| client.clamp(0, house_bound)));
        let past = match req.side {
            Side::Buy => quote.ask > quoted + bound,
            Side::Sell => quote.bid < quoted - bound,
        };
        if past && !forced {
            return Err(unavailable("the quote moved past the bound"));
        }
        let held = self.binary_holding(req.account, req.market).unwrap_or_default();
        let booking = self.price_binary(req, &held, &quote)?;
        if booking.opens.is_positive() && !forced {
            let market = &self.markets[&req.market];
            if self.is_reduce_only(market) || self.is_reduce_only(&self.markets[&spec.underlying]) || req.reduce_only {
                return Err(unavailable("only a reduction is taken"));
            }
            if booking.paid_in > self.withdrawable(req.account) {
                return Err(unavailable("the price is more than the account's withdrawable cash"));
            }
        }
        if !forced {
            let before = self.markets[&req.market].strike_book();
            self.check_binary_caps(req.market, before, booking.book).map_err(unavailable)?;
        }
        let price = if req.side == Side::Buy { quote.ask } else { quote.bid };
        let cash = booking.paid_out - booking.paid_in;
        let acct = self.accounts.get_mut(&req.account).expect("checked above");
        acct.balance += cash;
        if booking.after.qty.is_zero() {
            acct.binaries.remove(&req.market);
        } else {
            acct.binaries.insert(req.market, booking.after);
        }
        self.house_cash -= cash;
        let counted = self.protocol_version >= ProtocolVersion::V116;
        let market = self.markets.get_mut(&req.market).expect("checked above");
        market.set_strike_book(booking.book);
        let moved = if booking.after.qty.is_zero() {
            market.binary_holders.remove(&req.account).then_some(-1)
        } else {
            market.binary_holders.insert(req.account).then_some(1)
        };
        if let Some(moved) = moved.filter(|_| counted) {
            market.count_holders(moved);
        }
        self.record_binary(req.account, req.market);
        Ok(BinaryFilled {
            account: req.account,
            market: req.market,
            side: req.side,
            qty: req.qty,
            price,
            cash,
            held: booking.after.qty,
        })
    }

    /// Whether a sale back of a holding at `market` goes through now: a binary market before its cut-off, at a quote.
    /// A forced sale of a whole holding meets no other refusal (`Engine::book_binary`).
    pub(crate) fn sells_back(&self, market: MarketId) -> bool {
        self.binary_spec(market).is_some_and(|spec| self.now < spec.cutoff_ms()) && self.binary_quote(market).is_ok()
    }

    /// Sells back the holdings of `account` after `sale`'s last at the quote, in market order, as a close-out does
    /// before it writes a debt off, the next alone when `stepping`, else every one, and emits the sales made: a holding
    /// in a market past its cut-off or with no quote is left to settle. Done once none is left. A sale changes only
    /// its own market's holding, so the walk takes the holdings the account held when it began.
    pub(crate) fn sell_back_bets(
        &mut self,
        account: AccountId,
        sale: &mut BetSale,
        events: &mut Events,
        stepping: bool,
    ) -> Progress<()> {
        let holdings: Vec<(MarketId, Position)> = self.accounts.get(&account).map_or_else(Vec::new, |acct| {
            let from = sale.after.map_or(Bound::Unbounded, Bound::Excluded);
            let mut later = acct.binaries.range((from, Bound::Unbounded)).map(|(market, held)| (*market, *held));
            if stepping { later.next().into_iter().collect() } else { later.collect() }
        });
        if holdings.is_empty() {
            return Progress::Done(());
        }
        for (market, held) in holdings {
            let side = if held.qty.is_positive() { Side::Sell } else { Side::Buy };
            let req = OrderRequest {
                account,
                client_id: 0,
                market,
                side,
                qty: held.qty.abs(),
                kind: OrderKind::Market { quoted: Fixed::from_int(1), max_slippage_bps: None },
                reduce_only: true,
                take_profit: None,
                stop_loss: None,
                trail_bps: None,
                guaranteed_stop: false,
                auth: None,
            };
            if let Ok(filled) = self.book_binary(&req, true) {
                events.push(Event::BinaryFilled(filled));
            }
            sale.after = Some(market);
        }
        if stepping { Progress::More } else { Progress::Done(()) }
    }
}
