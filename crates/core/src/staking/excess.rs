//! What an epoch close distributes: house NAV and house cash above the liquidity floor, less what
//! can still reverse and what clients cannot pay, within the withdrawal capacity.

use std::ops::Bound;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::account::Account;
use crate::engine::Engine;
use crate::machine::{Progress, far_from_overflow};
use crate::protocol::ProtocolVersion;
use crate::types::AccountId;

#[cfg(test)]
thread_local! {
    /// Test-only, per test thread: how many walks of the accounts for the reserves have begun.
    pub(super) static RESERVE_WALKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// What every account reserves of a close's excess: the cash reserve, the NAV deduction and the reversible principal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Reserves {
    pub(crate) reserved: Fixed,
    pub(crate) uncollectible: Fixed,
    pub(crate) principal: Fixed,
}

/// The walk of every account for the part of a close's excess they reserve, in account order: the last account added
/// and the sums so far.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReserveWalk {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) after: Option<AccountId>,
    pub(crate) sums: Reserves,
}

impl ReserveWalk {
    /// The walk before its first account: from `V28` the house's unfinalised deposits are principal.
    pub(crate) fn start(engine: &Engine) -> Self {
        #[cfg(test)]
        RESERVE_WALKS.set(RESERVE_WALKS.get() + 1);
        let principal =
            if engine.protocol_version >= ProtocolVersion::V28 { engine.unfinalised_house_deposits.raw() } else { 0 };
        Self { after: None, sums: Reserves { principal: Fixed::from_raw(principal), ..Reserves::default() } }
    }

    /// Whether each sum is far from overflow, as an honest one is, so the walk can go on from it.
    pub(crate) fn far_from_overflow(&self) -> bool {
        let Reserves { reserved, uncollectible, principal } = self.sums;
        [reserved, uncollectible, principal].into_iter().all(far_from_overflow)
    }
}

impl Engine {
    /// What an epoch close at the current state would distribute, in USD before the whole-USDC
    /// rounding, or `None` before staking is initialised: house NAV and cash above the floor, less
    /// the house's unfinalised deposits, what clients' reversals could cost the house (every client's
    /// unfinalised deposit before `V75`), the clients' debts, and within the withdrawal capacity. It
    /// walks every account.
    pub fn distributable_excess(&self) -> Option<Fixed> {
        Some(self.excess_over(self.staking.as_ref()?.config.liquidity_floor))
    }

    /// The excess over `floor` that an epoch close distributes. From `V28` it is
    /// `min(NAV', cash') - floor`, clamped at zero: `cash'` is house cash less the reversible principal
    /// `P`, the house's and every client's unfinalised deposits, and the clients' negative cash `C`;
    /// `NAV'` is house NAV less, from `V29`, the clients' negative marked equity `D`, which counts a
    /// positive-cash account whose losing positions cannot close now, and from `V30` less `P` too, so
    /// `min(NAV - P - D, cash - P - C)` and cash debt is not deducted twice. From `V31` `cash'` is also
    /// at most the unapproved withdrawal capacity, from which each allocation, paid or not, is reserved;
    /// `V31`'s activation reserves every earlier allocation once, and a negative gap it leaves blocks
    /// approvals until funded. From `V75` the clients' parts are what their reversals would leave the
    /// house to bear (`reversal_shortfalls`). From `V95` `NAV'` and `cash'` are both less the senior notes'
    /// value (`notes`), so only junior equity is distributed, and from `V100` less what the notes are owed out of NAV
    /// exactly (`senior_reserve`) in place of that value rounded down. A close's work is
    /// `O(accounts + open positions + stakers + note holders)`.
    pub(super) fn excess_over(&self, floor: Fixed) -> Fixed {
        self.excess_with(floor, self.account_reserves())
    }

