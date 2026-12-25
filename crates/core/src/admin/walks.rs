//! The walks an admin command's action sets off once it has applied: new parameters' and a listing's price
//! updates and close-out checks, and a vote's restriction's close-out check. The action names them in order as it
//! applies (`Engine::walks`), and its command runs them as one task once the action is done, before its outcome
//! (`AdminWalks`), so each walk takes one member a unit as it does at a price, in the order it ran in before.

use std::ops::Not;

use serde::{Deserialize, Serialize};

use crate::closeout::{CloseoutWalk, Site};
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::machine::work::{Outcome, Step, Task};
use crate::types::MarketId;

/// A walk an admin command's action sets off.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Walk {
    /// Every market brought to the sequenced time, the markets named processed as a price update does
    /// (`Engine::advance_markets`).
    Advance(Vec<MarketId>),
    /// Before `V12`, a listing's price update of a market others convert at (`Engine::reprice`).
    Reprice(MarketId),
    /// The sessions of the markets named, refreshed.
    Sessions(Vec<MarketId>),
    /// A close-out check (`closeout::Site`).
    Closeouts(Site),
}

/// An admin command's walks, run in order, then the command's outcome.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdminWalks {
    pub(crate) walks: Vec<Walk>,
    /// How many it has taken.
    #[serde(default)]
    pub(crate) at: usize,
    /// Whether `AdminApplied` follows them.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub(crate) applied: bool,
}

impl Engine {
    /// Runs `walks`, which an admin command's action sets off, in order: now, or while the command's action applies,
    /// once it is done (`Engine::admin_dispatch`).
    pub(crate) fn walks(&mut self, walks: Vec<Walk>, events: &mut Events) {
        match self.admin_walks.as_mut() {
            Some(deferred) => deferred.extend(walks),
            None if walks.is_empty() => {}
            None => self.run_task(Task::Admin(AdminWalks { walks, at: 0, applied: false }), events),
        }
    }

    /// Checks every account for close-out as an admin command's action sets it off (`Engine::walks`).
    pub(crate) fn walk_all_closeouts(&mut self, events: &mut Events) {
        self.walks(vec![Walk::Closeouts(Site::All)], events);
    }

    /// Applies an admin command's action with `apply`, then the walks it set off, then, when `outcome` says so, its
    /// `AdminApplied` or `AdminRejected`: the task that runs the walks and the outcome after them, or `None` once
    /// the outcome is out.
    pub(crate) fn admin_dispatch(
        &mut self,
        apply: impl FnOnce(&mut Self, &mut Events) -> Result<(), String>,
        outcome: bool,
        events: &mut Events,
    ) -> Option<Task> {
        let (result, walks) = self.collecting_walks(|engine| apply(engine, events));
        self.admin_outcome(result, walks, outcome, events)
    }

    /// Runs `apply`, an admin command's action or a unit of it, keeping the walks it sets off (`Engine::walks`).
    pub(crate) fn collecting_walks<R>(&mut self, apply: impl FnOnce(&mut Self) -> R) -> (R, Vec<Walk>) {
        let held = self.admin_walks.replace(Vec::new());
        assert!(held.is_none(), "an admin command's action applies alone");
        let applied = apply(self);
        (applied, self.admin_walks.take().unwrap_or_default())
    }

    /// The task that runs `walks`, an admin command's action's, and then, when `outcome` says so, its outcome
    /// `result`; or `None` once the outcome is out.
    pub(crate) fn admin_outcome(
        &mut self,
        result: Result<(), String>,
        walks: Vec<Walk>,
        outcome: bool,
        events: &mut Events,
    ) -> Option<Task> {
        match result {
            Ok(()) if !walks.is_empty() => return Some(Task::Admin(AdminWalks { walks, at: 0, applied: outcome })),
            // An action that refuses sets off no walk: each refusal comes before the walks it would set off.
            Err(_) if !walks.is_empty() => self.walks(walks, events),
            _ => {}
        }
        if outcome {
            events.push(super::admin_event(result));
        }
        None
    }

    /// One step of an admin command's walks: the next one begun, its first step in the same unit, or once each has
    /// run, the command's outcome.
    pub(crate) fn step_admin_walks(&mut self, task: &mut AdminWalks, events: &mut Events) -> Step {
        let Some(walk) = task.walks.get(task.at).cloned() else {
            if task.applied {
                events.push(Event::AdminApplied);
            }
            return Step::Return(Outcome::Done);
        };
        task.at += 1;
        match walk {
            Walk::Advance(priced) => Step::Call(Task::Indices(self.begin_advance(&priced, events))),
            Walk::Reprice(market) => self.reprice(market, events).map_or(Step::Yield, Step::Call),
            Walk::Sessions(markets) => {
                markets.into_iter().for_each(|market| self.refresh_session(market, events));
                Step::Yield
            }
            Walk::Closeouts(site) => Step::Call(Task::Closeouts(CloseoutWalk::new(site))),
        }
    }
}
