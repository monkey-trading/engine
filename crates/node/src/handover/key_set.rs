//! The key set's format across a handover.
//!
//! - Format 2 keys carry an ML-DSA-65 seed and a journal key. The releases from the hybrid identity to before the
//!   encryption key hand them over.
//! - Format 3 keys (`KEY_SET_FORMAT`) also carry an X-Wing seed. A release from before the encryption key cannot parse
//!   them.
//!
//! A holder states its format in its challenge. A successor from before the hybrid identity cannot read the challenge.
//! A successor that reads format 2 alone rejects format 3. Either one stops before it sends a request.
//!
//! A holder rejects a request for the keys that states another format, or none, before its stop. A successor states
//! the holder's format, 2 or 3, to a holder that stated it. It states none to a holder from before the hybrid identity,
//! which rejects a request with the field. It completes that holder's keys once, as they arrive (`received`).
//!
//! The format a request names is under its quote and standby signature, as the tag of its report data
//! (`Format::request_tag`, `Format::tail_tag`). This release's holder derives a request's report data under the format's
//! tag, so a host that strips the format from the challenge to a successor from before the hybrid identity, and names
//! it in that successor's request, fails the holder's admission before the stop.
//!
//! The seed travels only under X-Wing. A holder seals the keys to an X-Wing key alone, and the one handover a
//! successor takes under DHKEM(X25519), from a holder from before X-Wing, carries keys from before the seed. A set
//! that crossed the classical KEM carrying a seed or a journal key is refused, so no such secret is ever used after
//! a classical KEM carried it.

use anyhow::{bail, ensure};
use tracing::info;

use crate::handover::Format;
use crate::handover::kem::KEY_SET_BEFORE_ENCRYPTION;
use crate::tee::keys::KeySet;

/// The key set's format. It is 3 because format 3 keys carry the X-Wing seed as well as the ML-DSA-65 seed and the
/// journal key. Format 2 keys, which a holder from before the encryption key hands over, carry only the last two.
pub(crate) const KEY_SET_FORMAT: u32 = 3;

/// Refuses a successor's request for the keys that names a key-set format other than `KEY_SET_FORMAT`, or none, as
/// the holder must before its stop.
/// Error cases:
/// - `key_set` is not `KEY_SET_FORMAT`
pub(crate) fn ensure_requested_key_set(key_set: Option<u32>) -> anyhow::Result<()> {
    match key_set {
        Some(KEY_SET_FORMAT) => Ok(()),
        None => bail!(
            "the successor's request names no key-set format, and this holder's keys are format {KEY_SET_FORMAT}, \
             with an ML-DSA-65 seed and an X-Wing seed: a release from before the hybrid identity cannot read them, or \
             this holder's challenge, so the connection was altered after it"
        ),
        Some(other) => bail!(
            "the successor reads key-set format {other}, and this holder's keys are format {KEY_SET_FORMAT}, with an \
             ML-DSA-65 seed and an X-Wing seed"
        ),
    }
}

/// Returns the key-set format that a successor states in its request to a holder whose challenge states `held`. That
/// is the same format, which is format 2 for a holder from before the encryption key, or none for a holder from before
/// the hybrid identity.
/// Error cases:
/// - `held` is a format other than 2 or `KEY_SET_FORMAT`
pub(crate) fn requested_key_set(held: Option<u32>) -> anyhow::Result<Option<u32>> {
    match held {
        None | Some(KEY_SET_BEFORE_ENCRYPTION | KEY_SET_FORMAT) => Ok(held),
        Some(other) => {
            bail!("the predecessor hands over key-set format {other}, and this release reads format {KEY_SET_FORMAT}")
        }
    }
}

