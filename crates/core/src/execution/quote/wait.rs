//! An order previewed while its market is in a pre-open window, where a market order waits for the reopening
//! price (`pre_open`).

use serde::Serialize;

use crate::Fixed;
use crate::command::OrderRequest;
use crate::event::Reject;
use crate::execution::{OrderPreview, Quoter};
use crate::pre_open::GUARANTEED_STOP_WAITING;
use crate::types::{AccountId, MarketId, Millis};

/// A market order that would wait for its market's reopening price instead of filling now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ReopeningWait {
    /// When the market's pre-open window ends, in milliseconds since the epoch. Past it, the order still waits
    /// for the first price at which the market is in its session.
    pub until: Millis,
}

impl Quoter<'_> {
    /// The preview of a market order that would wait for its market's reopening, as `place_validated` takes it:
    /// no fill, and the account as it is now, since the price and the requirements the fill leaves are not known
    /// until the reopening. Its refusals are those the waiting order meets without a price: a guaranteed stop, which
    /// is not set while the market cannot trade, and a resting-order slot. `None` when the order does not wait,
    /// or is refused before it could.
    pub(super) fn waiting(
        &self,
        account: AccountId,
        market: MarketId,
        qty: Fixed,
        turned: Option<&OrderRequest>,
    ) -> Option<OrderPreview> {
        let engine = self.engine;
        engine.orderable(account, market, qty, None).ok()?;
        if !engine.waits_for_reopening(market) {
            return None;
        }
        let until = engine.markets[&market].pre_open.expect("a waiting market is in a window").until;
        let refused = match turned.is_some_and(|order| order.guaranteed_stop) {
            true => Some(Reject::GuaranteedStopUnavailable { reason: GUARANTEED_STOP_WAITING.into() }),
            false => engine.check_order_slot(account).err(),
        };
        Some(self.unchanged(account, refused, Some(ReopeningWait { until })))
    }

    /// The preview of an order that leaves `account` as it is now, with no fill.
    pub(super) fn unchanged(
        &self,
        account: AccountId,
        refused: Option<Reject>,
        waits_for_reopening: Option<ReopeningWait>,
    ) -> OrderPreview {
        let engine = self.engine;
        let standing = engine.margin_standing(account).expect("credited");
        let (equity, _) = engine.equity_and_margin(&engine.accounts[&account], None);
        OrderPreview {
            fill: None,
            equity,
            initial_margin: standing.initial_margin,
            maintenance_margin: standing.maintenance_margin,
            refused,
            waits_for_reopening,
            knock_out: None,
        }
    }
}