    /// `excess_over` with the accounts' part already walked (`account_reserves`), which an epoch close
    /// leaves as it was, so the closes one command makes in turn walk the accounts once.
    pub(super) fn excess_with(&self, floor: Fixed, reserves: Reserves) -> Fixed {
        let (reserved, uncollectible, principal) =
            (reserves.reserved.raw(), reserves.uncollectible.raw(), reserves.principal.raw());
        // From `V95` the senior notes' value is owed first, from NAV and from cash alike (`notes`), and from `V100` the
        // exact amount of NAV they are owed rather than their value rounded down, which would let rounding dust of
        // written-down notes through.
        let notes = if self.protocol_version >= ProtocolVersion::V100 {
            self.senior_reserve().raw()
        } else if self.protocol_version >= ProtocolVersion::V95 {
            self.notes_value().raw()
        } else {
            0
        };
        let nav = self.house_nav() - Fixed::from_raw(notes);
        // Reversible principal and outstanding client gains must remain covered together.
        // Cash debt is already in the independent funded-cash ceiling, so it is not deducted here.
        let principal = if self.protocol_version >= ProtocolVersion::V30 { principal } else { 0 };
        let distributable_nav = Fixed::from_raw(nav.raw().saturating_sub(principal).saturating_sub(uncollectible));
        let available_raw = self
            .house_cash
            .raw()
            .saturating_sub(self.unfinalised_house_deposits.raw())
            .saturating_sub(reserved)
            .saturating_sub(notes);
        let available = Fixed::from_raw(if self.protocol_version >= ProtocolVersion::V28 {
            available_raw.max(0)
        } else {
            available_raw
        });
        let available = if self.protocol_version >= ProtocolVersion::V31 {
            available.min(self.withdrawal_cash.expect("V31 requires V22 capacity").max(Fixed::ZERO))
        } else {
            available
        };
        if self.protocol_version >= ProtocolVersion::V28 {
            Fixed::from_raw(distributable_nav.raw().min(available.raw()).saturating_sub(floor.raw()).max(0))
        } else {
            (nav.min(available) - floor).max(Fixed::ZERO)
        }
    }

    /// The part of `excess_over` that walks every account: the cash reserve, the NAV deduction and the
    /// reversible principal, in raw `Fixed` units.
    pub(super) fn account_reserves(&self) -> Reserves {
        let Progress::Done(reserves) = self.walk_reserves(&mut ReserveWalk::start(self), false) else {
            unreachable!("the live path walks every account in one call")
        };
        reserves
    }

    /// Adds the reserves of the accounts after `walk`'s last to its sums, the next alone when `stepping`; done with
    /// them once none is left.
    pub(super) fn walk_reserves(&self, walk: &mut ReserveWalk, stepping: bool) -> Progress<Reserves> {
        if stepping {
            let Some((account, acct)) = self.accounts.next_after(walk.after.as_ref()) else {
                return Progress::Done(walk.sums);
            };
            (walk.after, walk.sums) = (Some(*account), self.add_reserve(walk.sums, acct));
            return Progress::More;
        }
        let from = walk.after.map_or(Bound::Unbounded, Bound::Excluded);
        walk.sums = self
            .accounts
            .range((from, Bound::Unbounded))
            .fold(walk.sums, |sums, (_, acct)| self.add_reserve(sums, acct));
        Progress::Done(walk.sums)
    }

    /// `sums` with `account`'s part added. The floor stays as house liquidity, and every principal still able to
    /// reverse stays locked, exactly as `house_capital` and a reversal take it back: the house's unfinalised deposits,
    /// which the walk starts from, and, before `V75`, each client's whole, whose realised gains are therefore not
    /// distributed until the deposit finalises. From `V75` a client's is only what a reversal would leave the house to
    /// bear: a client's unfinalised deposit is the client's own cash, and a reversal takes it back from that cash first,
    /// so the house bears only what each account's cash, and its marked equity, would fall below zero by were every
    /// unfinalised deposit of its to reverse: `max(0, locked - cash)` from house cash and `max(0, locked - equity)`
    /// from house NAV. With nothing locked these are `V28`'s negative cash and `V29`'s negative equity. NAV can exceed
    /// that cash while clients' open positions sit underwater; the unrealised excess is not paid either.
    fn add_reserve(&self, sums: Reserves, account: &Account) -> Reserves {
        let (reserved, uncollectible, principal) =
            (sums.reserved.raw(), sums.uncollectible.raw(), sums.principal.raw());
        let locked = account.unfinalised_deposits.raw();
        let (reserved, uncollectible, principal) = if self.protocol_version >= ProtocolVersion::V75 {
            let equity = self.equity_and_margin(account, None).0.raw();
            (
                reserved.saturating_add(locked.saturating_sub(account.balance.raw()).max(0)),
                uncollectible.saturating_add(locked.saturating_sub(equity).max(0)),
                principal,
            )
        } else if self.protocol_version >= ProtocolVersion::V28 {
            let deficit = if self.protocol_version >= ProtocolVersion::V29 {
                self.equity_and_margin(account, None).0.raw().saturating_neg().max(0)
            } else {
                0
            };
            (
                reserved.saturating_add(locked).saturating_add(account.balance.raw().saturating_neg().max(0)),
                uncollectible.saturating_add(deficit),
                principal.saturating_add(locked),
            )
        } else {
            (reserved + locked, uncollectible, principal)
        };
        Reserves {
            reserved: Fixed::from_raw(reserved),
            uncollectible: Fixed::from_raw(uncollectible),
            principal: Fixed::from_raw(principal),
        }
    }
}
