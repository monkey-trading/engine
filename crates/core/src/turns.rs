//! Daily operator turns, from `V51`.
//!
//! An operator registry that names a schedule (`contracts/src/OperatorSchedule.sol`) adopts a
//! rotation set at each election close: every eligible candidate, weighted by its delegated stake,
//! taking effect seven days plus the finality margin later, each close's set after its own notice
//! however many wait. The schedule draws each turn, whose boundary is 22:30 UTC on the turn's day of
//! the Unix epoch, from the set in effect at its draw deadline a day earlier, with a seed relayed
//! from Ethereum. The engine mirrors both from finalised events on the staking mirror, each credited
//! once under its chain reference and advancing the mirror's frontier.
//!
//! - A turn's admin key signs from its boundary when it is mirrored before it, and otherwise from its
//!   mirror: a late draw, a reassignment after its boundary, or a promotion, which the mirror reads
//!   only once it is finalised. The key moves before the command stamped at that time is
//!   authorised, so the previous turn's key signs nothing from then.
//! - A turn whose key no set mirrored at least seven days before the turn applies names is refused:
//!   credited, with the key in effect kept. A set's adoption is the log's notice of every key in it.
//!   From `V53` the notice runs from the first of the unbroken run of mirrored sets naming the member's
//!   candidate with that key, so a set mirrored late that names a member unchanged keeps its notice.
//! - `RotateOperator` stays refused while rotation is on (`operator_bounds`).
//! - The member's enclave logs `TurnTaken` when it first sequences its turn. While turns run, the
//!   operator's share counts the member's time in office from then to the end of its turn; time
//!   before a member takes its turn, or after its turn has ended, goes to stakers. From `V53` the
//!   account in office before any turn is in effect holds it only until the first turn applies.
//! - From `V71` a promotion the schedule finalises after its turn's end, which it can do in the last
//!   drawn turn while nobody has drawn the next, applies when mirrored unless a later turn is in
//!   effect, from the set that drew the turn, which stays until a later turn supersedes it; a
//!   promotion's member holds the office until the next turn applies. From `V72` the set of a refused
//!   assignment stays too (`DailyTurns::refused`), and from `V73` a set is forgotten by the block time
//!   the staking mirror has completed, so a lagging mirror keeps it until the draws from it arrive.
//!
//! A mirror that contradicts the log (before `V51` or staking, a reference already credited, a set
//! out of order or malformed) is refused as `ElectionRejected`, as an election's is, and holds the
//! watcher.

mod length;
pub use length::*;
mod office;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::eip712::B256;
use crate::emissions::TokenUnits;
use crate::engine::Engine;
use crate::event::Event;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MAX_STAMP_MS, Millis};

/// The most members a set may name: the registry's `CANDIDATE_LIMIT` and the one place beyond it the
/// operator in effect may take.
pub const MAX_SET_MEMBERS: usize = 101;

/// The mirrored schedule: the sets the engine keeps, the turns mirrored and not yet applied, the
/// assignment whose key is in effect, and whether its member has taken it. Left out of the
/// encoding while empty.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DailyTurns {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sets: BTreeMap<u32, RotationSet>,
    /// Accepted assignments whose key has yet to apply, by turn; a later assignment of a turn
    /// replaces an earlier one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub assigned: BTreeMap<u64, TurnAssignment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_effect: Option<TurnAssignment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken: Option<TakenTurn>,
    /// From `V72`, the set of each turn's first refused assignment, for each turn not before the turn
    /// in effect; the set is kept for the turn's promotion. A refusal logged before `V72` is not recorded.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub refused: BTreeMap<u64, u32>,
}

/// A rotation set the schedule adopted, as mirrored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RotationSet {
    /// The election epoch whose close adopted it.
    pub epoch: u64,
    /// When it takes effect on chain, in milliseconds.
    pub effective_at: Millis,
    /// The sequenced time it was mirrored at: the log's notice of its keys starts here, but for the
    /// members `noticed` lists.
    pub logged_at: Millis,
    pub members: Vec<SetMember>,
    /// From `V53`, for each member the set mirrored before this one named with the same key, by
    /// candidate, when the log's notice of that key began: the notice that set held for it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub noticed: BTreeMap<AccountId, Millis>,
}

