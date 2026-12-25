//! Whether a decoded continuation's walks are ones a unit can resume from, never a panic: the phase holds walks
//! of the kinds it starts, the first one its command sets off, each task waits for the kind of task above it from a
//! place the outcome moves on from, and the task on top is one a unit can end at, its place within what it holds.
//! The engine's check takes the rest: what each task names is in the state, each copy a task keeps of the state is
//! the state's, and each fill it books and each order it holds passes the bounds the engine checked it against.

use crate::Fixed;
use crate::account::Account;
use crate::admin::walks::Walk;
use crate::closeout::{BadDebt, CloseOut, Context, Site};
use crate::command::{Command, OrderKind};
use crate::corporate::{Adjustment, BoundaryStage, DividendStage, MAX_CATCH_UP_BOUNDARIES, SplitStage, TimelineStage};
use crate::engine::Engine;
use crate::execution::{Booking, TriggerStage};
use crate::financing::RolloverStage;
use crate::fixed::Rounding;
use crate::levels::{LevelFire, PositionLevels};
use crate::machine::Phase;
use crate::machine::work::{Task, Work};
use crate::pre_open::{Awaiting, ReopenStage};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MAX_STAMP_MS, MarketId, Millis};

impl Work {
    /// Whether these walks' first, at dispatch, is the walk `cmd` sets off, with what it keeps of the command: a
    /// close-all's or a multi-order's request as the command names it, an order's or a pair's account, and an admin
    /// command's outcome where it has one.
    pub(crate) fn runs_for(&self, phase: Phase, cmd: &Command) -> bool {
        let Some(first) = self.tasks.first() else { return true };
        if phase != Phase::Dispatch {
            return true;
        }
        match (first, cmd) {
            (Task::Indices(_), Command::Prices { .. }) => true,
            (Task::Place(placing), Command::PlaceOrder(request) | Command::AccessOrder { request, .. }) => {
                placing.req.account == request.account
            }
            (Task::CloseAll(walk), Command::AccessCloseAll { request, .. }) => walk.req == *request,
            (Task::Oco(oco), Command::AccessPlaceOco { request, .. }) => oco.account == request.account,
            (Task::Multi(walk), Command::AccessMultiOrder { request, .. }) => walk.runs(request),
            (Task::Admin(walks), Command::Admin(_) | Command::SignedAdmin(_) | Command::ApplyProposal(_)) => {
                walks.applied
            }
            (Task::Admin(walks), Command::PassProposal(_)) => !walks.applied,
            _ => false,
        }
    }

    /// Whether these walks can be `phase`'s: the first of a kind the phase starts, each later one of a kind the one
    /// before it waits for, and the last one a unit can end at.
    pub(crate) fn fits(&self, phase: Phase, group_held: bool) -> bool {
        let Some((top, _)) = self.tasks.split_last() else { return !group_held };
        let first = &self.tasks[0];
        let starts = match phase {
            Phase::Prices => matches!(first, Task::Indices(_)),
            Phase::Dispatch => {
                let order = matches!(first, Task::Place(_) | Task::CloseAll(_) | Task::Oco(_) | Task::Multi(_));
                order || matches!(first, Task::Indices(_) | Task::Admin(_))
            }
            Phase::Timeline => matches!(first, Task::Timeline(_)),
            Phase::CorporateTail => {
                matches!(first, Task::Closeouts(walk) if matches!(walk.site, Site::All))
                    || matches!(first, Task::Rollover(_))
            }
            Phase::FilledCheck => matches!(first, Task::FilledCheck(_)),
            Phase::Markouts => matches!(first, Task::Markouts(_)),
            _ => false,
        };
        // A multi-order's group is held exactly while its legs are under way.
        let holds_group = matches!(top, Task::Multi(walk) if walk.begun && !walk.accepted);
        starts
            && holds_group == group_held
            && self.tasks.windows(2).all(|pair| waits_for(&pair[0], &pair[1]))
            && rests(top)
    }
}

