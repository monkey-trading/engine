//! Corporate cutoffs, ex-date openings and financing share one chronological transition loop.

use std::collections::{BTreeMap, BTreeSet};

use crate::corporate::{Adjustment, MAX_CATCH_UP_BOUNDARIES};
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::notes::MAX_NOTE_EPOCHS_PER_COMMAND;
use crate::protocol::ProtocolVersion;
use crate::types::Millis;

impl Engine {
    /// Whether, from `V33`, a command stamped `ts` would be deferred: more than `MAX_CATCH_UP_BOUNDARIES` distinct
    /// rollover and corporate boundaries precede `ts`, or from `V100` the notes have yet to accrue to more than
    /// `MAX_NOTE_EPOCHS_PER_COMMAND` staking epochs' ends by `ts`. The sequencer sequences `Tick`s while this holds,
    /// so no command is deferred.
    pub fn catch_up_pending(&self, ts: Millis) -> bool {
        if self.protocol_version < ProtocolVersion::V33 {
            return false;
        }
        // From `V100` more staking epochs' ends than `MAX_NOTE_EPOCHS_PER_COMMAND` to accrue the notes to defer it too.
        if self.protocol_version >= ProtocolVersion::V100 && self.note_epochs_behind(ts) > MAX_NOTE_EPOCHS_PER_COMMAND {
            return true;
        }
        let mut boundaries: BTreeSet<Millis> = self
            .corporate_actions
            .values()
            .filter(|p| p.failure.is_none())
            .flat_map(|p| {
                [(p.quantities.is_none()).then_some(p.instruction.previous_close), Some(p.instruction.ex_open)]
            })
            .flatten()
            .filter(|at| *at < ts)
            .collect();
        let mut rollover = self.next_rollover.zip(self.params.as_ref().map(|params| &params.rollover));
        while boundaries.len() <= MAX_CATCH_UP_BOUNDARIES {
            let Some((at, schedule)) = rollover.filter(|(at, _)| *at < ts) else { break };
            boundaries.insert(at);
            rollover = Some((schedule.next_after(at), schedule));
        }
        boundaries.len() > MAX_CATCH_UP_BOUNDARIES
    }

    /// Whether a command stamped `ts` would carry a mass event in its own events: the daily rollover, a MONKEY period
    /// close, a distribution epoch close or the notes' accrual to an epoch's end. The sequencer sequences a `Tick`
    /// first, so a client's reply holds only its own events.
    pub fn mass_event_due(&self, ts: Millis) -> bool {
        self.next_rollover.is_some_and(|at| at <= ts)
            || self.emission_close_due(ts)
            || self.staking_close_due(ts)
            || self.note_epochs_behind(ts) > 0
    }