/// One member of a rotation set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetMember {
    pub candidate: AccountId,
    pub admin_key: AccountId,
    /// Its delegated stake when the set was adopted, the weight it is drawn by.
    pub weight: TokenUnits,
}

/// Why the schedule named a turn's member: the day's draw, or a later reassignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnReason {
    Draw,
    /// The position before it did not take the turn in time.
    Skip,
    /// The liveness rule moved the turn from a failed member.
    Promotion,
}

/// A turn assignment the engine accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnAssignment {
    pub turn: u64,
    /// The member's position in the turn's order.
    pub position: u16,
    pub reason: TurnReason,
    /// The set it was drawn from.
    pub set: u32,
    pub candidate: AccountId,
    pub admin_key: AccountId,
    /// When its key signs from: its boundary, or its mirror when that is later.
    pub applies_at: Millis,
}

/// The assignment in effect once its member's enclave logged `TurnTaken`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TakenTurn {
    pub turn: u64,
    pub position: u16,
    /// The taking enclave's release: `keccak256` of its launch measurement and config hash.
    pub release: B256,
}

/// The schedule's finalised `RotationSetAdopted` event, as the node mirrors it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryRotationSet {
    pub set: u32,
    pub epoch: u64,
    /// When it takes effect on chain, in milliseconds.
    pub effective_at: Millis,
    /// Whether the close reached its quorum, so the snapshot replaced the set.
    pub quorum: bool,
    pub members: Vec<SetMember>,
    /// The finalised Ethereum block the event was mirrored from.
    pub block: u64,
    /// `<tx hash>:<log index>`, credited once.
    pub chain_ref: String,
}

/// The schedule's finalised `TurnAssigned` event, as the node mirrors it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryTurn {
    pub turn: u64,
    pub set: u32,
    pub position: u16,
    pub reason: TurnReason,
    pub candidate: AccountId,
    pub admin_key: AccountId,
    /// The finalised Ethereum block the event was mirrored from.
    pub block: u64,
    /// `<tx hash>:<log index>`, credited once.
    pub chain_ref: String,
}

impl DailyTurns {
    /// Whether nothing is recorded, so earlier state encodings stand.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The set in effect at `at`, as the schedule's `setAt(at)` names it: the last adopted whose time has
    /// come. A set is dropped only once a later one has taken effect, so the set in effect is kept.
    pub fn set_at(&self, at: Millis) -> Option<&RotationSet> {
        self.sets.values().rev().find(|set| set.effective_at <= at)
    }

    /// Why an assignment from `set` naming `candidate` with `admin_key` cannot apply its key at
    /// `applies_at`, if it cannot: the set is not kept, does not name them, or the log's notice of
    /// that key began less than `SET_NOTICE_MS` before, from `V53` at the first of the unbroken run of
    /// mirrored sets that named them.
    pub fn set_refusal(
        &self,
        set: u32,
        candidate: AccountId,
        admin_key: AccountId,
        applies_at: Millis,
    ) -> Option<String> {
        let notice = |recorded: &RotationSet| recorded.noticed_at(candidate) + SET_NOTICE_MS <= applies_at;
        match self.sets.get(&set) {
            None => Some(format!("set {set} is not among the sets mirrored")),
            Some(recorded) if !recorded.names(candidate, admin_key) => {
                Some(format!("set {set} does not name candidate {candidate} with key {admin_key}"))
            }
            Some(recorded) if !notice(recorded) => Some(match recorded.noticed.get(&candidate) {
                None => format!(
                    "set {set} was logged at {}, less than {SET_NOTICE} before the turn applies at {applies_at}",
                    recorded.logged_at
                ),
                Some(noticed) => format!(
                    "set {set} names the key the log has named since {noticed}, less than {SET_NOTICE} before the \
                     turn applies at {applies_at}"
                ),
            }),
            Some(_) => None,
        }
    }
}

