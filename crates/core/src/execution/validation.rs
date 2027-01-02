//! The checks an order passes before it is considered at all.

use crate::Fixed;
use crate::account::Account;
use crate::command::{OrderKind, OrderRequest};
use crate::engine::{Engine, MarketState};
use crate::event::Reject;
use crate::fixed::Rounding;
use crate::levels::{MAX_TRAIL_BPS, PositionLevels};
use crate::params::ProtocolParams;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId};

impl Engine {
    /// Turns a client's order in a knock-out market into the underlying's direction (`Engine::knock_out_order`)
    /// and checks the order that will fill, the turned one or the client's own (`Engine::validate_order`).
    /// Error cases:
    /// - as `Engine::knock_out_order` and `Engine::validate_order`
    pub(super) fn validate_turned(&self, req: &OrderRequest) -> Result<Option<OrderRequest>, Reject> {
        // From `V107` an order in a binary market is checked and filled by its own rules (`binary`).
        if self.binary_spec(req.market).is_some() {
            self.check_binary_order(req)?;
            return Ok(None);
        }
        let turned = self.knock_out_order(req)?;
        self.validate_order(turned.as_ref().unwrap_or(req))?;
        Ok(turned)
    }

    /// Whether an order of `account` in `market` for `qty` at `kind`'s price, naming `levels`, passes what the order
    /// checks read of it alone, its market and its account: the bounds a walk's copy of an order it checked keeps.
    pub(crate) fn order_fits(
        &self,
        (account, market): (AccountId, MarketId),
        qty: Fixed,
        kind: OrderKind,
        levels: Option<PositionLevels>,
    ) -> bool {
        let price = match kind {
            OrderKind::Market { quoted, .. } => quoted,
            OrderKind::Limit { price } | OrderKind::Stop { price } => price,
        };
        let level = |level: Option<Fixed>| level.is_none_or(Fixed::is_valid_input);
        let levels_fit = levels.is_none_or(|levels| {
            level(levels.take_profit)
                && level(levels.stop_loss)
                && levels.trail.is_none_or(|trail| (1..=MAX_TRAIL_BPS).contains(&trail.bps))
        });
        self.orderable(account, market, qty, Some(price)).is_ok() && levels_fit
    }

    /// Checks an order can be considered at all.
    /// Error cases:
    /// - protocol params not set yet
    /// - an unknown market
    /// - a qty, quoted price, or trigger price at or below zero or above `Fixed::MAX_INPUT`
    /// - an account that has never been credited
    /// - from `V14`, a limit or stop order from an account already resting the parameters' cap, from
    ///   `V66` its volume tier's limit where the table names one, or
    ///   one whose notional at its own price, in USD at that price in a market that converts at its
    ///   own index and at its FX market's last mark in any other, is below the market's minimum, or
    ///   whose FX market has no mark yet; a reduce-only order is never checked, and from `V15`
    ///   neither is one that can only reduce the account's position in that market — opposite side,
    ///   quantity at most the position; from `V79` each market holding levels uses a slot
    /// - levels `Engine::check_named_levels` refuses
    pub(super) fn validate_order(&self, req: &OrderRequest) -> Result<(), Reject> {
        let (price, rests) = match req.kind {
            OrderKind::Market { quoted, .. } => (quoted, false),
            OrderKind::Limit { price } | OrderKind::Stop { price } => (price, true),
        };
        self.orderable(req.account, req.market, req.qty, Some(price))?;
        self.check_named_levels(req)?;
        if rests { self.check_rests(req) } else { Ok(()) }
    }

