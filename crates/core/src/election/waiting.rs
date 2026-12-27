//! From `V88`, the elections waiting behind the last: each takes effect in turn at its own time, as the
//! registry seated it on chain before it elected the next, and the pending handover is always the first
//! one's. A command after several of their times takes the latest one's key at once, before any turn
//! hands over, as a single pending rotation would. Once the operator's ML-DSA-65 key id is recorded (`V108`), they
//! are taken in turn instead, each naming another address alone refused and each naming a pair (`V111`) handing
//! over, so a command after several of their times takes the last pair that one of them hands over.

use crate::auth::Operator;
use crate::eip712::B256;
use crate::election::{Election, SeatedCandidate};
use crate::engine::Engine;
use crate::event::Event;
use crate::merkle::Relaid;
use crate::operator_bounds::{PendingRotation, election_refused};
use crate::types::{AccountId, Millis};

impl Engine {
    /// The key due before a command stamped `ts` once the first waiting election's time has come: the
    /// latest election in turn, the last included, whose time has come by `ts` and whose registry time
    /// the staking mirror's finalised frontier has reached, or `Some(None)` when that key is the one in
    /// effect. `None` while no waiting election's time has come, so `due_rotation` reads the pending
    /// rotation as before `V88`. Once the operator's ML-DSA-65 key id is recorded, the pair those elections
    /// leave in effect taken in turn (`due_elections_in_turn`), at the latest one's time.
    pub(crate) fn due_waiting_key(&self, ts: Millis) -> Option<Option<PendingRotation>> {
        let due = |election: &&Election| self.taken_effect_by(election, ts);
        self.operator_election.waiting.first().filter(due)?;
        let elections = self.operator_election.waiting.iter().chain(self.operator_election.last.iter());
        let latest = elections.filter(|election| !election.cancelled).take_while(due).last()?;
        if self.refuses_address_only_handovers() {
            let operator = self.operator?;
            let (left, _) = self.due_elections_in_turn(ts);
            let moved = (left.address, left.pq_key_id) != (operator.address, operator.pq_key_id);
            let rotation =
                PendingRotation { address: left.address, effective_at: latest.effective_at, pq_key_id: left.pq_key_id };
            return Some(moved.then_some(rotation));
        }
        Some((!self.names_operator(latest.admin_key, latest.admin_pq_key_id)).then_some(latest.pending_rotation()))
    }

    /// Seats each waiting election whose time has come by `ts`, in turn, once `apply_due_rotation` has
    /// moved the key (`due_waiting_key`), and leaves the next one's handover pending: the next waiting
    /// election's, else the last's, unless its key is the one in effect.
    pub(crate) fn advance_waiting_elections(&mut self, ts: Millis) {
        let waiting = &self.operator_election.waiting;
        let taken = waiting.iter().take_while(|election| self.taken_effect_by(election, ts)).count();
        if taken == 0 {
            return;
        }
        // From `V108`, once the operator's ML-DSA-65 key id is recorded, an election naming another address alone was
        // refused when its time came (`due_elections_in_turn`): its candidate takes no seat, and it is not handed over
        // to again.
        let refused = |election: &Election| self.refuses_handover_to(election.admin_key, election.admin_pq_key_id);
        let seated = waiting[..taken].iter().rev().find(|election| !refused(election)).copied();
        if let Some(seated) = seated {
            self.operator_election.seated =
                Some(SeatedCandidate { candidate: seated.candidate, admin_key: seated.admin_key });
        }
        let left = self.operator_election.waiting.split_off(taken);
        for election in std::mem::replace(&mut self.operator_election.waiting, left) {
            self.record_relaid(Relaid::Election(election.epoch));
        }
        self.leave_next_handover(ts);
    }