impl RotationSet {
    /// Whether it names `candidate` with `admin_key`.
    pub(crate) fn names(&self, candidate: AccountId, admin_key: AccountId) -> bool {
        self.members.iter().any(|m| m.candidate == candidate && m.admin_key == admin_key)
    }

    /// When the log's notice of the key it names for `candidate` began.
    pub(crate) fn noticed_at(&self, candidate: AccountId) -> Millis {
        self.noticed.get(&candidate).copied().unwrap_or(self.logged_at)
    }

    /// The notice each of `members` that this set names with the same key carries from it.
    fn carried_to(&self, members: &[SetMember]) -> BTreeMap<AccountId, Millis> {
        members
            .iter()
            .filter(|m| self.names(m.candidate, m.admin_key))
            .map(|m| (m.candidate, self.noticed_at(m.candidate)))
            .collect()
    }
}

/// When `turn` starts: 22:30 UTC on its day of the Unix epoch, a turn past the last boundary with
/// shorter turns, or `None` past the latest stamp.
pub fn boundary(turn: u64) -> Option<Millis> {
    let ms = Millis::try_from(turn).ok()?.checked_mul(TURN_MS)?.checked_add(BOUNDARY_OFFSET_MS)?;
    (ms <= MAX_STAMP_MS).then_some(ms)
}

/// When `turn` ends: the next turn's boundary.
fn turn_end(turn: u64) -> Millis {
    // Accepted turns have a boundary, and a turn past it stays within `i64`.
    boundary(turn).expect("an accepted turn has a boundary") + TURN_MS
}

impl Engine {
    /// The mirrored schedule.
    pub fn daily_turns(&self) -> &DailyTurns {
        &self.daily_turns
    }

    /// Mirrors the schedule's `RotationSetAdopted` event: records the set, and forgets each set no
    /// turn that has yet to end can draw from (`still_drawable`), but from `V71` the set that drew
    /// the turn in effect, and from `V72` those of refused turns (`prune_sets`).
    pub(crate) fn adopt_rotation_set(&mut self, adoption: &RegistryRotationSet, events: &mut Vec<Event>) {
        let RegistryRotationSet { set, epoch, effective_at, ref members, block, ref chain_ref, .. } = *adoption;
        let reason = self.turns_mirror_refusal(chain_ref, block).or_else(|| {
            let zero = AccountId([0; 20]);
            let mut candidates = std::collections::BTreeSet::new();
            let mut keys = std::collections::BTreeSet::new();
            let distinct = members.iter().all(|m| candidates.insert(m.candidate) && keys.insert(m.admin_key));
            if self.daily_turns.sets.last_key_value().is_some_and(|(last, _)| set <= *last) {
                Some(format!("set {set} is not after the last mirrored"))
            } else if members.len() > MAX_SET_MEMBERS {
                Some(format!("a set names at most {MAX_SET_MEMBERS} members, not {}", members.len()))
            } else if members.iter().any(|m| m.candidate == zero || m.admin_key == zero || m.weight.0 == 0) {
                Some("a set names nonzero candidates and keys with positive weights".into())
            } else if !distinct {
                Some("a set names each candidate and key once".into())
            } else if !(0..=MAX_STAMP_MS).contains(&effective_at) {
                Some(format!("effective time {effective_at} is outside 0 to {MAX_STAMP_MS}"))
            } else {
                None
            }
        });
        if let Some(reason) = reason {
            events.push(Event::ElectionRejected { chain_ref: chain_ref.clone(), reason });
            return;
        }
        self.credit_registry_mirror(chain_ref, block);
        let noticed = self.carried_notice(members);
        let recorded = RotationSet { epoch, effective_at, logged_at: self.now, members: members.clone(), noticed };
        self.daily_turns.sets.insert(set, recorded);
        self.prune_sets();
        events.push(Event::RotationSetAdopted { set, epoch, effective_at });
    }