/// Whether `parent` waits for `child`, the task it called, its place one the child's outcome moves on from without
/// passing what it holds.
fn waits_for(parent: &Task, child: &Task) -> bool {
    match (parent, child) {
        (Task::Indices(indices), Task::LevelRound(_) | Task::Resting(_) | Task::Reopen(_) | Task::Closeouts(_)) => {
            indices.at <= indices.marked.len().max(indices.closeouts.len())
        }
        (Task::LevelRound(round), Task::LevelFire(_)) => {
            round.round.as_ref().is_some_and(|round| round.firing && round.at < round.candidates.len())
        }
        (Task::LevelFire(fire), Task::Book(_)) => fire.firing.is_some(),
        (Task::Resting(walk), Task::Trigger(_)) => walk.mid.is_some(),
        (Task::Trigger(trigger), Task::Book(_)) => {
            matches!(trigger.stage, TriggerStage::Filling { .. } | TriggerStage::SliceFilling { .. })
        }
        (Task::Trigger(trigger), Task::LevelFire(_)) => matches!(trigger.stage, TriggerStage::Attached),
        (Task::Closeouts(_), Task::CloseOut(_)) => true,
        (Task::FilledCheck(check), Task::CloseOut(_)) => check.at < check.accounts.len(),
        (Task::CloseOut(close_out), Task::Book(_)) => close_out.filling(),
        (Task::OrderFill(fill), Task::Book(_)) => fill.filling,
        (Task::Place(placing), Task::OrderFill(_) | Task::Resting(_) | Task::Trigger(_)) => placing.begun,
        (Task::CloseAll(walk), Task::Place(_)) => (1..=walk.req.closes.len()).contains(&walk.at),
        (Task::Oco(oco), Task::Trigger(_)) => (1..=oco.ids.len()).contains(&oco.at),
        (Task::Admin(walks), child) => matches!(
            (walks.at.checked_sub(1).and_then(|at| walks.walks.get(at)), child),
            (Some(Walk::Advance(_) | Walk::Reprice(_)), Task::Indices(_))
                | (Some(Walk::Closeouts(_)), Task::Closeouts(_))
        ),
        (Task::Timeline(timeline), Task::Boundary(boundary)) => {
            timeline.stage == TimelineStage::Boundary
                && boundary.at <= timeline.target
                && boundary.last == (boundary.at == timeline.target)
        }
        (Task::Timeline(timeline), Task::FilledCheck(_)) => timeline.stage == TimelineStage::Deferred,
        (Task::Boundary(boundary), child) => {
            let taken = boundary.taken.checked_sub(1);
            let named = |ids: &[String], id: &String| taken.and_then(|at| ids.get(at)) == Some(id);
            let opening =
                |id: &String| taken.and_then(|at| boundary.openings.get(at)).is_some_and(|(_, _, at)| at == id);
            match (boundary.stage, child) {
                (BoundaryStage::Weekend, Task::Closeouts(walk)) => {
                    matches!(&walk.site, Site::Weekend { at, .. } if *at == boundary.at)
                }
                (BoundaryStage::Captures, Task::Capture(capture)) => named(&boundary.due, &capture.id),
                (BoundaryStage::Openings, Task::Dividend(dividend)) => opening(&dividend.id),
                (BoundaryStage::Openings, Task::Split(split)) => opening(&split.id),
                (BoundaryStage::Advance, Task::Indices(_)) => true,
                (BoundaryStage::Closeouts, Task::Closeouts(walk)) => {
                    matches!(walk.site, Site::All) && !boundary.openings.is_empty()
                }
                (BoundaryStage::Rollover, Task::Rollover(rollover)) => rollover.at == boundary.at,
                _ => false,
            }
        }
        (Task::Rollover(rollover), Task::Closeouts(walk)) => {
            rollover.stage == RolloverStage::Closeouts && matches!(walk.site, Site::All)
        }
        (Task::Reopen(reopening), child) => {
            let rest = reopening.orders.iter().filter(|(_, _, reduce_only)| !reduce_only).count();
            let in_round = || reopening.round.as_ref().is_some_and(|round| round.at < round.due.len());
            match (&reopening.awaiting, child) {
                (Some(Awaiting::MarketOrder { close: true, .. }), Task::OrderFill(_)) => in_round(),
                (Some(Awaiting::MarketOrder { close: false, .. }), Task::OrderFill(_))
                | (Some(Awaiting::Rest), Task::Trigger(_)) => reopening.rest_at < rest,
                (Some(Awaiting::Close), Task::Trigger(_) | Task::LevelFire(_)) => in_round(),
                _ => false,
            }
        }
        _ => false,
    }
}