    /// Leaves the next election's handover pending once those taken by `ts` have left: the next waiting election's,
    /// else the last's, unless it is cancelled, its key is the one in effect or, its time come, its handover refused.
    pub(super) fn leave_next_handover(&mut self, ts: Millis) {
        let next = self.operator_election.waiting.first().copied().or(self.operator_election.last);
        let refused = |next: &Election| {
            self.refuses_handover_to(next.admin_key, next.admin_pq_key_id) && self.taken_effect_by(next, ts)
        };
        self.operator_bounds.rotation = next
            .filter(|next| {
                !next.cancelled && !self.names_operator(next.admin_key, next.admin_pq_key_id) && !refused(next)
            })
            .map(|next| next.pending_rotation());
    }

    /// The elections whose time has come by `ts`, the waiting ones and the last behind them, taken in turn once the
    /// operator's ML-DSA-65 key id is recorded: the pair they leave in effect, and the refusals of those that name
    /// another address than the pair in effect at their time and no ML-DSA-65 key id, which hand nothing over. One
    /// naming a pair (`V111`) hands it over.
    pub(crate) fn due_elections_in_turn(&self, ts: Millis) -> (Operator, Vec<Event>) {
        let mut operator = self.operator.expect("an election is recorded beside an operator");
        let elections = self.operator_election.waiting.iter().chain(self.operator_election.last.iter());
        let due =
            elections.filter(|election| !election.cancelled).take_while(|election| self.taken_effect_by(election, ts));
        let mut refusals = Vec::new();
        for election in due {
            match election.admin_pq_key_id {
                Some(id) => (operator.address, operator.pq_key_id) = (election.admin_key, Some(id)),
                None if election.admin_key != operator.address => refusals.push(election_refused(election)),
                None => {}
            }
        }
        (operator, refusals)
    }

    /// Whether an election governs the operator key: one handing it over, as the pending rotation is
    /// its, or, not cancelled, one whose key is the one in effect. From `V88` a waiting election
    /// counts as the last does.
    pub fn election_governs_key(&self) -> bool {
        let elections = self.operator_election.waiting.iter().chain(self.operator_election.last.iter());
        self.operator_bounds.rotation.is_some_and(|rotation| self.is_elected(rotation))
            || elections
                .filter(|election| !election.cancelled)
                .any(|election| self.names_operator(election.admin_key, election.admin_pq_key_id))
    }

    /// The keys of the elections still to take effect while any waits (`V88`): each waiting election's and
    /// the last's behind them, not cancelled. None while none waits, as the pending rotation then names the
    /// next key.
    pub fn awaited_election_keys(&self) -> impl Iterator<Item = AccountId> + '_ {
        self.awaited_election_pairs().map(|(admin_key, _)| admin_key)
    }

    /// `awaited_election_keys`, each with the ML-DSA-65 key id its election names beside it from `V111`.
    pub fn awaited_election_pairs(&self) -> impl Iterator<Item = (AccountId, Option<B256>)> + '_ {
        let waiting = &self.operator_election.waiting;
        let behind = self.operator_election.last.filter(|_| !waiting.is_empty());
        let awaited = waiting.iter().copied().chain(behind).filter(|election| !election.cancelled);
        awaited.map(|election| (election.admin_key, election.admin_pq_key_id))
    }

    /// Queues `election` behind the waiting ones, for the state root too.
    pub(super) fn queue_waiting(&mut self, election: Election) {
        self.record_relaid(Relaid::Election(election.epoch));
        self.operator_election.waiting.push(election);
    }

    /// Takes the last waiting election, for the state root too.
    pub(super) fn pop_waiting(&mut self) -> Option<Election> {
        let waited = self.operator_election.waiting.pop()?;
        self.record_relaid(Relaid::Election(waited.epoch));
        Some(waited)
    }

    /// Drops every waiting election, for the state root too.
    pub(super) fn drop_waiting(&mut self) {
        for election in std::mem::take(&mut self.operator_election.waiting) {
            self.record_relaid(Relaid::Election(election.epoch));
        }
    }

    /// Whether `election`'s time has come by `ts` and the staking mirror's finalised frontier has
    /// reached its registry time, as `due_rotation` requires of an elected key.
    pub(super) fn taken_effect_by(&self, election: &Election, ts: Millis) -> bool {
        election.effective_at <= ts && self.finalised_chain_time() >= Some(election.registry_effective_at)
    }
}
