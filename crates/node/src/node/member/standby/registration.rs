//! The registration file: the vouched `registerStandby` call the candidate sends from its own account, which carries
//! the standby key's ML-DSA-65 public key and stores its blob in the key store the vault's verifier reads.

use alloy::primitives::{Address, B256, Bytes};
use alloy::sol_types::SolCall;
use anyhow::Context;
use engine_core::types::AccountId;
use serde::Serialize;
use tracing::info;

use crate::liveness::chain::registerStandbyCall;
use crate::node::member::standby::Standby;
use crate::standby_key::vouch::StandbyRegistration;

/// The registration file the candidate sends from.
pub(super) const REGISTRATION: &str = "standby-registration.json";

/// The registration as the file carries it.
#[derive(Serialize)]
struct Written<'a> {
    candidate: AccountId,
    schedule: Address,
    key: AccountId,
    /// The PQ key id of the standby key's ML-DSA-65 key, whose public key the call carries.
    pq_key_id: B256,
    nonce: u64,
    expiry: u64,
    voucher: AccountId,
    vouch: &'a engine_core::eip712::Signature,
    /// `registerStandby(key, pqPublicKey, codeHashes, nonce, expiry, vouch, pqVouch)`, to send from the candidate's
    /// account with gas for the key's blob, about 19.3M for a key the store does not hold.
    calldata: Bytes,
}

impl Standby {
    /// Writes `registration` and its call to the registration file.
    /// Error cases:
    /// - the file cannot be written
    pub(super) fn write(&self, registration: &StandbyRegistration) -> anyhow::Result<()> {
        let written = Written {
            candidate: self.candidate,
            schedule: self.domain.schedule,
            key: registration.key,
            pq_key_id: B256::from(registration.pq_public_key.key_id()),
            nonce: registration.nonce,
            expiry: registration.expiry,
            voucher: registration.voucher.address,
            vouch: &registration.vouch,
            calldata: calldata(registration),
        };
        let bytes = serde_json::to_vec_pretty(&written).context("encoding the registration")?;
        crate::tee::sealing::write_replacing(&self.dir.join(REGISTRATION), &bytes)
    }
}

/// `registration`'s `registerStandby(key, pqPublicKey, codeHashes, nonce, expiry, vouch, pqVouch)` call.
fn calldata(registration: &StandbyRegistration) -> Bytes {
    registerStandbyCall {
        key: Address::from(registration.key.0),
        pqPublicKey: Bytes::from(registration.pq_public_key.as_bytes().to_vec()),
        codeHashes: registration.code_hashes.map(B256::from),
        nonce: registration.nonce,
        expiry: registration.expiry,
        vouch: Bytes::from(registration.vouch.to_vec()),
        pqVouch: Bytes::from(registration.pq_vouch.clone()),
    }
    .abi_encode()
    .into()
}

/// Removes the registration file from `dir`, if one is there.
/// Error cases:
/// - the file is there and cannot be removed, or the directory cannot be synced
pub(super) fn remove_registration(dir: &std::path::Path) -> anyhow::Result<()> {
    match std::fs::remove_file(dir.join(REGISTRATION)) {
        Ok(()) => {
            std::fs::File::open(dir).and_then(|dir| dir.sync_all()).context("syncing the sealing directory")?;
            info!("removed the registration written for the standby key this one replaced");
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).context("removing the stale standby registration"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tee::EnclaveKey;

    /// The written call is `registerStandby(key, pqPublicKey, codeHashes, nonce, expiry, vouch, pqVouch)` for the
    /// registration: the key's ML-DSA-65 public key whole, its blob's code hashes, and both halves of the vouch.
    #[test]
    fn the_written_call_carries_the_pair_and_both_halves_of_the_vouch() {
        let key = EnclaveKey::generate();
        let registration = StandbyRegistration {
            key: AccountId(key.address()),
            pq_public_key: key.pq_public_key().clone(),
            code_hashes: engine_wire::pq_blob::code_hashes(key.pq_public_key()),
            nonce: 7,
            expiry: 1_800_000_000,
            vouch: engine_core::eip712::Signature::repeat_byte(0x1b),
            pq_vouch: vec![0x5a; engine_wire::PQ_SIGNATURE_BYTES],
            voucher: crate::tee::SignerPair { address: AccountId([0x51; 20]), pq_key_id: B256::repeat_byte(0x5b) },
        };
        let call = registerStandbyCall::abi_decode(&calldata(&registration)).unwrap();
        assert_eq!(call.key, Address::from(key.address()));
        assert_eq!(call.pqPublicKey.as_ref(), key.pq_public_key().as_bytes());
        assert_eq!(call.codeHashes, registration.code_hashes.map(B256::from));
        assert_eq!((call.nonce, call.expiry), (7, 1_800_000_000));
        assert_eq!(call.vouch.as_ref(), registration.vouch.as_slice());
        assert_eq!(call.pqVouch.as_ref(), registration.pq_vouch.as_slice());
    }
}
