//! The caps on what the house could lose on a binary, checked when a fill adds to what its clients hold.
//!
//! The house keeps the premiums its clients paid in and pays 1 per winning contract, and a client may sell back at any
//! time, taking its premium and its contracts out. So a cap bounds the loss the book could reach by holders leaving,
//! not only the loss it has: if yes wins, the yes contracts held less the premiums the yes holders paid, since every no
//! holder may by then have left; if no wins, the no contracts less the no holders' premiums. On one strike the cap
//! bounds the larger of the two. Across an expiry's strikes the index settles at one place: every strike at or below it
//! pays yes, every one above it no, and the cap bounds the worst such place of the sum. A USDC ceiling bounds a strike's
//! larger side whatever the premiums.

use std::collections::{BTreeMap, BTreeSet};

use super::BinarySpec;
use super::order::collateral;
use crate::Fixed;
use crate::account::Position;
use crate::engine::{Engine, MarketState};
use crate::fixed::Rounding;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId};

/// One strike's holdings: the yes and no contracts, and the premiums each side's holders have paid in and not had back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StrikeBook {
    pub(crate) yes: Fixed,
    pub(crate) no: Fixed,
    pub(crate) yes_paid: Fixed,
    pub(crate) no_paid: Fixed,
}

impl StrikeBook {
    /// What the house loses if yes wins and every no holder has sold back, and if no wins and every yes holder has.
    fn yes_loss(&self) -> Fixed {
        self.yes - self.yes_paid
    }

    fn no_loss(&self) -> Fixed {
        self.no - self.no_paid
    }

    /// The book without `holding`: its contracts and the premium behind them.
    pub(crate) fn without(self, holding: &Position) -> StrikeBook {
        let premium = collateral(holding);
        if holding.qty.is_positive() {
            StrikeBook { yes: self.yes - holding.qty, yes_paid: self.yes_paid - premium, ..self }
        } else {
            StrikeBook { no: self.no + holding.qty, no_paid: self.no_paid - premium, ..self }
        }
    }
}

impl MarketState {
    /// The holdings of a binary market: the clients' quantity and cost read in the exit's convention, yes held at
    /// entry 0 and no at entry 1, so the no contracts are the cost negated.
    pub(crate) fn strike_book(&self) -> StrikeBook {
        let no = -self.client_cost;
        StrikeBook { yes: self.client_qty + no, no, yes_paid: self.binary_yes_paid, no_paid: self.binary_no_paid }
    }

    /// Sets the holdings of a binary market to `book`, in the exit's convention: yes held at entry 0 and no at entry 1.
    pub(crate) fn set_strike_book(&mut self, book: StrikeBook) {
        self.client_qty = book.yes - book.no;
        self.client_cost = -book.no;
        self.binary_yes_paid = book.yes_paid;
        self.binary_no_paid = book.no_paid;
    }
}

impl Engine {
    /// The most the house could lose at the worst place `series`' expiry settles, over the strikes of its underlying's
    /// binaries of its kind expiring then, with `market`'s book as `replaced` says: each strike's winning side less its holders'
    /// premiums, summed.
    fn worst_expiry_loss(&self, series: &BinarySpec, market: MarketId, replaced: StrikeBook) -> Fixed {
        let mut strikes: Vec<(Fixed, StrikeBook)> = self
            .markets
            .iter()
            .filter(|(_, m)| m.spec.binary_underlying() == Some(series.underlying))
            .filter_map(|(id, m)| {
                let binary = m.spec.binary()?;
                (binary.underlying == series.underlying
                    && binary.expiry_ms == series.expiry_ms
                    && binary.kind == series.kind)
                    .then(|| {
                        let book = if *id == market { replaced } else { m.strike_book() };
                        (binary.strike, book)
                    })
            })
            .collect();
        strikes.sort_by_key(|(strike, _)| *strike);
        // Settling below every strike pays every no; each strike passed turns its payout from no to yes.
        let mut loss: Fixed = strikes.iter().map(|(_, book)| book.no_loss()).sum();
        let mut worst = loss;
        for (_, book) in &strikes {
            loss = loss - book.no_loss() + book.yes_loss();
            worst = worst.max(loss);
        }
        worst
    }