    /// From `V53`, the notice each of `members` keeps from the set mirrored last, which named its
    /// candidate with the same key: the notice that set held for it. That set is always kept.
    fn carried_notice(&self, members: &[SetMember]) -> BTreeMap<AccountId, Millis> {
        let previous = self.daily_turns.sets.last_key_value().map(|(_, previous)| previous);
        let Some(previous) = previous.filter(|_| self.protocol_version >= ProtocolVersion::V53) else {
            return BTreeMap::new();
        };
        previous.carried_to(members)
    }

    /// At `V53`'s activation, by an `ActivateProtocol` to `version`, carries the notice through the sets
    /// the log keeps, oldest first, as their adoptions under `V53` would have: a set mirrored late
    /// before the activation keeps the notice the kept set before it gave its unchanged members. A set
    /// the log no longer keeps carries nothing.
    pub(crate) fn carry_kept_notices(&mut self, version: ProtocolVersion) {
        if self.protocol_version >= ProtocolVersion::V53 || version < ProtocolVersion::V53 {
            return;
        }
        let kept: Vec<u32> = self.daily_turns.sets.keys().copied().collect();
        for pair in kept.windows(2) {
            let carried = self.daily_turns.sets[&pair[0]].carried_to(&self.daily_turns.sets[&pair[1]].members);
            self.daily_turns.sets.get_mut(&pair[1]).expect("a kept set").noticed = carried;
        }
    }

    /// Whether the oldest set kept may still be drawn from: a turn draws from the set in effect at its
    /// deadline, `DRAW_LEAD_MS` before its boundary, and ends a turn after its boundary, so a turn
    /// that has yet to end has its deadline less than that long ago, and the oldest set is past
    /// drawing once the set after it took effect earlier still. The newest set always is.
    fn still_drawable(&self) -> bool {
        let mut sets = self.daily_turns.sets.values();
        let (Some(_), Some(next)) = (sets.next(), sets.next()) else { return true };
        next.effective_at > self.now.saturating_sub(DRAW_LEAD_MS + TURN_MS)
    }

    /// Forgets each set no turn that has yet to end can draw from, oldest first. From `V71` it keeps
    /// the set that drew the turn in effect, whatever its age, and still forgets the others: the
    /// schedule promotes in the last drawn turn from the set that drew it, even once its turn is over,
    /// so that set stays until a later turn supersedes the turn.
    /// From `V72` it keeps the sets of the refused turns too (`DailyTurns::refused`). From `V73` it
    /// counts from the block time the staking mirror has completed, when that is earlier than the
    /// sequenced time, since every schedule event stamped before it has been mirrored, and forgets
    /// nothing before the mirror records one: a lagging mirror keeps a set until its draws arrive. A set
    /// forgotten before one of these versions activated stays forgotten, so a promotion needing it is refused.
    fn prune_sets(&mut self) {
        if self.protocol_version < ProtocolVersion::V71 {
            while !self.still_drawable() {
                self.daily_turns.sets.pop_first();
            }
            return;
        }
        let reached = if self.protocol_version >= ProtocolVersion::V73 {
            let frontier = self.staking.as_ref().and_then(|staking| staking.completed_through);
            frontier.and_then(|frontier| frontier.time)
        } else {
            Some(self.now)
        };
        let Some(reached) = reached.map(|reached| reached.min(self.now)) else { return };
        let cutoff = reached.saturating_sub(DRAW_LEAD_MS + TURN_MS);
        let in_effect = self.daily_turns.in_effect.map(|in_effect| in_effect.set);
        let kept = |set: u32| Some(set) == in_effect || self.daily_turns.refused.values().any(|kept| *kept == set);
        let ids: Vec<u32> = self.daily_turns.sets.keys().copied().collect();
        for pair in ids.windows(2) {
            if self.daily_turns.sets[&pair[1]].effective_at <= cutoff && !kept(pair[0]) {
                self.daily_turns.sets.remove(&pair[0]);
            }
        }
    }