    /// Advances past boundaries at recorded prices; target-time execution waits for the incoming
    /// quote. From `V60` the start of a market's weekend gap, where its weekend close-outs run first,
    /// and its reopening are boundaries too, though ones the `V33` bound does not count. Returns
    /// whether target-time adjustments require an account-wide margin check, or `None` when, from
    /// `V33`, more than `MAX_CATCH_UP_BOUNDARIES` boundaries precede `target`: the rest wait for later
    /// commands and this one does nothing else.
    pub(crate) fn run_corporate_timeline(
        &mut self,
        previous: Millis,
        target: Millis,
        events: &mut Events,
    ) -> Option<bool> {
        self.now = previous;
        let bounded = self.protocol_version >= ProtocolVersion::V33;
        let mut walked = 0;
        loop {
            let corporate = self
                .corporate_actions
                .values()
                .filter(|p| p.failure.is_none())
                .map(|p| if p.quantities.is_none() { p.instruction.previous_close } else { p.instruction.ex_open })
                .min();
            let counted = corporate.into_iter().chain(self.next_rollover).filter(|at| *at <= target).min();
            // From `V60` a weekend gap's start and reopening are boundaries, though not ones the bound
            // counts.
            let weekend = self.next_weekend_boundary().filter(|at| *at <= target);
            let Some(at) = counted.into_iter().chain(weekend).min() else { break };
            if bounded && at < target && counted == Some(at) {
                if walked == MAX_CATCH_UP_BOUNDARIES {
                    events.push(Event::CatchUpDeferred { due: at });
                    self.now = target;
                    return None;
                }
                walked += 1;
            }
            self.now = at;
            // A floor or restriction still in force at this boundary prices what the boundary does.
            self.lapse_stress_floors(events);
            self.lapse_restrictions(events);
            // A weekend gap's close-outs run at its start, after the lapses above and before the
            // captures, session refresh and rollover at it; a gap's reopening moves it on.
            self.run_weekend_boundaries(at, events);
            let captures: Vec<_> = self
                .corporate_actions
                .iter()
                .filter(|(_, p)| p.failure.is_none() && p.quantities.is_none() && p.instruction.previous_close == at)
                .map(|(id, p)| (id.clone(), p.instruction.market))
                .collect();
            for (id, market) in captures {
                let quantities = self
                    .hot_indexes
                    .as_ref()
                    .expect("apply builds derived indexes")
                    .holders
                    .get(&market)
                    .into_iter()
                    .flat_map(|holders| holders.iter())
                    .map(|account| (*account, self.accounts[account].positions[&market].qty))
                    .collect::<BTreeMap<_, _>>();
                events.push(Event::CorporateEntitlementsCaptured {
                    id: id.clone(),
                    market,
                    at,
                    accounts: quantities.len(),
                });
                self.corporate_actions.get_mut(&id).expect("selected above").quantities = Some(quantities);
            }
            self.refresh_all_sessions(events);
            // Same-open dividends pay the holdings captured at the previous close, in those share
            // units, before any split. Stable market/id ordering resolves ties across markets.
            let mut openings: Vec<_> = self
                .corporate_actions
                .iter()
                .filter(|(_, p)| p.failure.is_none() && p.quantities.is_some() && p.instruction.ex_open == at)
                .map(|(id, p)| {
                    (matches!(p.instruction.adjustment, Adjustment::Split { .. }), p.instruction.market, id.clone())
                })
                .collect();
            openings.sort();
            let adjusted = !openings.is_empty();
            for (_, market, id) in openings {
                let pending = self.corporate_actions[&id].clone();
                let result = if self.markets[&market].corporate_action_blocked {
                    Err("a failed split has blocked this market".into())
                } else {
                    match pending.instruction.adjustment {
                        Adjustment::Dividend { .. } => self.apply_corporate_dividend(&pending, events),
                        Adjustment::Split { new_units, old_units } => {
                            self.apply_corporate_split(&pending.instruction, new_units, old_units, events)
                        }
                    }
                };
                match result {
                    Ok(()) => {
                        self.corporate_actions.remove(&id);
                        events.push(Event::CorporateActionApplied { id, market, at });
                    }
                    // A failed dividend pays nothing and leaves dealing open; a failed split leaves
                    // share units ambiguous, so its market stops dealing and stays locked.
                    Err(reason) if matches!(pending.instruction.adjustment, Adjustment::Split { .. }) => {
                        self.corporate_actions.get_mut(&id).expect("pending action exists").failure =
                            Some(reason.clone());
                        self.markets.get_mut(&market).expect("pending market exists").corporate_action_blocked = true;
                        events.push(Event::CorporateActionFailed { id, market, at, reason });
                        self.refresh_session(market, events);
                    }
                    Err(reason) => {
                        self.corporate_actions.remove(&id);
                        events.push(Event::CorporateActionFailed { id, market, at, reason });
                    }
                }
            }
            if at == target {
                return Some(adjusted);
            }
            // No opening margin check may see another market's pre-split books at this instant.
            self.advance_markets(&[], events);
            if adjusted {
                self.check_all_closeouts(events);
            }
            if self.next_rollover == Some(at) {
                self.run_one_rollover(events);
            }
        }
        self.now = target;
        self.lapse_stress_floors(events);
        self.lapse_restrictions(events);
        Some(false)
    }
}