    /// From `V14`, checks an order that rests as a resting order is checked: its account has a free slot and,
    /// unless it can only reduce, it meets the market's minimum notional at its own price, or at the price it
    /// quotes for a market order waiting for its market's reopening (`pre_open`).
    /// Error cases:
    /// - as `Engine::validate_order` for a limit or stop order from `V14`
    pub(crate) fn check_rests(&self, req: &OrderRequest) -> Result<(), Reject> {
        let invalid = |reason: &str| Err(Reject::InvalidOrder { reason: reason.into() });
        let price = match req.kind {
            OrderKind::Market { quoted, .. } => quoted,
            OrderKind::Limit { price } | OrderKind::Stop { price } => price,
        };
        let (_, market, acct) = self.orderable(req.account, req.market, req.qty, Some(price))?;
        if self.protocol_version >= ProtocolVersion::V14 {
            self.check_order_slot(req.account)?;
            // A reduce-only order never adds risk, as a reducing fill pays no minimum; from `V15`
            // neither does an order that can only reduce the account's position in this market. A
            // fill checks the minimum only on the slice that grows |position| (`price`), so the
            // exemption is the same `growth` slice with nothing growing. The order is valued at its
            // own price, converted as its fill would be: a market that converts at its own index, as
            // USD-JPY does, at that price, and any other at its FX market's last mark.
            let reduces_only = req.reduce_only
                || (self.protocol_version >= ProtocolVersion::V15 && {
                    let pos = acct.position(req.market);
                    let (from, to) = growth(pos.qty, req.side.signed(req.qty));
                    to <= from
                });
            if !reduces_only {
                let currency = market.spec.quote_currency();
                // Listing checks the FX market is listed, and no market is ever removed.
                let fx_at = |fx_market| {
                    if fx_market == req.market {
                        Ok(price)
                    } else {
                        self.markets[&fx_market].mark.ok_or(Reject::NoFxPrice { fx_market })
                    }
                };
                let fx = currency.fx_market().map(fx_at).transpose()?;
                if currency.to_usd(req.qty.mul(price), fx, Rounding::Down) < market.spec.min_order_notional() {
                    return invalid("below minimum order notional");
                }
            }
        }
        Ok(())
    }

    /// The parameters, market, and account an order is checked against, once its market is listed,
    /// its qty and any price are in range, and its account has been credited.
    /// Error cases:
    /// - protocol params not set yet
    /// - an unknown market
    /// - a qty, or a quoted or trigger price, at or below zero or above `Fixed::MAX_INPUT`
    /// - an account that has never been credited
    pub(super) fn orderable(
        &self,
        account: AccountId,
        market: MarketId,
        qty: Fixed,
        price: Option<Fixed>,
    ) -> Result<(&ProtocolParams, &MarketState, &Account), Reject> {
        let invalid = |reason: &str| Err(Reject::InvalidOrder { reason: reason.into() });
        let Some(params) = &self.params else {
            return invalid("protocol params not set");
        };
        let Some(market) = self.markets.get(&market) else {
            return Err(Reject::UnknownMarket);
        };
        if market.spec.knock_out().is_some() && self.protocol_version < ProtocolVersion::V103 {
            return invalid("a knock-out market trades from V103");
        }
        // An option series takes no order of any kind yet, a resting one included, and a binary none but its own.
        if market.spec.derived_mark() {
            return Err(Reject::MarketClosed);
        }
        if !qty.is_valid_input() {
            return invalid("qty out of range");
        }
        if price.is_some_and(|price| !price.is_valid_input()) {
            return invalid("price out of range");
        }
        let Some(acct) = self.accounts.get(&account) else {
            return Err(Reject::InsufficientFunds { available: Fixed::ZERO });
        };
        Ok((params, market, acct))
    }
}

/// The slice of a trade that grows |position|, as `(from, to)` absolute quantities: the whole of
/// an increase, the new side of a flip, and nothing for a pure reduction.
pub(super) fn growth(current: Fixed, delta: Fixed) -> (Fixed, Fixed) {
    let new = current + delta;
    if current.is_zero() || current.signum() == delta.signum() {
        (current.abs(), new.abs())
    } else if !new.is_zero() && new.signum() == delta.signum() {
        (Fixed::ZERO, new.abs())
    } else {
        (Fixed::ZERO, Fixed::ZERO)
    }
}

/// The slice of a trade that closes |position|, as `(from, to)` absolute quantities: from what the
/// position falls to, up to what it held, for a trade on the other side; nothing for one on the
/// same side or with no position.
pub(super) fn closing(current: Fixed, delta: Fixed) -> (Fixed, Fixed) {
    if current.is_zero() || current.signum() == delta.signum() {
        return (Fixed::ZERO, Fixed::ZERO);
    }
    let held = current.abs();
    (held - delta.abs().min(held), held)
}

/// Losers pay nothing; winners pay `fee_bps` of realised profit, rounded up from `V5` and truncated
/// before it.
pub(crate) fn profit_fee(realised: Fixed, fee_bps: i64, version: ProtocolVersion) -> Fixed {
    if !realised.is_positive() {
        Fixed::ZERO
    } else if version >= ProtocolVersion::V5 {
        realised.mul_bps_rounded(fee_bps, Rounding::Up)
    } else {
        realised.mul_bps(fee_bps)
    }
}
