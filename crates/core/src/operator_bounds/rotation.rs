//! The operator key's rotation, from `V35`: a signed `RotateOperator` takes effect seven days after
//! it is logged, and from then the old key signs nothing, and the new one signs under the chain and
//! vault the log's `Operator` records. From `V108` a rotation names the pair, the new key's address and its
//! ML-DSA-65 key's id, and the pending rotation carries both, as it does an election's or installation's pair from
//! `V111`.
//!
//! # The operator's ML-DSA-65 key id
//!
//! The log first records the operator's ML-DSA-65 key id in one of two ways. `SetOperator` may record it with the
//! operator, or the node records it later with `SetOperatorPqKey`. `SetOperatorPqKey` specifies the address that the id
//! pairs with. So that the pair cannot split, `SetOperatorPqKey` is rejected in two cases:
//!
//! - the address it specifies is not the operator in effect;
//! - a rotation is pending.
//!
//! Either command rejects a zero id. An activation to `V108` or later is rejected until the id is
//! recorded.
//!
//! Once the id is recorded, a `RotateOperator` must specify a nonzero ML-DSA-65 key id. It may keep the operator's
//! address and change only the ML-DSA-65 key, but it may not specify the pair already in effect.
//!
//! # Handovers that specify an address alone
//!
//! These rules apply in protocol version `V108` and later, once the log records the operator's ML-DSA-65 key id. A
//! handover may move the operator to another address without specifying an ML-DSA-65 key id. Such a handover is
//! rejected when it comes due. This keeps any handover from clearing the id or splitting the pair. The key in effect
//! and its id stay. The engine logs the rejection as `ElectionRefused` for an election, `InstallationRefused` for an
//! installation and `TurnRefused` for a turn (`turns/refused.rs`). Elections that come due together are each taken or
//! rejected in turn (`election/waiting.rs`).
//!
//! A rejected election seats no candidate, so the candidate seated before it keeps its seat and its time in office. A
//! turn that would be rejected ends no member's time in office (`turns/office.rs`). An installation still unseats the
//! elected candidate and ends the drawn turns when it is mirrored. The registry does the same on chain. This holds even
//! when the installation's handover is rejected later. A signed rotation is never rejected this way, because it must
//! specify a pair once the id is recorded.

use serde::{Deserialize, Serialize};

use crate::eip712::B256;
use crate::election::Election;
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::operator_bounds::NOTICE_MS;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, Millis};

/// A rotation waiting out its notice, with the pair it hands over to: from `V108` a signed rotation names the new
/// key's ML-DSA-65 key id too, and from `V111` so do elections, installations and turns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PendingRotation {
    pub address: AccountId,
    pub effective_at: Millis,
    /// From `V108`, the id of the new key's ML-DSA-65 key; left out of the encoding while absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq_key_id: Option<B256>,
}

impl Engine {
    /// Records a rotation to `address`, replacing any pending one, from seven days after now.
    /// Error cases:
    /// - before `V35`, or with no operator recorded
    /// - from `V37`, while rotation is on, when only an election moves the key
    /// - from `V37`, while an uncancelled elected handover waits to take effect, even with rotation
    ///   off: only that handover moves the key until it applies or the registry cancels it; from `V88`
    ///   also while elections wait in turn
    /// - from `V48`, while an installed handover waits to take effect, even with rotation off: only
    ///   that handover moves the key until it applies
    /// - the zero address, or the address already operating; once the operator's ML-DSA-65 key id is
    ///   recorded, the pair already operating, so the address may stay while the ML-DSA-65 key moves
    /// - once the operator's ML-DSA-65 key id is recorded, none or a zero one; before, any
    pub(crate) fn rotate_operator(&mut self, address: AccountId, pq_key_id: Option<B256>) -> Result<(), String> {
        self.require_bounds_protocol("an operator rotation")?;
        if self.rotation_by_election() {
            return Err("while rotation is on, only an election moves the operator key".into());
        }
        let operator = self.operator.ok_or("no operator is recorded")?;
        if operator.pq_key_id.is_some() {
            if pq_key_id.is_none_or(|id| id == B256::ZERO) {
                return Err("an operator rotation names the new key's nonzero ML-DSA-65 key id".into());
            }
            if address == AccountId([0; 20]) || (address, pq_key_id) == (operator.address, operator.pq_key_id) {
                return Err("an operator rotation names a nonzero address and a key pair not already operating".into());
            }
        } else if pq_key_id.is_some() {
            return Err("an operator rotation names an ML-DSA-65 key id only once the operator's is recorded".into());
        } else if address == AccountId([0; 20]) || address == operator.address {
            return Err("an operator rotation names a new, nonzero address".into());
        }
        // From `V88` elections waiting in turn hold the key's handovers too, even when the first names
        // the key in effect and so leaves none pending.
        if self.operator_bounds.rotation.is_some_and(|rotation| self.is_elected(rotation))
            || !self.operator_election.waiting.is_empty()
        {
            return Err("while an elected handover waits, only it moves the operator key".into());
        }
        if self.protocol_version >= ProtocolVersion::V48
            && self.operator_bounds.rotation.is_some_and(|rotation| self.is_installed(rotation))
        {
            return Err("while an installed handover waits, only it moves the operator key".into());
        }
        self.operator_bounds.rotation =
            Some(PendingRotation { address, effective_at: self.now + NOTICE_MS, pq_key_id });
        Ok(())
    }

