//! Closing distribution epochs: when an epoch closes, and how its excess is distributed. A close walks every account
//! for the part of its excess they reserve, then pays the awards and the stakers, which a micro-step takes one member a
//! unit (`machine`); in one, each step of a close ends its unit, so the unit after it starts from what the step left.
//! Paying the stakers takes two passes over the stakers in account order. The first sums their stakes, and the second
//! credits each staker's share of what the stakers are paid.

use std::ops::Bound;

use alloy_primitives::U256;
use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::awards::AwardPayment;
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::machine::Progress;
use crate::notes::NoteEpochs;
use crate::protocol::ProtocolVersion;
use crate::staking::excess::{ReserveWalk, Reserves};
use crate::staking::{StakingConfig, USDC_SCALE, UsdcUnits};
use crate::types::{AccountId, Millis};

/// From `V47`, what the excess is divided by for the operator's share while rotation is on: a
/// fifth, 20%. A constant, not a parameter, so the operator it pays cannot change it.
const OPERATOR_SHARE_DIVISOR: u128 = 5;
/// From `V75`, how long after its end an epoch can still close: a day. A mirror that has not passed an
/// epoch's end a day after it has stalled rather than lagged, and with daily turns a day is one member's
/// turn, after which the next member's node mirrors.
const CLOSE_HORIZON_MS: Millis = 24 * 60 * 60 * 1000;
/// The most USDC base units an excess holds: one in `Fixed`'s raw units, so any part of it converts back.
const MAX_USDC_EXCESS: u128 = (i128::MAX / USDC_SCALE) as u128;

/// The closes of the epochs the sequenced time has ended, under way in a command (`Engine::close_epochs`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StakingClose {
    /// The accounts' part of the excess, once walked: a close changes no account, so the closes one command makes in
    /// turn read one walk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reserves: Option<Reserves>,
    #[serde(default)]
    pub(crate) step: CloseStep,
}

/// Where the closes are.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CloseStep {
    /// Finding the next epoch to close.
    #[default]
    Next,
    /// Walking the accounts for their reserves, then closing `closed`.
    Reserves {
        closed: u64,
        walk: ReserveWalk,
    },
    Epoch(EpochClose),
}

/// The close of epoch `closed`: the house's NAV and the excess it distributes, measured once the notes have accrued to
/// its end, what the awards took and what it has allocated in all.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EpochClose {
    pub(crate) closed: u64,
    #[serde(default)]
    pub(crate) nav: Fixed,
    #[serde(default)]
    pub(crate) excess: UsdcUnits,
    #[serde(default)]
    pub(crate) awarded: UsdcUnits,
    #[serde(default)]
    pub(crate) allocated: UsdcUnits,
    pub(crate) step: EpochStep,
}

/// Where an epoch's close is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum EpochStep {
    /// The notes' coupon to the epoch's end, owed before the excess is measured.
    Notes(NoteEpochs),
    /// The awards' queue, paid first.
    Awards(AwardPayment),
    /// The stakes summed, in account order.
    Stakes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<AccountId>,
        total: U256,
    },
    /// Each staker's share of what the stakers are paid, in account order.
    Credits {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<AccountId>,
        total: U256,
        to_stakers: UsdcUnits,
    },
}

impl EpochClose {
    /// The close of `closed`, before the notes accrue to its end.
    fn of(closed: u64, config: &StakingConfig) -> Self {
        let notes = EpochStep::Notes(NoteEpochs::by(config.epoch_end(closed)));
        Self {
            closed,
            nav: Fixed::ZERO,
            excess: UsdcUnits(0),
            awarded: UsdcUnits(0),
            allocated: UsdcUnits(0),
            step: notes,
        }
    }
}