/// Whether a unit can end with `task` on top, holding a place within what it holds. A walk that calls a task or
/// returns at its first step is never on top at a unit's end.
fn rests(task: &Task) -> bool {
    match task {
        Task::LevelRound(round) => {
            round.round.as_ref().is_none_or(|round| !round.firing && round.at <= round.candidates.len())
        }
        Task::Resting(_) | Task::Closeouts(_) => true,
        Task::CloseOut(close_out) => !close_out.filling(),
        Task::FilledCheck(check) => check.at <= check.accounts.len(),
        Task::Book(booking) => booking.booked.is_some(),
        Task::CloseAll(walk) => walk.at <= walk.req.closes.len(),
        Task::Oco(oco) => oco.at <= oco.ids.len(),
        Task::Multi(walk) => {
            let settling = walk.accepted && walk.booking.is_none() && walk.overlay.is_applied();
            walk.priced.len() <= walk.req.legs.len()
                && (walk.begun || !walk.accepted)
                && walk.booking.as_ref().is_none_or(|booking| booking.booked.is_some())
                && (walk.debt.is_none() || settling && walk.priced.len() == walk.req.legs.len())
        }
        Task::Reopen(reopening) => {
            let rest = reopening.orders.iter().filter(|(_, _, reduce_only)| !reduce_only).count();
            let round_fits = reopening
                .round
                .as_ref()
                .is_none_or(|round| round.at <= round.due.len() && (round.built || round.mid.is_some()));
            let round_in_closes = reopening.round.is_none() || matches!(reopening.stage, ReopenStage::Closes { .. });
            reopening.awaiting.is_none() && reopening.rest_at <= rest && round_fits && round_in_closes
        }
        Task::Markouts(pass) => !pass.restoring || pass.attempted > 0,
        Task::Admin(walks) => walks.at <= walks.walks.len(),
        Task::Timeline(timeline) => {
            matches!(timeline.stage, TimelineStage::Discover { .. })
                && timeline.walked <= MAX_CATCH_UP_BOUNDARIES as u64
        }
        Task::Capture(capture) => capture.begun,
        Task::Dividend(dividend) => dividend.stage != DividendStage::Begin,
        Task::Split(split) => split.stage != SplitStage::Begin,
        Task::Rollover(rollover) => match &rollover.stage {
            RolloverStage::Charge { positions, accounts, frontier, .. } => {
                frontier.len() as u32 == accounts.count_ones() && accounts <= positions && *positions < u64::MAX / 2
            }
            RolloverStage::Closeouts => false,
        },
        // A boundary rests only once it has read an action due at it and called nothing for it.
        Task::Boundary(boundary) => match boundary.stage {
            BoundaryStage::Captures => (1..=boundary.due.len()).contains(&boundary.taken),
            BoundaryStage::Openings => (1..=boundary.openings.len()).contains(&boundary.taken),
            _ => false,
        },
        Task::Indices(_) | Task::LevelFire(_) | Task::Trigger(_) | Task::OrderFill(_) | Task::Place(_) => false,
    }
}