/// Returns the keys that a successor opened in `format`, ready to use and seal. Keys from a holder from before the
/// hybrid identity or the encryption key lack some secrets, and this generates a fresh ML-DSA-65 seed, journal key and
/// X-Wing seed where they carry none.
/// Error cases:
/// - they crossed the classical KEM carrying a seed or a journal key, which no holder from before X-Wing holds
pub(crate) fn received(mut keys: KeySet, format: Format) -> anyhow::Result<KeySet> {
    ensure!(
        format == Format::XWing || !keys.carries_post_quantum(),
        "keys handed over under DHKEM(X25519) carry an ML-DSA-65 seed or a journal key, which no holder from before \
         X-Wing holds: they are refused, since a classical KEM carried them"
    );
    if keys.complete_post_quantum() {
        info!(
            "the handed-over keys lacked an ML-DSA-65 key, a journal key or an X-Wing key: generated what they lacked"
        );
    }
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handover::tail::{Tip, tail_report_data, tail_report_data_in};
    use crate::handover::{OneTimeKey, open_keys, padded, request_report_data, request_report_data_in, seal_keys};
    use crate::log::CheckpointDomain;
    use engine_core::eip712::B256;
    use engine_core::types::AccountId;
    use sha2::{Digest as _, Sha256};

    /// The format a request names is under its quote as the tag of its report data: a request naming none keeps the
    /// layout a holder from before the hybrid identity derives, and one naming the format has tags of its own, which
    /// this release's holder derives.
    #[test]
    fn the_key_set_format_is_bound_as_the_tag_of_a_requests_report_data() {
        let domain = CheckpointDomain { chain_id: 31337, vault: AccountId([0x0a; 20]) };
        let (challenge, public, config, reads) = ([0x5c; 32], [7u8; 32], [0xc1; 32], "v51");
        let tip = Tip { seq: 9, link: B256::repeat_byte(1) };
        let tagged = |tag: &[u8], tip: Option<&Tip>| {
            let mut hash = Sha256::new();
            hash.update(tag);
            hash.update(domain.chain_id.to_be_bytes());
            hash.update(domain.vault.0);
            hash.update(challenge);
            hash.update(public);
            hash.update(config);
            if let Some(tip) = tip {
                hash.update(tip.seq.to_be_bytes());
                hash.update(tip.link.0);
            }
            hash.update((reads.len() as u64).to_be_bytes());
            hash.update(reads.as_bytes());
            padded(hash.finalize().into())
        };
        let (named, unnamed) = ((Format::XWing, Some(KEY_SET_FORMAT)), (Format::XWing, None));
        let before_encryption = (Format::XWing, Some(KEY_SET_BEFORE_ENCRYPTION));
        let request = |format| request_report_data_in(format, domain, &challenge, &public, &config, reads).unwrap();
        let tail = |format| tail_report_data_in(format, domain, &challenge, &public, (&config, reads), &tip).unwrap();
        assert_eq!(request(unnamed), tagged(b"engine.handover.request.v4", None));
        assert_eq!(tail(unnamed), tagged(b"engine.handover.tail-request.v1", Some(&tip)));
        assert_eq!(request(before_encryption), tagged(b"engine.handover.request.v5", None));
        assert_eq!(tail(before_encryption), tagged(b"engine.handover.tail-request.v2", Some(&tip)));
        assert_eq!(request(named), tagged(b"engine.handover.request.v6", None));
        assert_eq!(tail(named), tagged(b"engine.handover.tail-request.v3", Some(&tip)));
        assert_eq!(request_report_data(domain, &challenge, &public, &config, reads), request(named));
        assert_eq!(tail_report_data(domain, &challenge, &public, &config, reads, &tip), tail(named));
        // No tag binds another format, nor any in the classical format, so neither side derives report data for one.
        for unbound in [(Format::XWing, Some(KEY_SET_FORMAT + 1)), (Format::Classical, Some(KEY_SET_FORMAT))] {
            let refused = request_report_data_in(unbound, domain, &challenge, &public, &config, reads).unwrap_err();
            assert!(refused.to_string().contains("no report data binds key-set format"), "{refused}");
            assert!(tail_report_data_in(unbound, domain, &challenge, &public, (&config, reads), &tip).is_err());
        }
    }

    #[test]
    fn a_holder_takes_a_request_naming_its_format_alone() {
        ensure_requested_key_set(Some(KEY_SET_FORMAT)).unwrap();
        let stripped = ensure_requested_key_set(None).unwrap_err().to_string();
        assert!(stripped.contains("names no key-set format") && stripped.contains("format 3"), "{stripped}");
        // A successor from before the encryption key cannot read an X-Wing seed: it is rejected before the stop.
        let earlier = ensure_requested_key_set(Some(2)).unwrap_err().to_string();
        assert!(earlier.contains("format 2") && earlier.contains("format 3"), "{earlier}");
    }

    #[test]
    fn a_successor_names_the_holders_format_or_none_to_a_holder_from_before_it() {
        assert_eq!(requested_key_set(Some(KEY_SET_FORMAT)).unwrap(), Some(KEY_SET_FORMAT));
        assert_eq!(requested_key_set(Some(2)).unwrap(), Some(2));
        assert_eq!(requested_key_set(None).unwrap(), None);
        assert!(requested_key_set(Some(4)).unwrap_err().to_string().contains("format 4"));
    }

    #[test]
    fn the_seed_never_arrives_over_the_classical_kem() {
        let complete = KeySet::generate().unwrap();
        let earlier = complete.clone().without_post_quantum();
        // Under X-Wing, a complete set arrives as it is, and one from before the hybrid identity is completed.
        assert_eq!(received(complete.clone(), Format::XWing).unwrap(), complete);
        let completed = received(earlier.clone(), Format::XWing).unwrap();
        assert!(completed.carries_post_quantum() && completed.enclave_key().is_ok());
        // Under DHKEM(X25519), only a set from before the seed arrives, completed here; one carrying it is refused.
        let completed = received(earlier.clone(), Format::Classical).unwrap();
        assert!(completed.carries_post_quantum() && completed.enclave_key().is_ok());
        let refused = received(complete, Format::Classical).unwrap_err().to_string();
        assert!(refused.contains("DHKEM(X25519)") && refused.contains("refused"), "{refused}");
    }

    #[test]
    fn keys_from_a_holder_before_the_encryption_key_arrive_with_an_x_wing_key_made_once() {
        let complete = KeySet::generate().unwrap();
        let handed = complete.clone().without_encryption_key();
        let received = received(handed, Format::XWing).unwrap();
        let (before, after) = (complete.enclave_key().unwrap(), received.enclave_key().unwrap());
        assert_eq!((after.address(), after.pq_public_key()), (before.address(), before.pq_public_key()));
        assert_ne!(after.decryption_key().encryption_key(), before.decryption_key().encryption_key());
        // A complete set arrives as it is: the encryption key survives a handover between releases that have it.
        let arrived = received_as_is(&complete);
        assert_eq!(arrived.decryption_key().encryption_key(), before.decryption_key().encryption_key());
    }

    #[test]
    fn keys_from_before_the_hybrid_identity_open_with_an_ml_dsa_key_made_once() {
        let domain = CheckpointDomain { chain_id: 31337, vault: AccountId([0x0a; 20]) };
        let handed = KeySet::generate().unwrap().without_post_quantum();
        let (secret, public) = OneTimeKey::generate(Format::XWing);
        let request = request_report_data(domain, &[0x5c; 32], &public, &[0xc1; 32], "v51");
        let (encapped, ciphertext) = seal_keys(domain, &public, &request, &handed).unwrap();
        let opened = open_keys(domain, &secret, &request, &encapped, &ciphertext).unwrap();
        assert!(handed.enclave_key().is_err(), "the handed-over set loads no enclave key on its own");
        let key = opened.enclave_key().expect("the opened set is completed");
        // The signing key is the one handed over; only the ML-DSA key and journal key are new.
        let mut completed_here = handed.clone();
        completed_here.complete_post_quantum();
        assert_eq!(key.address(), completed_here.enclave_key().unwrap().address());
        assert_ne!(key.pq_public_key(), completed_here.enclave_key().unwrap().pq_public_key());
        // A complete set opens unchanged: the ML-DSA key of a release that has one travels as it is.
        let (encapped, ciphertext) = seal_keys(domain, &public, &request, &opened).unwrap();
        assert_eq!(open_keys(domain, &secret, &request, &encapped, &ciphertext).unwrap(), opened);
    }

    /// Returns the enclave key of `keys` once they arrive over X-Wing.
    fn received_as_is(keys: &KeySet) -> crate::tee::EnclaveKey {
        received(keys.clone(), Format::XWing).unwrap().enclave_key().unwrap()
    }
}