impl Engine {
    /// Closes every epoch the sequenced time has ended, before anything else the command does: the
    /// latest one distributes `NAV − floor` pro-rata to the staked snapshot, less from `V89` the awards it
    /// pays first (`awards`), from `V47` the operator's share of the rest while rotation is on, and from
    /// `V50` the share its time in office earned;
    /// the ones before it, whose end no command witnessed, distribute nothing, like emission periods.
    /// From `V75` the latest epoch closes that the staking mirror's completed frontier has passed too,
    /// within `CLOSE_HORIZON_MS` of its end (`mirrored_close`). From `V83` every epoch whose end both
    /// have passed closes in turn, oldest first, and none is skipped. A micro-step walks one account a unit for the
    /// reserves, the accounts not at all while the mirror holds every close back, and one award or staker a unit of a
    /// close's payments.
    pub(crate) fn close_epochs(
        &mut self,
        close: &mut StakingClose,
        events: &mut Events,
        stepping: bool,
    ) -> Progress<()> {
        loop {
            match &mut close.step {
                CloseStep::Next => {
                    let Some(closed) = self.next_close(events) else { return Progress::Done(()) };
                    let config = self.staking.as_ref().expect("a close is staking's").config;
                    close.step = match close.reserves {
                        Some(_) => CloseStep::Epoch(EpochClose::of(closed, &config)),
                        None => CloseStep::Reserves { closed, walk: ReserveWalk::start(self) },
                    };
                }
                CloseStep::Reserves { closed, walk } => {
                    let Progress::Done(reserves) = self.walk_reserves(walk, stepping) else { return Progress::More };
                    let config = self.staking.as_ref().expect("a close is staking's").config;
                    close.reserves = Some(reserves);
                    close.step = CloseStep::Epoch(EpochClose::of(*closed, &config));
                }
                CloseStep::Epoch(epoch) => {
                    let reserves = close.reserves.expect("the accounts are walked before a close");
                    let Progress::Done(closed) = self.close_epoch(epoch, reserves, events, stepping) else {
                        return Progress::More;
                    };
                    if closed {
                        // Before `V83` a command closes one epoch at most.
                        if self.protocol_version < ProtocolVersion::V83 {
                            return Progress::Done(());
                        }
                        close.step = CloseStep::Next;
                    }
                }
            }
            if stepping {
                return Progress::More;
            }
        }
    }

    /// `close_epochs` in one call.
    #[cfg(test)]
    pub(crate) fn finalise_staking(&mut self, events: &mut Events) {
        let Progress::Done(()) = self.close_epochs(&mut StakingClose::default(), events, false) else {
            unreachable!("the live path closes every epoch in one call")
        };
    }

    /// The epoch to close next, if any: before `V83` the latest the clocks have passed, emitting the ones it skips, and
    /// from it the oldest.
    fn next_close(&self, events: &mut Events) -> Option<u64> {
        let staking = self.staking.as_ref()?;
        let (config, open) = (staking.config, staking.epoch);
        let elapsed = config.epochs_elapsed(self.now);
        if elapsed <= open {
            return None;
        }
        if self.protocol_version >= ProtocolVersion::V83 {
            // At most the epochs between the last close and the earlier of the two clocks.
            return self.mirrored_close(&config, open);
        }
        let closed = if self.protocol_version >= ProtocolVersion::V75 {
            self.mirrored_close(&config, open)?
        } else {
            elapsed - 1
        };
        if closed > open {
            events.push(Event::DistributionEpochsSkipped { first: open, last: closed - 1 });
        }
        Some(closed)
    }