impl Engine {
    /// Whether the state holds what `work`'s tasks name and keep: their markets listed, their accounts held, a
    /// weekend close-out's markets marked, a check's parameters set and its close-out level theirs, a matched markout
    /// queued, a close-out's members and a booked fill's position the account's, a guaranteed stop's close the one
    /// its position gives; and whether each fill a task books and each order it holds passes the bounds the engine
    /// checked it against. A multi-order's overlay holds state values, which the continuation carries as the root
    /// carries the rest: they are checked to be the order's account and markets, and its booking against them.
    pub(crate) fn admits_work(&self, work: &Work) -> bool {
        work.tasks.iter().enumerate().all(|(at, task)| {
            let child = work.tasks.get(at + 1);
            self.admits_task(task, child) && self.leaves_levels_fit(task, child)
        })
    }

    /// Whether a triggered order `child` of `parent` leaves its fill's levels as its caller does: a reopening's from
    /// `V115`, which fires them among its closes, and no other's, whose fill checks them at once.
    fn leaves_levels_fit(&self, parent: &Task, child: Option<&Task>) -> bool {
        let Some(Task::Trigger(trigger)) = child else { return true };
        let leaves = matches!(parent, Task::Reopen(_)) && self.protocol_version >= ProtocolVersion::V115;
        match trigger.stage {
            TriggerStage::Filling { .. } => trigger.leaves_levels == leaves,
            TriggerStage::Attached => !trigger.leaves_levels,
            _ => true,
        }
    }

