//! What a client reads of binaries: how many contracts a strike still takes, and what a holding is worth.

use super::BinaryQuote;
use super::caps::StrikeBook;
use crate::Fixed;
use crate::account::Position;
use crate::engine::Engine;
use crate::types::{AccountId, MarketId};

/// How many more contracts of each side a strike takes now, at its quote and under every cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BinaryCapacity {
    /// Contracts a buy of yes takes, or a sell of no closes and a further one opens: whole contracts.
    pub yes: Fixed,
    pub no: Fixed,
}

/// A holding as its holder reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BinaryStanding {
    pub market: MarketId,
    /// Positive for yes, negative for no.
    pub qty: Fixed,
    /// What the holder paid for each contract, one less the yes price for a no holding.
    pub paid_per_contract: Fixed,
    /// What selling the holding back pays now, `None` while the market has no quote.
    pub sell_back: Option<Fixed>,
    /// What it pays if it wins, which is its contracts.
    pub payout: Fixed,
}

impl Engine {
    /// The most whole contracts the caps let `market` take of the side that adds, at its quote now: found by the
    /// engine's own cap check, so a buy of that many passes and one more does not. `None` for a market with no quote.
    pub fn binary_capacity(&self, market: MarketId) -> Option<BinaryCapacity> {
        let quote = self.binary_quote(market).ok()?;
        let state = self.markets.get(&market)?;
        let book = state.strike_book();
        let one = Fixed::from_int(1);
        let max = self.binary_spec(market)?.terms.max_strike_payout_usdc;
        let fits = |yes: bool, qty: i64| {
            let n = Fixed::from_int(qty);
            let after = if yes {
                StrikeBook { yes: book.yes + n, yes_paid: book.yes_paid + n.mul(quote.ask), ..book }
            } else {
                StrikeBook { no: book.no + n, no_paid: book.no_paid + n.mul(one - quote.bid), ..book }
            };
            self.check_binary_caps(market, book, after).is_ok()
        };
        let most = |yes: bool| {
            let (mut low, mut high) = (0i64, i64::try_from(max.raw() / one.raw() + 1).unwrap_or(i64::MAX));
            // The least count that fails, found by halving: the caps only tighten as the count grows.
            while low + 1 < high {
                let mid = low + (high - low) / 2;
                if fits(yes, mid) { low = mid } else { high = mid }
            }
            Fixed::from_int(low)
        };
        Some(BinaryCapacity { yes: most(true), no: most(false) })
    }

    /// `holding`'s standing in `market` at the live quote.
    pub fn binary_standing(&self, market: MarketId, holding: &Position) -> BinaryStanding {
        let one = Fixed::from_int(1);
        let quote: Option<BinaryQuote> = self.binary_quote(market).ok();
        let yes = holding.qty.is_positive();
        BinaryStanding {
            market,
            qty: holding.qty,
            paid_per_contract: if yes { holding.entry } else { one - holding.entry },
            sell_back: quote.map(|q| holding.qty.abs().mul(if yes { q.bid } else { one - q.ask })),
            payout: holding.qty.abs(),
        }
    }

    /// `account`'s holdings in binary markets, ascending by market.
    pub fn binary_standings(&self, account: AccountId) -> Vec<BinaryStanding> {
        self.accounts.get(&account).map_or_else(Vec::new, |acct| {
            acct.binaries.iter().map(|(market, holding)| self.binary_standing(*market, holding)).collect()
        })
    }
}