    /// Closes the epoch `close` names, distributing the excess as `close_epochs` describes, with the accounts' part of
    /// it `reserves` (`account_reserves`), and opens the next. Done with whether it closed: false when it moved on a
    /// step, which in a micro-step ends the unit.
    fn close_epoch(
        &mut self,
        close: &mut EpochClose,
        reserves: Reserves,
        events: &mut Events,
        stepping: bool,
    ) -> Progress<bool> {
        let config = self.staking.as_ref().expect("a close is staking's").config;
        let next = match &mut close.step {
            EpochStep::Notes(epochs) => {
                // From `V95` the notes' coupon to the epoch's end is owed before the excess is measured (`notes`); the
                // command's own start has accrued it already.
                let Progress::Done(_) = self.accrue_epochs(epochs, events, stepping) else { return Progress::More };
                close.nav = self.house_nav();
                let excess = self.excess_with(config.liquidity_floor, reserves);
                close.excess = UsdcUnits(if excess.is_positive() { (excess.raw() / USDC_SCALE) as u128 } else { 0 });
                if close.excess.0 == 0 || self.staked.is_empty() {
                    self.end_close(close, &config, events);
                    return Progress::Done(true);
                }
                if self.protocol_version >= ProtocolVersion::V89 {
                    // At most the cap, which is at most a fifth of the excess.
                    EpochStep::Awards(AwardPayment::of(self.award_cap().of(close.excess.0)))
                } else {
                    self.share_operators(close, events)
                }
            }
            EpochStep::Awards(payment) => {
                let Progress::Done(awarded) = self.pay_awards(payment, close.closed, events, stepping) else {
                    return Progress::More;
                };
                close.awarded = UsdcUnits(awarded);
                self.share_operators(close, events)
            }
            EpochStep::Stakes { after, total } => {
                let Progress::Done(()) = self.sum_stakes(after, total, stepping) else { return Progress::More };
                let to_stakers = UsdcUnits(close.excess.0 - close.allocated.0);
                EpochStep::Credits { after: None, total: *total, to_stakers }
            }
            EpochStep::Credits { after, total, to_stakers } => {
                let (total, to_stakers) = (*total, to_stakers.0);
                let allocated = &mut close.allocated.0;
                let Progress::Done(()) =
                    self.credit_stakers(after, (total, to_stakers), allocated, close.closed, events, stepping)
                else {
                    return Progress::More;
                };
                // `allocated` is at most the excess, so the raw amount fits an `i128`.
                let amount = Fixed::from_raw((close.allocated.0 * USDC_SCALE as u128) as i128);
                self.house_cash -= amount;
                self.note_house_capital(-amount);
                if self.protocol_version >= ProtocolVersion::V31 {
                    *self.withdrawal_cash.as_mut().expect("V31 requires V22 capacity") -= amount;
                }
                self.end_close(close, &config, events);
                return Progress::Done(true);
            }
        };
        close.step = next;
        Progress::Done(false)
    }

    /// Credits the operator's share of what the awards left, a fifth of it at most, and moves the close on to the
    /// stakes.
    fn share_operators(&mut self, close: &mut EpochClose, events: &mut Events) -> EpochStep {
        let share = (close.excess.0 - close.awarded.0) / OPERATOR_SHARE_DIVISOR;
        close.allocated = UsdcUnits(close.awarded.0 + self.credit_operator_shares(share, close.closed, events));
        EpochStep::Stakes { after: None, total: U256::ZERO }
    }

    /// Whether the closes under way can go on here, a command stamped `now`: a close past finding its epoch names one
    /// the clocks have ended that no close has passed, with staking initialised, the accounts' reserves far from
    /// overflow, the close's amounts within an excess the house's cash could pay, the notes accruing to its end, the
    /// awards' payment within the cap, and the next staker's share within what the excess leaves.
    pub(crate) fn admits_staking_close(&self, close: &StakingClose, now: Millis) -> bool {
        let Some(staking) = self.staking.as_ref() else { return matches!(close.step, CloseStep::Next) };
        let config = staking.config;
        let closes = |closed: u64| staking.epoch <= closed && closed < config.epochs_elapsed(now);
        let reserves_fit = close.reserves.as_ref().is_none_or(Reserves::far_from_overflow);
        reserves_fit
            && match &close.step {
                CloseStep::Next => true,
                CloseStep::Reserves { closed, walk } => closes(*closed) && walk.sums.far_from_overflow(),
                CloseStep::Epoch(epoch) => {
                    close.reserves.is_some() && closes(epoch.closed) && self.admits_epoch_close(epoch, &config)
                }
            }
    }