    /// Whether the state holds what `task` names and keeps, `child` the task it waits for.
    fn admits_task(&self, task: &Task, child: Option<&Task>) -> bool {
        let listed = |market: &MarketId| self.markets.contains_key(market);
        let held = |account: &AccountId| self.accounts.contains_key(account);
        let queued = |at: &u64| at.checked_sub(self.markout_base).is_some_and(|at| at < self.markouts.len() as u64);
        let level = |level_bps: i64| self.params.as_ref().is_some_and(|params| params.closeout_level_bps == level_bps);
        match task {
            Task::Indices(indices) => {
                indices.marked.iter().all(|(id, mid)| listed(id) && mid.is_valid_input())
                    && indices.closeouts.iter().all(listed)
            }
            Task::LevelRound(round) => listed(&round.market),
            Task::LevelFire(fire) => listed(&fire.market) && held(&fire.account) && self.admits_firing(fire, child),
            Task::Resting(walk) => listed(&walk.market),
            Task::Trigger(trigger) => match &trigger.stage {
                TriggerStage::Begin | TriggerStage::Attached => true,
                TriggerStage::Filling { order }
                | TriggerStage::SliceFilling { order }
                | TriggerStage::Slice { order, .. } => {
                    let levels = PositionLevels::named(order.take_profit, order.stop_loss, order.trail_bps);
                    self.order_fits((trigger.account, order.market), order.qty, order.kind, levels)
                }
            },
            Task::Closeouts(walk) => self.admits_site(&walk.site),
            Task::CloseOut(close_out) => self.admits_close_out(close_out),
            Task::FilledCheck(check) => level(check.level_bps),
            // Tied to its command (`Work::runs_for`).
            Task::CloseAll(_) => true,
            // A pair's legs left to check are a limit or stop order of its account, or gone.
            Task::Oco(oco) => self.accounts.get(&oco.account).is_some_and(|acct| {
                let resting =
                    |id| acct.orders.get(id).is_none_or(|order| !matches!(order.kind, OrderKind::Market { .. }));
                oco.ids.iter().skip(oco.at).all(resting)
            }),
            Task::Place(placing) => self.order_fits(
                (placing.req.account, placing.req.market),
                placing.req.qty,
                placing.req.kind,
                placing.req.levels(),
            ),
            Task::Book(booking) => self.admits_booking(booking, None),
            Task::OrderFill(fill) => {
                self.order_fits((fill.req.account, fill.req.market), fill.req.qty, fill.req.kind, fill.req.levels())
            }
            Task::Multi(walk) => {
                let markets: Vec<MarketId> = walk.req.legs.iter().map(|leg| leg.market).collect();
                let over = walk.overlay.parts.as_ref().map(|parts| parts.account());
                let booking_fits = walk.booking.as_ref().is_none_or(|booking| {
                    booking.exec.account == walk.req.account
                        && markets.contains(&booking.exec.market)
                        && self.admits_booking(booking, over)
                });
                let priced_fit = walk.priced.iter().zip(&markets).all(|((_, fill), market)| {
                    let converts =
                        self.markets.get(market).is_some_and(|state| state.spec.quote_currency.fx_market().is_some());
                    fill.fits(*market, converts)
                });
                let debt_fits = walk.debt.as_ref().is_none_or(|debt| {
                    self.protocol_version >= ProtocolVersion::V117 && self.debt_under_way(debt, walk.req.account)
                });
                held(&walk.req.account)
                    && markets.iter().all(listed)
                    && booking_fits
                    && priced_fit
                    && debt_fits
                    && walk.overlay.parts.as_ref().is_none_or(|parts| parts.covers(walk.req.account, &markets))
                    && walk.overlay.matched.keys().all(queued)
            }
            Task::Reopen(reopening) => {
                // A waiting market order is its fill's request's, which the fill's own check bounds.
                let awaits_fits = match (&reopening.awaiting, child) {
                    (Some(Awaiting::MarketOrder { account, order, .. }), Some(Task::OrderFill(fill))) => {
                        let req = &fill.req;
                        fill.order_id == order.order_id
                            && (req.account, req.market, req.side, req.qty, req.kind)
                                == (*account, order.market, order.side, order.qty, order.kind)
                            && (req.take_profit, req.stop_loss, req.trail_bps)
                                == (order.take_profit, order.stop_loss, order.trail_bps)
                    }
                    (Some(Awaiting::MarketOrder { .. }), _) => false,
                    _ => true,
                };
                listed(&reopening.market) && reopening.mid.is_none_or(Fixed::is_valid_input) && awaits_fits
            }
            // Each markout the pass attempted was taken from the front, which moved the front's index up past it.
            Task::Markouts(pass) => {
                pass.attempted <= self.markouts.len() as u64
                    && (self.protocol_version < ProtocolVersion::V9 || pass.attempted <= self.markout_base)
            }
            Task::Admin(walks) => walks.walks.iter().all(|walk| match walk {
                Walk::Advance(markets) | Walk::Sessions(markets) => markets.iter().all(listed),
                Walk::Reprice(market) => listed(market),
                Walk::Closeouts(site) => self.admits_site(site),
            }),
            Task::Timeline(timeline) => timeline.target <= MAX_STAMP_MS && self.admits_discovery(&timeline.stage),
            // From its first step, which runs in the unit that calls it, the boundary's time is the engine's.
            Task::Boundary(boundary) => self.now == boundary.at,
            Task::Capture(capture) => self
                .corporate_actions
                .get(&capture.id)
                .is_some_and(|pending| pending.instruction.market == capture.market),
            Task::Dividend(dividend) => {
                let gross = match &dividend.stage {
                    DividendStage::Check { gross, .. } | DividendStage::Pay { gross } => *gross,
                    DividendStage::Begin | DividendStage::Forget { .. } => Fixed::ZERO,
                };
                let pending = self.corporate_actions.get(&dividend.id);
                pending.is_some_and(|pending| matches!(pending.instruction.adjustment, Adjustment::Dividend { .. }))
                    && in_bound(Some(gross))
            }
            Task::Split(split) => self.corporate_actions.get(&split.id).is_some_and(|pending| {
                matches!(pending.instruction.adjustment, Adjustment::Split { .. })
                    && listed(&pending.instruction.market)
            }),
            // A rollover charges at its own time, which stays the one due until it has charged, and its net stays in
            // range.
            Task::Rollover(rollover) => match &rollover.stage {
                RolloverStage::Charge { net, .. } => {
                    self.params.is_some() && self.next_rollover == Some(rollover.at) && in_bound(Some(*net))
                }
                RolloverStage::Closeouts => self.params.is_some(),
            },
        }
    }

