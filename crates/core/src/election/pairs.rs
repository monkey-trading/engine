//! From `V111`, the registry's admin keys as pairs: an address and its ML-DSA-65 key's id, which an election, an
//! installation and a turn hand over together.

use crate::eip712::B256;
use crate::election::{Election, InstalledOperator};
use crate::engine::Engine;
use crate::operator_bounds::PendingRotation;
use crate::protocol::ProtocolVersion;
use crate::types::AccountId;

impl Election {
    /// The rotation that hands the operator's role to this election's key pair at its time.
    pub(crate) fn pending_rotation(&self) -> PendingRotation {
        PendingRotation { address: self.admin_key, effective_at: self.effective_at, pq_key_id: self.admin_pq_key_id }
    }
}

impl InstalledOperator {
    /// The rotation that hands the operator's role to this installation's key pair at its time.
    pub(crate) fn pending_rotation(&self) -> PendingRotation {
        PendingRotation { address: self.admin_key, effective_at: self.effective_at, pq_key_id: self.admin_pq_key_id }
    }
}

impl Engine {
    /// The ML-DSA-65 key id a registry mirror's `admin_pq_key_id` gives the engine: the id from `V111`, and none
    /// before it, which sets the id aside so the mirror applies as an address alone.
    pub(crate) fn mirrored_pq_key_id(&self, admin_pq_key_id: Option<B256>) -> Option<B256> {
        admin_pq_key_id.filter(|_| self.protocol_version >= ProtocolVersion::V111)
    }

    /// Whether the admin key `admin_key`, paired with `pq_key_id` when it names one, is the operator in effect: its
    /// address, and its ML-DSA-65 key id when one is named. A handover to it moves no key.
    pub(crate) fn names_operator(&self, admin_key: AccountId, pq_key_id: Option<B256>) -> bool {
        self.operator.is_some_and(|operator| {
            operator.address == admin_key && pq_key_id.is_none_or(|id| operator.pq_key_id == Some(id))
        })
    }

    /// Whether a handover to `admin_key`, paired with `pq_key_id` when it names one, is refused when it comes due:
    /// from `V108`, once the operator's ML-DSA-65 key id is recorded, one naming another address and no ML-DSA-65
    /// key id, so no handover clears the id or splits the pair. From `V111` the registry names the pair, which hands
    /// over.
    pub(crate) fn refuses_handover_to(&self, admin_key: AccountId, pq_key_id: Option<B256>) -> bool {
        self.refuses_address_only_handovers()
            && pq_key_id.is_none()
            && self.operator.is_some_and(|operator| operator.address != admin_key)
    }
}
