//! The walks over the accounts a check closes out: a check site's (a market's holders, every account with
//! positions, a weekend gap's), and the accounts a command's fills touched, one account's close-out a unit.
//!
//! A check site's accounts are those its rule visits, in account order: a market's holders, every account with
//! positions, or a closing market's holders. The close-out index speeds the live path only (`closeout_index`): a walk
//! that runs to its end at once takes the accounts the index finds below their level, once, as the site always
//! has, while a micro-step visits every account the rule names, one a unit, the next after the last from the holders
//! index, valuing that account alone. A close-out of an account at or above its level closes nothing, and no
//! close-out changes another account's decision, so both walks make the same close-outs, as the close-out oracle
//! checks.

use std::collections::BTreeSet;
use std::ops::Bound;

use serde::{Deserialize, Serialize};

use crate::closeout::{CloseOut, Context};
use crate::command::Command;
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::machine::is_admin;
use crate::machine::work::{Outcome, Step, Task};
use crate::types::{AccountId, MarketId, Millis};

/// Which accounts a close-out check visits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Site {
    /// The holders of a market whose valuation moved.
    Market(MarketId),
    /// Every account with positions.
    All,
    /// The holders of the markets whose weekend gap starts at `at`.
    Weekend { at: Millis, closing: BTreeSet<MarketId> },
}

/// A check site's close-outs under way.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CloseoutWalk {
    pub(crate) site: Site,
    /// The last account it called a close-out on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) after: Option<AccountId>,
    /// The accounts the site names, taken once by a walk that runs to its end at once, and the next of them.
    #[serde(skip)]
    named: Option<(Vec<AccountId>, usize)>,
    /// What the close-out under way must leave of every other account, under the close-out oracle.
    #[cfg(feature = "closeout-oracle")]
    #[serde(skip)]
    before: Option<crate::closeout_index::Snapshot>,
}

/// The accounts a command's fills touched, checked once its fills are done (`Engine::check_filled_accounts`), in
/// account order: the engine holds them while the check runs, and the continuation commits them by their tree
/// (`closeout::filled`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FilledCheck {
    /// How many accounts it checks.
    pub(crate) count: u64,
    /// How many it has checked.
    #[serde(default)]
    pub(crate) at: u64,
    /// The last account it called a close-out on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) after: Option<AccountId>,
    pub(crate) level_bps: i64,
    /// An admin command's outcome, its last event so far, taken back to stay its last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) outcome: Option<Event>,
}

impl CloseoutWalk {
    /// The close-outs `site` calls for, none begun.
    pub(crate) fn new(site: Site) -> Self {
        Self {
            site,
            after: None,
            named: None,
            #[cfg(feature = "closeout-oracle")]
            before: None,
        }
    }
}

impl Engine {
    /// One step of a check site's walk: the close-out under way taken up, a unit's end; or the next account after the
    /// last called on its close-out, the index's next below its level in the live path and the rule's next in a
    /// micro-step; or none left.
    pub(crate) fn step_closeouts(&mut self, walk: &mut CloseoutWalk, outcome: Option<Outcome>, stepping: bool) -> Step {
        if outcome.is_some() {
            #[cfg(feature = "closeout-oracle")]
            if let (Some(account), before) = (walk.after, walk.before.take()) {
                self.oracle_after_close_out(account, before);
            }
            return Step::Yield;
        }
        let next = match (stepping, &mut walk.named) {
            (false, Some((accounts, at))) => {
                *at += 1;
                accounts.get(*at - 1).copied()
            }
            (false, named @ None) => {
                let accounts = self.site_accounts(&walk.site);
                let first = accounts.first().copied();
                *named = Some((accounts, 1));
                first
            }
            (true, _) => self.next_holder(&walk.site, walk.after),
        };
        let Some(account) = next else { return Step::Return(Outcome::Done) };
        walk.after = Some(account);
        let close_out = match &walk.site {
            Site::Weekend { at, closing } => self.weekend_close_out_task(account, closing, *at),
            Site::Market(_) | Site::All => {
                let level_bps = self.params.as_ref().expect("a check site has parameters").closeout_level_bps;
                #[cfg(feature = "closeout-oracle")]
                if !stepping {
                    walk.before = self.oracle_before_close_out(account);
                }
                Task::CloseOut(CloseOut::new(account, Context::Price { level_bps }))
            }
        };
        Step::Call(close_out)
    }