    /// Whether the timeline's search for the next boundary, when under way, holds what it found: the actions due at
    /// its earliest boundary in id order, none past the last it read, and the first of them pending, not failed and
    /// next at that boundary, which is then an action's own, as the instruction bounds it, though after a deferral it
    /// may precede the engine's time; none due before any is found. It reads that one action, among the unit's
    /// reads: the boundary reads each of the others again as it takes it, passing over any not due there.
    fn admits_discovery(&self, stage: &TimelineStage) -> bool {
        let TimelineStage::Discover { after, earliest, due } = stage else { return true };
        let in_order = due.windows(2).all(|pair| pair[0] < pair[1])
            && due.last().is_none_or(|last| after.as_ref().is_some_and(|after| last <= after));
        let first_due = match (earliest, due.first()) {
            (Some(at), Some(id)) => self
                .corporate_actions
                .get(id)
                .is_some_and(|pending| pending.failure.is_none() && pending.boundary() == *at),
            (None, None) => true,
            _ => false,
        };
        in_order && first_due
    }

    /// Whether the state holds what a close-out check at `site` reads: its market listed, the parameters set, and a
    /// weekend gap's markets listed.
    fn admits_site(&self, site: &Site) -> bool {
        match site {
            Site::Market(market) => self.markets.contains_key(market) && self.params.is_some(),
            Site::All => self.params.is_some(),
            Site::Weekend { closing, .. } => closing.iter().all(|market| self.markets.contains_key(market)),
        }
    }

    /// Whether the state holds what a close-out's step under way reads: at a price, the parameters' close-out level;
    /// at a weekend gap, a margin discount of at most the whole margin; its account holding each member's position as
    /// the step took it, in a listed market, marked at a weekend gap's start; and a debt under way only its account's,
    /// once that account holds no position and its bets' sale has tried a listed binary market, as a unit leaves it
    /// (the sale's first unit names the market it tried, which stays listed through the close-out), with nothing
    /// filling.
    fn admits_close_out(&self, close_out: &CloseOut) -> bool {
        let (weekend, context_fits) = match &close_out.context {
            Context::Price { level_bps } => {
                (false, self.params.as_ref().is_some_and(|params| params.closeout_level_bps == *level_bps))
            }
            Context::Weekend { closing, discount_bps, .. } => (
                true,
                (0..=10_000).contains(discount_bps) && closing.iter().all(|market| self.markets.contains_key(market)),
            ),
        };
        let acct = self.accounts.get(&close_out.account);
        let debt_fits = close_out
            .debt
            .as_ref()
            .is_none_or(|debt| self.debt_under_way(debt, close_out.account) && !close_out.filling());
        let members = close_out.members().iter().all(|(market, pos)| {
            let marked = self.markets.get(market).is_some_and(|state| !weekend || state.mark.is_some());
            marked && acct.is_some_and(|acct| acct.positions.get(market) == Some(pos))
        });
        context_fits && members && debt_fits
    }

    /// Whether `debt` is a settlement of `account`'s debt under way as a unit leaves it: `account`'s own, once it holds no
    /// position and its bets' sale has tried a listed binary market (the sale's first unit names the market it tried,
    /// which stays listed through the command).
    fn debt_under_way(&self, debt: &BadDebt, account: AccountId) -> bool {
        let flat = self.accounts.get(&account).is_some_and(|acct| acct.positions.is_empty());
        let binary = |market| self.markets.get(&market).is_some_and(|state| state.spec.binary.is_some());
        let begun = debt.sale.is_some_and(|sale| sale.after.is_some_and(binary));
        debt.account == account && begun && flat
    }

