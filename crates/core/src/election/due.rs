//! The handover due before a command: a pending rotation, or from `V88` the elections waiting behind the last whose
//! time has come (`waiting`). A micro-step reads the waiting elections and the last one a unit, then finds the
//! candidate seated among those taken, from the latest down, and drops them, each one a unit (`machine`).

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::election::{Election, SeatedCandidate};
use crate::engine::Engine;
use crate::event::Events;
use crate::machine::Progress;
use crate::merkle::Relaid;
use crate::operator_bounds::{PendingRotation, election_refused};
use crate::types::{AccountId, Millis};

/// The elections due before a command, taken under way (`Engine::take_due_handover`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum DueElections {
    /// Reading the waiting elections and the last behind them from `at` (`Reading`).
    Read(Reading),
    /// Finding the candidate seated: the latest of the `taken` elections whose handover is not refused, from the one
    /// before `at` down.
    Seat { at: u64, taken: u64 },
    /// Dropping the taken elections from the front, `left` of them.
    Drop { left: u64 },
}

/// What reading the elections from the first has found: how many waiting ones from the first are due, until the
/// first that is not; and of those not cancelled, the run due so far, its latest's place and the pair it leaves in
/// effect, taken in turn.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reading {
    at: u64,
    taken: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    taken_ended: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    latest: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    run_ended: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pair: Option<(AccountId, Option<B256>)>,
}

impl Engine {
    /// Hands over to a rotation whose notice has run, or the elections waiting behind the last whose time has come by
    /// `ts`, then seats the latest one taken that is not refused and leaves the next handover pending, the walk kept
    /// in `walk`: one election a unit when `stepping`, while the first waiting election's time has come.
    pub(crate) fn take_due_handover(
        &mut self,
        ts: Millis,
        walk: &mut Option<DueElections>,
        events: &mut Events,
        stepping: bool,
    ) -> Progress<()> {
        if walk.is_none() {
            let due = self.operator_election.waiting.first().is_some_and(|first| self.taken_effect_by(first, ts));
            if !due {
                // No waiting election is due, so none is taken (`advance_waiting_elections`).
                self.apply_due_rotation(ts, events);
                return Progress::Done(());
            }
            let pair = self.operator.map(|operator| (operator.address, operator.pq_key_id));
            *walk = Some(DueElections::Read(Reading {
                at: 0,
                taken: 0,
                taken_ended: false,
                latest: None,
                run_ended: false,
                pair,
            }));
        }
        loop {
            let step = walk.as_mut().expect("set above");
            match step {
                DueElections::Read(reading) => {
                    let next = self.chained_election(reading.at).filter(|_| !self.read_enough(reading));
                    if let Some(election) = next {
                        self.read_election(reading, &election, ts, events);
                    } else {
                        let taken = reading.taken;
                        let reading = std::mem::take(reading);
                        self.hand_over_due(reading, ts, events);
                        *step = DueElections::Seat { at: taken, taken };
                    }
                }
                DueElections::Seat { at, taken } => match at.checked_sub(1) {
                    Some(place) => {
                        let election = self.operator_election.waiting[place as usize];
                        if self.refuses_handover_to(election.admin_key, election.admin_pq_key_id) {
                            *at = place;
                        } else {
                            let (candidate, admin_key) = (election.candidate, election.admin_key);
                            self.operator_election.seated = Some(SeatedCandidate { candidate, admin_key });
                            *step = DueElections::Drop { left: *taken };
                        }
                    }
                    None => *step = DueElections::Drop { left: *taken },
                },
                DueElections::Drop { left } if *left > 0 => {
                    let election = self.operator_election.waiting.remove(0);
                    self.record_relaid(Relaid::Election(election.epoch));
                    *left -= 1;
                }
                DueElections::Drop { .. } => {
                    self.leave_next_handover(ts);
                    return Progress::Done(());
                }
            }
            if stepping {
                return Progress::More;
            }
        }
    }

    /// The pending rotation, once its time has come by `ts` and, for an elected key, the staking mirror's finalised
    /// frontier has reached the registry's effective time.
    pub(crate) fn pending_rotation_due(&self, ts: Millis) -> Option<PendingRotation> {
        let reached = self.finalised_chain_time();
        self.operator_bounds.rotation.filter(|rotation| {
            rotation.effective_at <= ts
                && self.election_of(*rotation).is_none_or(|election| reached >= Some(election.registry_effective_at))
        })
    }

    /// The election at `place` among the waiting ones and then the last, if any.
    fn chained_election(&self, place: u64) -> Option<Election> {
        let waiting = &self.operator_election.waiting;
        let place = usize::try_from(place).ok()?;
        waiting
            .get(place)
            .copied()
            .or_else(|| (place == waiting.len()).then_some(self.operator_election.last).flatten())
    }

    /// Whether reading has found every waiting election due from the first and the end of the run due.
    fn read_enough(&self, reading: &Reading) -> bool {
        let waiting = self.operator_election.waiting.len() as u64;
        (reading.taken_ended || reading.at >= waiting) && reading.run_ended
    }