    /// The first account after `after` that `site`'s rule visits, in account order: a holder of its market, of any
    /// market, or of a market whose weekend gap starts, from the holders index.
    pub(crate) fn next_holder(&mut self, site: &Site, after: Option<AccountId>) -> Option<AccountId> {
        self.ensure_hot_indexes();
        // The holders index takes each market's holders from the accounts given, whose entries at a market a step's
        // witness gives are each decided only where it gives the market (`witness::entries`): a walk reads the markets
        // it walks the holders of, so the witness gives them, and a step whose witness left one out ends here.
        // A walk of every holder reads no market, so its witness need give none. An account that the witness gives in
        // part can still have positions that the witness left out, and the account's leaf counts them. The walk
        // therefore also visits each account in `HotIndexes::positions_left_out`. That set is empty in the live engine,
        // so there the walk reads the holders index alone.
        let walked: Vec<MarketId> = match site {
            Site::Market(market) => vec![*market],
            Site::All => Vec::new(),
            Site::Weekend { closing, .. } => closing.iter().copied().collect(),
        };
        for market in &walked {
            let _ = self.markets.get(market);
            self.require_decided(*market);
        }
        let indexes = self.hot_indexes.as_ref().expect("built above");
        let from = after.map_or(Bound::Unbounded, Bound::Excluded);
        let partly = indexes.positions_left_out.range((from, Bound::Unbounded)).next().copied();
        let partly = partly.filter(|_| matches!(site, Site::All));
        let holders = &indexes.holders;
        let next = |market: &MarketId| {
            let held = holders.get(market)?;
            match after {
                Some(after) => held.range((Bound::Excluded(after), Bound::Unbounded)).next().copied(),
                None => held.first().copied(),
            }
        };
        match site {
            Site::Market(market) => next(market),
            Site::All => holders.keys().filter_map(next).chain(partly).min(),
            Site::Weekend { closing, .. } => closing.iter().filter_map(next).min(),
        }
    }

    /// The accounts `site` must call a close-out on, in account order.
    fn site_accounts(&mut self, site: &Site) -> Vec<AccountId> {
        match site {
            Site::Market(market) => self.closeout_accounts(Some(*market)),
            Site::All => self.closeout_accounts(None),
            Site::Weekend { at, closing } => {
                let accounts = self.weekend_closeout_accounts(closing);
                #[cfg(feature = "closeout-oracle")]
                self.oracle_weekend_site(closing, *at, &accounts);
                #[cfg(not(feature = "closeout-oracle"))]
                let _ = at;
                accounts
            }
        }
    }

    /// Checks each account noted since the last check (`note_filled`) for close-out, in account order, as a price's
    /// check does, whatever markets it still holds: closing one leg can leave an account below its level even when
    /// it lowers the requirement, through the spread and the profit fee on a winning leg, and a price's check visits
    /// only the holders of its market. Runs once a command's own fills are done, never between the members of a
    /// close-out group, and on every return of `Engine::apply` that may follow a fill, so the set never outlives its
    /// command: a snapshot holds none. An admin `cmd`'s outcome, its last event so far, stays its last event; with no
    /// `cmd`, the outcome is still to come.
    pub(crate) fn check_filled_accounts(&mut self, cmd: Option<&Command>, events: &mut Events) {
        if let Some(check) = self.begin_filled_check(cmd, events) {
            self.run_task(check, events);
        }
    }

    /// The check of the accounts noted since the last (`check_filled_accounts`), which the engine then holds as the
    /// ones it checks: `None` when none was noted or no grid applies.
    pub(crate) fn begin_filled_check(&mut self, cmd: Option<&Command>, events: &mut Events) -> Option<Task> {
        let accounts = self.filled_accounts.take_noted();
        let level_bps = self.params.as_ref().map(|params| params.closeout_level_bps);
        let level_bps = level_bps.filter(|_| !accounts.is_empty() && self.portfolio_rules().is_some())?;
        let outcome = if cmd.is_some_and(is_admin) { events.take_last() } else { None };
        let count = accounts.len();
        self.filled_accounts.checking = accounts;
        Some(Task::FilledCheck(FilledCheck { count, at: 0, after: None, level_bps, outcome }))
    }

    /// One step of the check of the accounts a command's fills touched: an account's close-out taken up, a unit's
    /// end; or the next account's close-out; or, once each is checked, the admin outcome put back.
    pub(crate) fn step_filled_check(
        &mut self,
        check: &mut FilledCheck,
        outcome: Option<Outcome>,
        events: &mut Events,
    ) -> Step {
        if outcome.is_some() {
            check.at += 1;
            return Step::Yield;
        }
        let next = (check.at < check.count).then(|| self.filled_accounts.checking.next_after(check.after)).flatten();
        let Some(account) = next else {
            self.filled_accounts.checking.clear();
            events.extend(check.outcome.take());
            return Step::Return(Outcome::Done);
        };
        check.after = Some(account);
        Step::Call(Task::CloseOut(CloseOut::new(account, Context::Price { level_bps: check.level_bps })))
    }
}
