//! The trader's view of a knock-out market, from `V103`.
//!
//! The engine holds a bear knock-out position as a short in the underlying and logs the trader's buy as a sell. The
//! API shows what the trader did: a buy is a buy and the position is positive, bull or bear. This module is the one
//! place the node turns the engine's direction into the trader's, and every read that shows a fill or a position
//! calls it: the order, levels and close-all answers, the account read, the history and the quote ladder.
//!
//! - **What turns.** A fill's `side` and `position`, and a dividend's `quantity`, flip for a bear market; a position's
//!   `qty` flips with them. Prices, levels, PnL and every other event are the same in both views, and so is every
//!   event about a market that is not a bear knock-out.
//! - **History is turned when served.** The index stores the engine's events, which the signed log derives and anyone
//!   can replay, so storing the trader's view would make the index disagree with the log. A page turns its events on
//!   the way out, from the direction the API's engine copy reads.
//! - **The log stream is not turned.** `/v1/stream` is the public log itself, its entries covered by the seals and
//!   checkpoints a replay checks, so it stays in the underlying's direction. The signed answers and quote frames are
//!   signed after the turn, so their signatures cover the bytes a client reads.

use std::collections::BTreeSet;
use std::time::Instant;

use engine_core::command::Command;
use engine_core::event::Event;
use engine_core::knock_out::KnockOutDirection;
use engine_core::types::{MarketId, Side};
use engine_core::{Engine, Fixed};
use tokio::sync::oneshot;

use crate::api::{ApiError, ApiState};
use crate::metrics::stages::{OrderStages, OrderTrace};
use crate::sequencer;

/// The bear knock-out markets, the only ones whose view differs from the engine's.
pub(crate) struct Bears(BTreeSet<MarketId>);

impl Bears {
    /// The bear knock-out markets `engine` lists.
    pub(crate) fn of(engine: &Engine) -> Self {
        let bears = engine.markets().keys().copied();
        Self(bears.filter(|id| engine.knock_out_direction(*id) == Some(KnockOutDirection::Bear)).collect())
    }

    /// Whether `market` is a bear knock-out.
    pub(crate) fn holds(&self, market: MarketId) -> bool {
        self.0.contains(&market)
    }

    /// `qty`, a position in `market`, as its holder sees it.
    pub(crate) fn qty(&self, market: MarketId, qty: Fixed) -> Fixed {
        if self.holds(market) { -qty } else { qty }
    }

    /// Turns `event` into the trader's view in place.
    pub(crate) fn turn(&self, event: &mut Event) {
        match event {
            Event::Fill(fill) if self.holds(fill.market) => {
                fill.side = match fill.side {
                    Side::Buy => Side::Sell,
                    Side::Sell => Side::Buy,
                };
                fill.position = -fill.position;
            }
            Event::CorporateDividend { market, quantity, .. } if self.holds(*market) => *quantity = -*quantity,
            _ => {}
        }
    }

    /// Turns each of `events` into the trader's view.
    pub(crate) fn turn_all(&self, events: &mut [Event]) {
        events.iter_mut().for_each(|event| self.turn(event));
    }
}

/// Whether the trader's view can differ for `event`, so a read need not look up the markets for any other.
pub(crate) fn directional(event: &Event) -> bool {
    matches!(event, Event::Fill(_) | Event::CorporateDividend { .. })
}

impl ApiState {
    /// Sequences `cmd` and returns its events in the trader's view.
    /// Error cases:
    /// - the sequencer has stopped, or refused the command because sequencing is halted
    pub(super) async fn submit_as_trader(&self, cmd: engine_core::command::Command) -> Result<Vec<Event>, ApiError> {
        let mut events = self.submit(cmd).await?;
        if events.iter().any(directional) {
            let bears = self.read(Bears::of).await?;
            bears.turn_all(&mut events);
        }
        Ok(events)
    }

    /// Sequences a market order as `submit_as_trader` does, and times each of its stages from `admitted`, when the limits
    /// admitted the request (`metrics::stages`). The stages are `None` for an order that produced no fill, which is not
    /// timed.
    /// Error cases:
    /// - the sequencer has stopped, or refused the command because sequencing is halted
    pub(super) async fn submit_market_order(
        &self,
        cmd: Command,
        admitted: Instant,
    ) -> Result<(Vec<Event>, Option<OrderStages>), ApiError> {
        let (reply, rx) = oneshot::channel();
        let trace = OrderTrace::new();
        let submitted = Instant::now();
        self.tx
            .send(sequencer::Request::Traced { cmd, reply, trace: trace.clone() })
            .await
            .map_err(|_| ApiError::Unavailable)?;
        let mut events = rx.await.map_err(|_| ApiError::Unavailable)?;
        let received = Instant::now();
        if !events.iter().any(directional) {
            return Ok((events, None));
        }
        let mut viewed = received;
        let bears = self.read_then(Bears::of, || viewed = Instant::now()).await?;
        let durable = Instant::now();
        bears.turn_all(&mut events);
        let filled = events.iter().any(|event| matches!(event, Event::Fill(_)));
        let stages = OrderStages { admitted, submitted, trace, received, viewed, durable };
        Ok((events, filled.then_some(stages)))
    }
}

#[cfg(test)]
mod tests {
    use engine_core::event::Fill;
    use engine_core::types::AccountId;

    use super::*;

    const BEAR: MarketId = 2;

    fn fill(market: MarketId, side: Side, position: i64) -> Event {
        Event::Fill(Fill {
            account: AccountId([1; 20]),
            order_id: 1,
            market,
            side,
            qty: Fixed::ONE,
            price: Fixed::from_int(100),
            index: Fixed::from_int(100),
            spread_bps: 0,
            realised_pnl: Fixed::ZERO,
            fx_index: None,
            profit_fee: Fixed::ZERO,
            hold_ms: None,
            profit_fee_bps: None,
            position: Fixed::from_int(position),
            liquidation: false,
        })
    }

    #[test]
    fn a_bear_markets_fill_turns_and_every_other_event_stays() {
        let bears = Bears(BTreeSet::from([BEAR]));
        let mut events = [fill(BEAR, Side::Sell, -3), fill(BEAR, Side::Buy, -1), fill(1, Side::Sell, -3)];
        bears.turn_all(&mut events);
        assert_eq!(events, [fill(BEAR, Side::Buy, 3), fill(BEAR, Side::Sell, 1), fill(1, Side::Sell, -3)]);
        let mut dividend = Event::CorporateDividend {
            id: "d".into(),
            market: BEAR,
            account: AccountId([1; 20]),
            quantity: Fixed::from_int(-2),
            amount: Fixed::from_int(-5),
            fx_mark: None,
        };
        bears.turn(&mut dividend);
        assert!(matches!(dividend, Event::CorporateDividend { quantity, amount, .. }
            if quantity == Fixed::from_int(2) && amount == Fixed::from_int(-5)));
        assert_eq!(bears.qty(BEAR, Fixed::from_int(-4)), Fixed::from_int(4));
        assert_eq!(bears.qty(1, Fixed::from_int(-4)), Fixed::from_int(-4));
    }
}