    /// Mirrors the schedule's `TurnAssigned` event: records the assignment, whose key applies from
    /// its boundary or from now when that is later, unless its key had no `SET_NOTICE_MS` notice in a
    /// mirrored set, or its turn is over, which credits it as refused; from `V71` a promotion of an
    /// ended turn that no later turn in effect superseded is not refused for that, and from `V72` the
    /// set of a turn's first refused assignment is kept for it.
    pub(crate) fn assign_turn(&mut self, assignment: &RegistryTurn, events: &mut Vec<Event>) {
        let RegistryTurn { turn, set, position, reason, candidate, admin_key, block, ref chain_ref } = *assignment;
        let refusal = self.turns_mirror_refusal(chain_ref, block).or_else(|| {
            let zero = AccountId([0; 20]);
            if candidate == zero || admin_key == zero {
                Some("a turn names a nonzero candidate and key".into())
            } else if boundary(turn).is_none_or(|start| start > MAX_STAMP_MS - TURN_MS) {
                Some(format!("turn {turn} has no boundary within the latest stamp"))
            } else {
                None
            }
        });
        if let Some(reason) = refusal {
            events.push(Event::ElectionRejected { chain_ref: chain_ref.clone(), reason });
            return;
        }
        self.credit_registry_mirror(chain_ref, block);
        let start = boundary(turn).expect("checked above");
        let applies_at = start.max(self.now);
        if let Some(refused) = self.turn_refusal(turn, set, reason, candidate, admin_key, applies_at) {
            events.push(Event::TurnRefused { turn, position, cause: reason, candidate, admin_key, reason: refused });
            // The schedule can promote a turn no later turn in effect superseded, from the set that drew it.
            let promotable = self.daily_turns.in_effect.is_none_or(|in_effect| in_effect.turn <= turn);
            if self.protocol_version >= ProtocolVersion::V72 && promotable {
                self.daily_turns.refused.entry(turn).or_insert(set);
            }
            return;
        }
        let accepted = TurnAssignment { turn, position, reason, set, candidate, admin_key, applies_at };
        self.daily_turns.assigned.insert(turn, accepted);
        events.push(Event::TurnAssigned { turn, position, reason, candidate, admin_key, applies_at });
    }

    /// Why a credited assignment cannot apply its key at `applies_at`, if it cannot. From `V71` a
    /// promotion applies after its turn's end while no later turn is in effect: the schedule keeps the
    /// last drawn turn naming its member past its day, and finalises a promotion in it, or in the
    /// turn's last minutes, only then.
    fn turn_refusal(
        &self,
        turn: u64,
        set: u32,
        reason: TurnReason,
        candidate: AccountId,
        admin_key: AccountId,
        applies_at: Millis,
    ) -> Option<String> {
        // A turn before the one in effect has ended too: the one in effect started at its end or later.
        let promoted = self.protocol_version >= ProtocolVersion::V71
            && reason == TurnReason::Promotion
            && self.daily_turns.in_effect.is_none_or(|in_effect| in_effect.turn <= turn);
        if turn_end(turn) <= self.now && !promoted {
            Some(format!("turn {turn} ended before its assignment was mirrored"))
        } else {
            self.daily_turns.set_refusal(set, candidate, admin_key, applies_at)
        }
    }

    /// From `V51`, the latest accepted assignment whose key applies by `ts`, if it is not the one in
    /// effect already.
    pub fn due_turn(&self, ts: Millis) -> Option<TurnAssignment> {
        if self.protocol_version < ProtocolVersion::V51 {
            return None;
        }
        self.daily_turns.assigned.values().rev().find(|assignment| assignment.applies_at <= ts).copied()
    }