    /// Records the id of the operator's ML-DSA-65 key, pairing it with `address`: from then every admin command needs
    /// an ML-DSA-65 signature under it beside the ECDSA one (`Operator::check`), and only a pair moves the key.
    /// Error cases:
    /// - no operator is recorded, or its ML-DSA-65 key id already is
    /// - `address` is not the operator in effect's, or a rotation is pending, so the pair could split
    /// - a zero id
    pub(crate) fn set_operator_pq_key(&mut self, address: AccountId, pq_key_id: B256) -> Result<(), String> {
        if self.operator_bounds.rotation.is_some() {
            return Err("an ML-DSA-65 key id is not recorded while a rotation is pending".into());
        }
        let operator = self.operator.as_mut().ok_or("no operator is recorded")?;
        if operator.pq_key_id.is_some() {
            return Err("the operator's ML-DSA-65 key id is already recorded".into());
        }
        if operator.address != address {
            return Err(format!("the ML-DSA-65 key id pairs with {address}, not the operator {}", operator.address));
        }
        if pq_key_id == B256::ZERO {
            return Err(ZERO_ID.into());
        }
        operator.pq_key_id = Some(pq_key_id);
        Ok(())
    }

    /// Whether a handover naming an admin address alone is refused when it comes due: from `V108`, once the log
    /// records the operator's ML-DSA-65 key id, so that no handover clears it or splits the pair.
    pub(crate) fn refuses_address_only_handovers(&self) -> bool {
        self.protocol_version >= ProtocolVersion::V108
            && self.operator.is_some_and(|operator| operator.pq_key_id.is_some())
    }

    /// Whether a command stamped `ts` may first refuse a handover whose time has come, as one is refused from `V108` once
    /// the operator's ML-DSA-65 key id is recorded (`refuses_address_only_handovers`): a waiting election, a pending
    /// rotation or a turn is due. The node stamps a `Tick` first then, so a refusal's event stays out of a client's reply.
    pub fn handover_refusal_may_be_due(&self, ts: Millis) -> bool {
        self.refuses_address_only_handovers() && (self.due_waiting_key(ts).is_some() || self.due_key(ts).is_some())
    }

    /// Hands the operator's role to the pending rotation's address once it is due (see
    /// `Engine::due_rotation`), before the command stamped `ts` is authorised, so the old key signs
    /// nothing from then. From `V88` the waiting elections whose time has come are then seated, and
    /// the next one's handover left pending (`Engine::advance_waiting_elections`). A rotation naming
    /// an ML-DSA-65 key id hands that over too; once the operator's id is recorded, one naming another
    /// address alone is refused (`refuse_handover`), so no handover clears the id, and the waiting elections
    /// whose time has come are taken in turn, each naming another address alone refused and each naming a pair
    /// (`V111`) handing it over (`Engine::due_elections_in_turn`).
    pub(crate) fn apply_due_rotation(&mut self, ts: Millis, events: &mut Events) {
        let refusing = self.refuses_address_only_handovers();
        if refusing && self.due_waiting_key(ts).is_some() {
            let (left, refusals) = self.due_elections_in_turn(ts);
            events.extend(refusals);
            let operator = self.operator.as_mut().expect("an election is recorded beside an operator");
            if (operator.address, operator.pq_key_id) != (left.address, left.pq_key_id) {
                (operator.address, operator.pq_key_id) = (left.address, left.pq_key_id);
                self.operator_bounds.rotations += 1;
            }
        } else if let Some(rotation) = self.due_rotation(ts) {
            self.rotate_to(rotation, refusing, events);
        }
        self.advance_waiting_elections(ts);
    }

    /// Hands the key over to `rotation`, due, or once handovers to an address alone are refused (`refusing`) refuses
    /// one naming no ML-DSA-65 key id; either way no rotation is left pending.
    pub(crate) fn rotate_to(&mut self, rotation: PendingRotation, refusing: bool, events: &mut Events) {
        if refusing && rotation.pq_key_id.is_none() {
            events.push(self.refuse_handover(rotation));
        } else {
            // A rotation is recorded only beside a recorded operator, which is never removed. Before `V108` an
            // address alone moves the key with no ML-DSA-65 key, as the pair it names.
            let operator = self.operator.as_mut().expect("a rotation needs a recorded operator");
            operator.address = rotation.address;
            operator.pq_key_id = rotation.pq_key_id;
            self.operator_bounds.rotations += 1;
        }
        self.operator_bounds.rotation = None;
    }

    /// The refusal of `rotation`, a handover to another address naming no ML-DSA-65 key id from `V108`, once the
    /// operator's is recorded: an election's, or else an installation's. A signed rotation is neither, since it names a
    /// pair once the id is recorded, and the id is not recorded while one is pending (`set_operator_pq_key`).
    fn refuse_handover(&self, rotation: PendingRotation) -> Event {
        let (reason, admin_key) = (HANDOVER_REFUSED.to_owned(), rotation.address);
        match self.election_of(rotation) {
            Some(election) => election_refused(&election),
            None => {
                let installed = self.operator_election.installed.filter(|_| self.is_installed(rotation));
                let candidate = installed.map_or(AccountId([0; 20]), |installed| installed.candidate);
                Event::InstallationRefused { candidate, admin_key, reason }
            }
        }
    }
}

/// Why a zero ML-DSA-65 key id is refused.
pub(crate) const ZERO_ID: &str = "an ML-DSA-65 key id must be nonzero";

/// Why a handover to another address naming no ML-DSA-65 key id is refused once the operator's is recorded.
const HANDOVER_REFUSED: &str = "it names an admin key with no ML-DSA-65 key id, and the operator's is recorded";

/// The refusal of `election`, which names an admin address alone, once the operator's ML-DSA-65 key id is recorded.
pub(crate) fn election_refused(election: &Election) -> Event {
    let (epoch, candidate, admin_key) = (election.epoch, election.candidate, election.admin_key);
    Event::ElectionRefused { epoch, candidate, admin_key, reason: HANDOVER_REFUSED.to_owned() }
}