    /// Reads `election`, the next of the chain at `reading.at`, into what reading has found: the waiting ones due
    /// from the first, and of those not cancelled the run due by `ts`, taken in turn (`due_elections_in_turn`). Once
    /// handovers to an address alone are refused, one naming another address alone is refused as it is read: a run
    /// holding it has a latest, so the handover takes the run in turn (`hand_over_due`).
    fn read_election(&self, reading: &mut Reading, election: &Election, ts: Millis, events: &mut Events) {
        let due = self.taken_effect_by(election, ts);
        let waiting = (reading.at as usize) < self.operator_election.waiting.len();
        if waiting && !reading.taken_ended {
            if due {
                reading.taken += 1;
            } else {
                reading.taken_ended = true;
            }
        }
        if !reading.run_ended && !election.cancelled {
            if due {
                reading.latest = Some(reading.at);
                // Only refused handovers take the run in turn (`hand_over_due`).
                if let Some(pair) = reading.pair.as_mut().filter(|_| self.refuses_address_only_handovers()) {
                    match election.admin_pq_key_id {
                        Some(id) => *pair = (election.admin_key, Some(id)),
                        None if election.admin_key != pair.0 => events.push(election_refused(election)),
                        None => {}
                    }
                }
            } else {
                reading.run_ended = true;
            }
        }
        reading.at += 1;
    }

    /// Hands over as `apply_due_rotation` does once the first waiting election's time has come, from what reading
    /// found: the pair the run leaves in effect once handovers to an address alone are refused, else the latest's key.
    fn hand_over_due(&mut self, reading: Reading, ts: Millis, events: &mut Events) {
        let refusing = self.refuses_address_only_handovers();
        let latest = reading.latest.and_then(|place| self.chained_election(place));
        // `due_waiting_key`: the first waiting election is due, so the key due is the latest's or the run's pair.
        let due_key = latest.and_then(|latest| {
            if refusing {
                let operator = self.operator?;
                let (address, pq_key_id) = reading.pair.expect("an operator is recorded");
                let moved = (address, pq_key_id) != (operator.address, operator.pq_key_id);
                let rotation = PendingRotation { address, effective_at: latest.effective_at, pq_key_id };
                return Some(moved.then_some(rotation));
            }
            Some((!self.names_operator(latest.admin_key, latest.admin_pq_key_id)).then_some(latest.pending_rotation()))
        });
        if refusing && due_key.is_some() {
            let (address, pq_key_id) = reading.pair.expect("an operator is recorded");
            let operator = self.operator.as_mut().expect("an election is recorded beside an operator");
            if (operator.address, operator.pq_key_id) != (address, pq_key_id) {
                (operator.address, operator.pq_key_id) = (address, pq_key_id);
                self.operator_bounds.rotations += 1;
            }
            return;
        }
        let rotation = match due_key {
            Some(due) => due,
            None => self.pending_rotation_due(ts),
        };
        if let Some(rotation) = rotation {
            self.rotate_to(rotation, refusing, events);
        }
    }

    /// Whether a walk of the elections due under way can go on here, before a command stamped `ts`: the first waiting
    /// election's time has come; reading, no further than the chain and the last's place, with every waiting one read
    /// taken until one was not, the latest one read that is due and not cancelled, and the operator's pair or, once
    /// handovers to an address alone are refused, one naming an ML-DSA-65 key id; seating, no lower place than none
    /// and no more taken than wait; dropping, no more than wait.
    pub(crate) fn admits_due_elections(&self, walk: &DueElections, ts: Millis) -> bool {
        let waiting = self.operator_election.waiting.len() as u64;
        let chain = waiting + u64::from(self.operator_election.last.is_some());
        let first_due = self.operator_election.waiting.first().is_some_and(|first| self.taken_effect_by(first, ts));
        match walk {
            DueElections::Read(reading) => {
                first_due
                    && reading.at <= chain
                    && if reading.taken_ended {
                        reading.taken < reading.at.min(waiting)
                    } else {
                        reading.taken == reading.at.min(waiting)
                    }
                    && reading.latest.is_none_or(|latest| {
                        latest < reading.at
                            && self
                                .chained_election(latest)
                                .is_some_and(|election| !election.cancelled && self.taken_effect_by(&election, ts))
                    })
                    && match (reading.pair, self.operator) {
                        // The pair moves only to an election's that names an ML-DSA-65 key id, once handovers to an
                        // address alone are refused, which needs the operator's id recorded.
                        (Some(pair), Some(_)) if self.refuses_address_only_handovers() => pair.1.is_some(),
                        (Some(pair), Some(operator)) => pair == (operator.address, operator.pq_key_id),
                        (None, None) => true,
                        _ => false,
                    }
            }
            DueElections::Seat { at, taken } => first_due && at <= taken && *taken <= waiting,
            DueElections::Drop { left } => *left <= waiting,
        }
    }
}