    /// Checks a fill that takes `market`'s holdings from `before` to `after` against its caps: no measure of what the
    /// house could lose may pass its cap unless the fill leaves it no higher than it was, so that a sell-back is
    /// refused only where it raises a loss already over a cap that has since fallen.
    /// Error cases:
    /// - a strike whose larger side would pay more than its USDC ceiling, and more than before
    /// - a strike whose worse side, less its holders' premiums, would exceed its share of house NAV, and be higher than before
    /// - an expiry whose worst settlement would exceed its share of house NAV, and be higher than before
    pub(crate) fn check_binary_caps(
        &self,
        market: MarketId,
        before: StrikeBook,
        after: StrikeBook,
    ) -> Result<(), String> {
        let spec = self.binary_spec(market).ok_or("not a binary market")?;
        let terms = &spec.terms;
        let nav = self.house_nav().max(Fixed::ZERO);
        let over = |now: Fixed, then: Fixed, cap: Fixed| now > cap && now > then;
        if over(after.yes.max(after.no), before.yes.max(before.no), terms.max_strike_payout_usdc) {
            return Err("the strike's payout ceiling is reached".into());
        }
        let strike_cap = nav.mul_tenth_bps_rounded(terms.max_strike_payout_tenth_bps, Rounding::Down);
        if over(after.yes_loss().max(after.no_loss()), before.yes_loss().max(before.no_loss()), strike_cap) {
            return Err("the strike's share of the house's capital is reached".into());
        }
        let expiry_cap = nav.mul_tenth_bps_rounded(terms.max_expiry_payout_tenth_bps, Rounding::Down);
        let worst = self.worst_expiry_loss(spec, market, after);
        if over(worst, self.worst_expiry_loss(spec, market, before), expiry_cap) {
            return Err("the expiry's share of the house's capital is reached".into());
        }
        Ok(())
    }
}

impl Engine {
    /// Whether every holding is of a listed binary market and each market's holders are the accounts holding it, as
    /// `rebuild_resting` rebuilds them, and from `V116` as many as its leaf counts: a check for tests.
    #[doc(hidden)]
    pub fn binary_holders_match_holdings(&self) -> bool {
        let mut held: BTreeMap<MarketId, BTreeSet<AccountId>> = BTreeMap::new();
        for (account, acct) in self.accounts.iter() {
            for market in acct.binaries.keys() {
                held.entry(*market).or_default().insert(*account);
            }
        }
        let listed =
            held.keys().all(|id| self.markets.get(id).is_some_and(|market| market.spec.binary_underlying().is_some()));
        let counted = self.protocol_version >= ProtocolVersion::V116;
        listed
            && self.markets.iter().filter(|(_, market)| market.spec.binary_underlying().is_some()).all(
                |(id, market)| {
                    let accounts = held.get(id).cloned().unwrap_or_default();
                    accounts == market.binary_holders && (!counted || market.holders as usize == accounts.len())
                },
            )
    }

    /// Whether each binary market's book is the sum of its holdings: its yes and no contracts and the premiums behind
    /// each side: a check for tests.
    #[doc(hidden)]
    pub fn strike_books_match_holdings(&self) -> bool {
        let mut books: BTreeMap<MarketId, StrikeBook> = BTreeMap::new();
        for (market, holding) in self.accounts.values().flat_map(|acct| acct.binaries.iter()) {
            let book = books.entry(*market).or_default();
            if holding.qty.is_positive() {
                (book.yes, book.yes_paid) = (book.yes + holding.qty, book.yes_paid + collateral(holding));
            } else {
                (book.no, book.no_paid) = (book.no - holding.qty, book.no_paid + collateral(holding));
            }
        }
        self.markets
            .iter()
            .filter(|(_, market)| market.spec.binary_underlying().is_some())
            .all(|(id, market)| market.strike_book() == books.get(id).copied().unwrap_or_default())
    }
}