    /// Whether `fire`'s firing, when under way, closes its account's position in its market through `child`'s booking,
    /// at a level within twice the input bound, with a guaranteed stop's close the one its position and level give:
    /// the units the booking found, a closing price within that bound, a shortfall within the notional bound, and
    /// the premium its levels charge on those units.
    fn admits_firing(&self, fire: &LevelFire, child: Option<&Task>) -> bool {
        let Some(firing) = &fire.firing else { return true };
        let Some(Task::Book(booking)) = child else { return false };
        let Some(booked) = booking.booked.as_ref().filter(|_| self.admits_booking(booking, None)) else { return false };
        let within = |price: Fixed| price.is_positive() && price <= Fixed::MAX_INPUT.mul_int(2);
        let closes = (booking.exec.account, booking.exec.market) == (fire.account, fire.market);
        let close_fits = firing.close.is_none_or(|close| {
            let (Some(state), Some(acct)) = (self.markets.get(&fire.market), self.accounts.get(&fire.account)) else {
                return false;
            };
            let Some(levels) = acct.levels.get(&fire.market) else { return false };
            if close.qty != booked.held || close.level != firing.price || !within(close.closing_price) {
                return false;
            }
            // What charging it works out, with nothing out of range.
            let units = Fixed::from_raw(close.qty.raw().unsigned_abs().min(i128::MAX as u128) as i128);
            let better = (close.level - close.closing_price).max(close.closing_price - close.level);
            let currency = state.spec.quote_currency;
            let usd = |amount: Option<Fixed>| {
                amount.and_then(|amount| currency.checked_to_usd(amount, state.fx_mark, Rounding::Up))
            };
            let shortfall = usd(units.checked_mul_div(better, Fixed::ONE, Rounding::Up));
            let notional = usd(units.checked_mul_div(close.level, Fixed::ONE, Rounding::Up));
            in_bound(shortfall)
                && in_bound(notional)
                && close.premium
                    == self.guaranteed_premium(fire.market, close.qty, close.level, levels.premium_tenth_bps)
        });
        closes && within(firing.price) && close_fits
    }

    /// Whether `booking` books a fill of a held account in a listed market at values a fill prices at, against the
    /// account as `holder` holds it, or the state where it is `None`: a positive quantity whose notional, in its
    /// currency and in USD, is within the notional bound, its index within the input bound and its price within
    /// twice it, an FX index within it exactly when the market converts at one, the position it leaves the
    /// account's and the one it found that less the fill, and its matching within the fill's quantity.
    fn admits_booking(&self, booking: &Booking, holder: Option<&Account>) -> bool {
        let (exec, priced) = (&booking.exec, &booking.priced);
        let Some(market) = self.markets.get(&exec.market) else { return false };
        let Some(acct) = holder.or_else(|| self.accounts.get(&exec.account)) else { return false };
        if !priced.qty.is_positive() || !self.accounts.contains_key(&exec.account) {
            return false;
        }
        let currency = market.spec.quote_currency;
        let fx_fits = match currency.fx_market() {
            None => priced.fx.is_none(),
            Some(_) => priced.fx.is_some_and(Fixed::is_valid_input),
        };
        let price_fits = priced.price.is_positive() && priced.price <= Fixed::MAX_INPUT.mul_int(2);
        let notional = priced.qty.checked_mul_div(priced.price, Fixed::ONE, Rounding::Up);
        let usd = notional.and_then(|notional| currency.checked_to_usd(notional, priced.fx, Rounding::Up));
        let position = acct.positions.get(&exec.market).map_or(Fixed::ZERO, |pos| pos.qty);
        let booked_fits = booking.booked.as_ref().is_none_or(|booked| {
            booked.position == position
                && booked.held.raw() != i128::MIN
                && booked.held.raw().checked_add(priced.delta.raw()) == Some(position.raw())
                && booked.marking.within(priced.qty)
        });
        priced.delta == exec.side.signed(priced.qty)
            && priced.mid.is_valid_input()
            && price_fits
            && fx_fits
            && in_bound(notional)
            && in_bound(usd)
            && booked_fits
    }
}

/// Whether `amount` was worked out and is within the notional bound, an eighth of `Fixed`'s range: what a fill or
/// close a continuation keeps may come to, so the sums it joins stay in range.
fn in_bound(amount: Option<Fixed>) -> bool {
    amount.is_some_and(|amount| amount.raw().unsigned_abs() <= (i128::MAX / 8) as u128)
}