    /// `admits_staking_close` for the close of an epoch. An honest excess is at most the house's cash, and from `V31`
    /// its withdrawal capacity, which the close debits by what it allocates of it.
    fn admits_epoch_close(&self, close: &EpochClose, config: &StakingConfig) -> bool {
        let (excess, awarded, allocated) = (close.excess.0, close.awarded.0, close.allocated.0);
        let payable = |cash: Fixed| excess <= MAX_USDC_EXCESS && (excess as i128) * USDC_SCALE <= cash.raw();
        let capacity = self.withdrawal_cash.filter(|_| self.protocol_version >= ProtocolVersion::V31);
        let excess_fits = payable(self.house_cash) && capacity.is_none_or(payable);
        let amounts_fit = excess_fits && awarded <= allocated && allocated <= excess;
        match &close.step {
            EpochStep::Notes(epochs) => {
                let by = config.epoch_end(close.closed);
                awarded == 0 && allocated == 0 && self.admits_note_epochs(epochs, by, u64::MAX)
            }
            EpochStep::Awards(payment) => {
                let cap = self.award_cap().of(excess);
                amounts_fit && self.protocol_version >= ProtocolVersion::V89 && payment.within(cap)
            }
            EpochStep::Stakes { total, .. } => amounts_fit && *total <= U256::MAX >> 1,
            EpochStep::Credits { after, total, to_stakers } => {
                let next_fits = |staked: u128| {
                    // At most `to_stakers` while the stake is at most the total.
                    let amount = || (U256::from(to_stakers.0) * U256::from(staked) / *total).to::<u128>();
                    U256::from(staked) <= *total && allocated + amount() <= excess
                };
                let next = self.staked.next_after(after.as_ref()).map(|(_, staked)| staked.0);
                amounts_fit && !total.is_zero() && to_stakers.0 <= excess && next.is_none_or(next_fits)
            }
        }
    }

    /// Ends the close of `close`'s epoch: its outcome, and the next epoch opened.
    fn end_close(&mut self, close: &EpochClose, config: &StakingConfig, events: &mut Events) {
        events.push(Event::DistributionEpochClosed {
            epoch: close.closed,
            nav: close.nav,
            floor: config.liquidity_floor,
            excess: close.excess,
            allocated: close.allocated,
            awarded: close.awarded,
        });
        let staking = self.staking.as_mut().expect("a close is staking's");
        staking.epoch = close.closed + 1;
        staking.distributed.0 += close.allocated.0;
        if self.protocol_version >= ProtocolVersion::V83 {
            self.carry_time_in_office(config.epoch_end(close.closed));
        } else if self.protocol_version >= ProtocolVersion::V50 {
            self.start_time_in_office();
        }
    }

    /// Adds the stakes after `after` to `total`, the next alone when `stepping`; done once none is left.
    fn sum_stakes(&self, after: &mut Option<AccountId>, total: &mut U256, stepping: bool) -> Progress<()> {
        let from = after.map_or(Bound::Unbounded, Bound::Excluded);
        if !stepping {
            *total += self.staked.range((from, Bound::Unbounded)).map(|(_, staked)| U256::from(staked.0)).sum::<U256>();
            return Progress::Done(());
        }
        let Some((account, staked)) = self.staked.next_after(after.as_ref()) else { return Progress::Done(()) };
        (*after, *total) = (Some(*account), *total + U256::from(staked.0));
        Progress::More
    }

