//! A guaranteed stop's fill: the position closes at the stop's level, and the account pays the premium.

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::engine::Engine;
use crate::event::{Event, Events, GuaranteedStopFill};
use crate::fixed::Rounding;
use crate::types::{AccountId, MarketId, OrderId};

/// What a guaranteed stop's fill is worked out from before the position closes.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GuaranteedClose {
    /// The position's units, signed.
    pub(crate) qty: Fixed,
    pub(crate) level: Fixed,
    /// The price an ordinary stop's close would have filled at, now.
    pub(crate) closing_price: Fixed,
    pub(crate) premium: Fixed,
}

impl Engine {
    /// What closing `account`'s position in `market` on its guaranteed stop at `level` is worked out from, now,
    /// before it closes: `None` while its closing price cannot be read.
    pub(crate) fn guaranteed_close(
        &self,
        account: AccountId,
        market: MarketId,
        level: Fixed,
    ) -> Option<GuaranteedClose> {
        let acct = self.accounts.get(&account)?;
        let qty = acct.positions.get(&market)?.qty;
        let rate = acct.levels.get(&market).and_then(|levels| levels.premium_tenth_bps);
        let closing_price = self.live_closing_price(account, market)?;
        Some(GuaranteedClose { qty, level, closing_price, premium: self.guaranteed_premium(market, qty, level, rate) })
    }

    /// Takes a guaranteed stop's premium from the account for the house, once its position has closed at the
    /// level, and emits `GuaranteedStopFilled` with the shortfall the house took: the units the level was better
    /// than the closing price for the account, in USD rounded up.
    pub(crate) fn charge_guaranteed_stop(
        &mut self,
        account: AccountId,
        market: MarketId,
        order_id: OrderId,
        close: GuaranteedClose,
        events: &mut Events,
    ) {
        let GuaranteedClose { qty, level, closing_price, premium } = close;
        let better = if qty.is_positive() { level - closing_price } else { closing_price - level };
        let shortfall = self.markets[&market]
            .usd_at_mark(qty.abs().mul_rounded(better.max(Fixed::ZERO), Rounding::Up), Rounding::Up);
        self.accounts.get_mut(&account).expect("a position's account exists").balance -= premium;
        self.house_cash += premium;
        self.record_position(account, market);
        let fill = GuaranteedStopFill { account, market, level, closing_price, shortfall, premium, order_id };
        events.push(Event::GuaranteedStopFilled(fill));
    }
}