    /// Hands the operator's role to the due turn's key (see `due_turn`), before the command stamped
    /// `ts` is authorised, so the previous turn's key signs nothing from then. Earlier assignments
    /// it supersedes are dropped. Once the operator's ML-DSA-65 key id is recorded, a turn naming another
    /// address, which names no ML-DSA-65 key id, is refused as `TurnRefused`, as at its mirror, with the key in
    /// effect and its id kept.
    pub(crate) fn apply_due_turn(&mut self, ts: Millis, events: &mut Vec<Event>) {
        let Some(due) = self.due_turn(ts) else { return };
        // `V8` on always records an operator, and `V51` is later.
        let operator = self.operator.as_mut().expect("V51 records an operator");
        if operator.pq_key_id.is_some() && operator.address != due.admin_key {
            self.daily_turns.assigned.retain(|turn, _| *turn > due.turn);
            // The schedule can promote a turn no later turn in effect superseded, from the set that drew it.
            let promotable = self.daily_turns.in_effect.is_none_or(|in_effect| in_effect.turn <= due.turn);
            if self.protocol_version >= ProtocolVersion::V72 && promotable {
                self.daily_turns.refused.entry(due.turn).or_insert(due.set);
            }
            let reason = "it names an admin key with no ML-DSA-65 key id, and the operator's is recorded".to_owned();
            let TurnAssignment { turn, position, reason: cause, candidate, admin_key, .. } = due;
            events.push(Event::TurnRefused { turn, position, cause, candidate, admin_key, reason });
            return;
        }
        if operator.address != due.admin_key {
            operator.address = due.admin_key;
            self.operator_bounds.rotations += 1;
        }
        self.daily_turns.assigned.retain(|turn, _| *turn > due.turn);
        self.daily_turns.in_effect = Some(due);
        // A turn in effect supersedes the refused ones before it.
        self.daily_turns.refused.retain(|turn, _| *turn >= due.turn);
    }

    /// Records that this node's enclave, running `release`, took the turn in effect, `turn`.
    pub(crate) fn take_turn(&mut self, turn: u64, release: B256, events: &mut Vec<Event>) {
        let in_effect = self.daily_turns.in_effect;
        let reason = if self.protocol_version < ProtocolVersion::V51 {
            Some(format!("taking a turn needs protocol {:?}", ProtocolVersion::V51))
        } else if in_effect.is_none_or(|in_effect| in_effect.turn != turn) {
            Some(format!("turn {turn} is not the turn in effect"))
        } else if self.daily_turns.taken.is_some_and(|taken| {
            in_effect.is_some_and(|in_effect| (taken.turn, taken.position) == (turn, in_effect.position))
        }) {
            Some(format!("turn {turn} is already taken"))
        } else {
            None
        };
        if let Some(reason) = reason {
            events.push(Event::TurnTakenRejected { reason });
            return;
        }
        let in_effect = in_effect.expect("checked above");
        self.daily_turns.taken = Some(TakenTurn { turn, position: in_effect.position, release });
        events.push(Event::TurnTaken { turn, candidate: in_effect.candidate, release });
    }

    /// From `V51`, whether a mirrored turn is in effect or waits to apply: until an installation ends
    /// them, drawn turns name the operator.
    pub(crate) fn turns_run(&self) -> bool {
        self.protocol_version >= ProtocolVersion::V51
            && (self.daily_turns.in_effect.is_some() || !self.daily_turns.assigned.is_empty())
    }

    /// Drops the turns an installation supersedes: the registry names the installed operator from
    /// then, so no turn is in effect.
    pub(crate) fn end_turns(&mut self) {
        self.daily_turns.assigned.clear();
        self.daily_turns.in_effect = None;
        self.daily_turns.taken = None;
        self.daily_turns.refused.clear();
    }

    /// Why a schedule mirror under `chain_ref`, from `block`, cannot apply, if it cannot: an election's
    /// reasons, or a protocol before `V51`.
    fn turns_mirror_refusal(&self, chain_ref: &str, block: u64) -> Option<String> {
        if self.protocol_version < ProtocolVersion::V51 {
            return Some(format!("daily turns need protocol {:?}", ProtocolVersion::V51));
        }
        self.registry_mirror_refusal(chain_ref, block)
    }
}