    /// Credits each staker after `after` its share of `to_stakers` by its stake of `total`, adding it to `allocated`,
    /// the next alone when `stepping`; done once none is left.
    fn credit_stakers(
        &mut self,
        after: &mut Option<AccountId>,
        (total, to_stakers): (U256, u128),
        allocated: &mut u128,
        closed: u64,
        events: &mut Events,
        stepping: bool,
    ) -> Progress<()> {
        let from = after.map_or(Bound::Unbounded, Bound::Excluded);
        let stakes: Vec<(AccountId, u128)> = if stepping {
            self.staked.next_after(after.as_ref()).map(|(account, staked)| (*account, staked.0)).into_iter().collect()
        } else {
            self.staked.range((from, Bound::Unbounded)).map(|(account, staked)| (*account, staked.0)).collect()
        };
        if stakes.is_empty() {
            return Progress::Done(());
        }
        for (account, staked) in stakes {
            *after = Some(account);
            // At most `to_stakers`, as each stake is at most the total.
            let amount: u128 = (U256::from(to_stakers) * U256::from(staked) / total).to();
            if amount == 0 {
                continue;
            }
            self.credit_distribution(account, amount);
            *allocated += amount;
            events.push(Event::DistributionAllocated { account, epoch: closed, amount: UsdcUnits(amount) });
        }
        if stepping { Progress::More } else { Progress::Done(()) }
    }
}

impl Engine {
    /// From `V75`, the epoch a command closes, if any: the latest whose end both the sequenced time and
    /// the staking mirror's completed frontier have passed, as an election waits for its effective time,
    /// if `open` has not closed it and it ended less than `CLOSE_HORIZON_MS` ago. A stake set the mirror
    /// has not brought to an epoch's end is never paid; an epoch older than the horizon is skipped by
    /// the close that comes, which pays the excess it would have. A frontier that advances steadily
    /// passes each end in turn, so a mirror lagging by more than an epoch still closes every epoch. A
    /// close pays the stake mirrored when it runs: where the frontier lags, as it usually does, the first
    /// completed scan past the end, so a stake or unstake after the end within that scan counts; a
    /// frontier recorded ahead of the sequenced time lets later scans in before the close too.
    fn mirrored_close(&self, config: &StakingConfig, open: u64) -> Option<u64> {
        self.mirrored_close_at(config, open, self.now)
    }

    /// `mirrored_close` for a command stamped `now`. From `V83` it is `open` itself once both have passed
    /// its end, however late, so each held epoch closes in turn, at the stake set mirrored when the
    /// frontier passed its end, and none is skipped. None while a carried genesis's stakes are mirrored again.
    fn mirrored_close_at(&self, config: &StakingConfig, open: u64, now: Millis) -> Option<u64> {
        // From `V93` a carried genesis's stakes are all mirrored again before a close pays them (`remirror`).
        if self.remirroring() {
            return None;
        }
        let reached = self.finalised_chain_time()?;
        let passed = config.epochs_elapsed(reached.min(now));
        if self.protocol_version >= ProtocolVersion::V83 {
            return (passed > open).then_some(open);
        }
        let closed = passed.checked_sub(1).filter(|closed| *closed >= open)?;
        (config.epoch_end(closed).saturating_add(CLOSE_HORIZON_MS) > now).then_some(closed)
    }

    /// Whether a command stamped `ts` would close a distribution epoch (`close_epochs`).
    pub fn staking_close_due(&self, ts: Millis) -> bool {
        let Some(staking) = &self.staking else { return false };
        let (config, open) = (staking.config, staking.epoch);
        if config.epochs_elapsed(ts) <= open {
            return false;
        }
        self.protocol_version < ProtocolVersion::V75 || self.mirrored_close_at(&config, open, ts).is_some()
    }

    /// The operator's share of a close, `share` USDC base units, by recipient, with what a proven fault's
    /// haircut withheld from each part: from `V50` split by the open epoch's time in office, and from
    /// `V47` all to the account in office while rotation is on.
    pub(super) fn operator_shares(&self, share: u128) -> Vec<(AccountId, u128, u128)> {
        if self.protocol_version >= ProtocolVersion::V50 {
            return self.split_by_time_in_office(share);
        }
        self.operator_share_account().filter(|_| share > 0).map(|account| (account, share, 0)).into_iter().collect()
    }

    /// Adds `amount` to `account`'s cumulative distribution.
    pub(crate) fn credit_distribution(&mut self, account: AccountId, amount: u128) {
        let distribution = self.distributions.entry(account).or_default();
        distribution.0 = distribution.0.checked_add(amount).expect("a claimable distribution fits a u128");
    }
}
