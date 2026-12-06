//! The operator key's rotation, from `V35`: a signed `RotateOperator` takes effect seven days after
//! it is logged, and from then the old key signs nothing, and the new one signs under the chain and
//! vault the log's `Operator` records. From `V108` a rotation names the pair, the new key's address and its
//! ML-DSA-65 key's id, and the pending rotation carries both.

use crate::eip712::B256;
use crate::engine::Engine;
use crate::operator_bounds::{NOTICE_MS, PendingRotation};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, Millis};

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
            return Err("an operator rotation names an ML-DSA-65 key id once the operator's is recorded".into());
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

    /// Records the id of the operator's ML-DSA-65 key: from then every admin command needs an ML-DSA-65
    /// signature under it beside the ECDSA one (`Operator::check`), and only a pair moves the key.
    /// Error cases:
    /// - no operator is recorded, or its ML-DSA-65 key id already is
    /// - a zero id
    pub(crate) fn set_operator_pq_key(&mut self, pq_key_id: B256) -> Result<(), String> {
        let operator = self.operator.as_mut().ok_or("no operator is recorded")?;
        if operator.pq_key_id.is_some() {
            return Err("the operator's ML-DSA-65 key id is already recorded".into());
        }
        if pq_key_id == B256::ZERO {
            return Err("an ML-DSA-65 key id is nonzero".into());
        }
        operator.pq_key_id = Some(pq_key_id);
        Ok(())
    }

    /// Hands the operator's role to the pending rotation's address once it is due (see
    /// `Engine::due_rotation`), before the command stamped `ts` is authorised, so the old key signs
    /// nothing from then. From `V88` the waiting elections whose time has come are then seated, and
    /// the next one's handover left pending (`Engine::advance_waiting_elections`).
    pub(crate) fn apply_due_rotation(&mut self, ts: Millis) {
        if let Some(rotation) = self.due_rotation(ts) {
            // A rotation is recorded only beside a recorded operator, which is never removed.
            self.operator.as_mut().expect("a rotation needs a recorded operator").address = rotation.address;
            self.operator_bounds.rotation = None;
            self.operator_bounds.rotations += 1;
        }
        self.advance_waiting_elections(ts);
    }
}
