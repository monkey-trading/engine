//! The enclave's keys and what belongs with them: what a restart keeps and an upgrade hands to the
//! next release.
//!
//! - The signing key is the vault's signer and the attested address.
//! - The ML-DSA-65 seed derives the key whose id the attestation binds beside the address.
//! - The journal key keys the enclave's own symmetric checks.
//! - The X-Wing seed derives the encryption key that clients wrap their requests to. The attestation binds its id too.
//!
//! A release from before the hybrid identity hands over keys with none of the last three. A release from before the
//! encryption key hands over keys with no X-Wing seed. The successor generates what the keys lack once, as they
//! arrive, and seals them (`complete_post_quantum`).
//!
//! The TLS key is the
//! attested key the API serves, with the ACME account it orders certificates under, which moves with
//! it so a CAA `accounturi` can name the enclave's own account across every handover. A member's
//! standby keys hold the account of the standby TLS key, which a promotion reseals as the turn's.
//! Delivered secrets do not belong with them (`tee::secrets`): the keys move to an elected operator,
//! while its vendor accounts and provider keys are its own. Nor do certificates
//! (`tee::certificates`): each daily turn's member serves its own hostname, so a certificate stays
//! with the member it names.

use std::fmt;

use anyhow::Context;
use engine_core::types::AccountId;
use engine_wire::PqPublicKey;
use k256::ecdsa::SigningKey;
use k256::elliptic_curve::Generate;
use rcgen::KeyPair;
use serde::{Deserialize, Serialize};

use crate::tee::{EnclaveKey, random_secret};

/// Sealed keys a certificate task keeps its ACME account in: the turn's keys (`KeyStore`), or a
/// member's standby keys (`StandbyKeys`).
pub(crate) trait AccountSeal: Send + Sync {
    /// The sealed account, if any.
    fn account(&self) -> Option<AcmeAccount>;

    /// Seals `account` in place of the sealed one; on failure the seal keeps what it held.
    /// Error cases:
    /// - the seal cannot be written and synced
    fn seal_account(&self, account: Option<AcmeAccount>) -> anyhow::Result<()>;
}

/// The enclave's keys. Secrets are hex; `Debug` prints none of them.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct KeySet {
    /// The secp256k1 signing key's 32-byte secret.
    signing_key: String,
    /// The ML-DSA-65 key's 32-byte seed (FIPS 204's ξ); absent only from keys a release from before
    /// the hybrid identity handed over, until `complete_post_quantum` fills it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ml_dsa_seed: Option<String>,
    /// The journal key's 32 bytes, absent and filled as the seed is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    journal_key: Option<String>,
    /// The X-Wing key's 32-byte seed, which is its decapsulation key. It derives the encryption key that the
    /// attestation binds. Only keys that a release from before the encryption key handed over lack it, until
    /// `complete_post_quantum` fills it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    encryption_seed: Option<String>,
    /// The API's TLS key, PKCS#8 DER.
    tls_key: String,
    /// The ACME account, once registered.
    #[serde(default)]
    pub acme_account: Option<AcmeAccount>,
    /// A certificate an earlier release sealed with the keys. It is still read, so those keys open,
    /// but never served or handed over: certificates stay in each member's store.
    #[serde(default)]
    pub certificate: Option<SealedCertificate>,
    /// The final checkpoint of the release that handed these keys over, which this release's log
    /// must contain before it serves.
    #[serde(default)]
    pub predecessor_head: Option<Head>,
    /// That checkpoint once this release's first start found its log ending there: it anchors the log's tail at each
    /// start (`node::keys::handed_anchor`) until a checkpoint of this release's own follows it, so a restart before
    /// this release's first MAC still recovers the log it took.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handed_checkpoint: Option<Head>,
    /// Every log segment past the successor's tip the handover carries, newest last, with the
    /// listings the predecessor sealed them under: inside the ciphertext, they bind the raw
    /// segment frames that follow the keys.
    #[serde(default)]
    pub handover_tails: Vec<crate::log::SegmentInfo>,
    /// The entries past a following successor's tip a tail handover carries in place of whole
    /// segments: inside the ciphertext, the listing binds the raw frames that follow the keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handover_tail: Option<crate::handover::tail::TailListing>,
    /// The head of the log the last check verified (`log_check`), which a restart restores
    /// and an approved upgrade carries to the next release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_check: Option<crate::log_check::VerifiedHead>,
    /// The releases that handed these keys on past that head while the gate applied (`log_check`):
    /// none counts as a check of a range it may have sequenced.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holders: Vec<crate::log_check::Holder>,
    /// The end of the copy a promoted member verified before its first write, sealed with the keys it resealed: a
    /// restart's walk takes the log through it as through a journal MAC of its own (`frontier::Anchors::ends`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promotion_end: Option<SealedEnd>,
    /// The outgoing signer's identity as the promoted member confirmed it from outside the copy, sealed with the end:
    /// a restart holds the outgoing signer's `signer` entries and seals in the copy to it, as the promotion did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promotion_outgoing: Option<SealedIdentity>,
    /// The followed operator's ML-DSA-65 key a member's follower checked, sealed with its standby keys: a restart, as
    /// during the operator's outage, holds it again (`operator_key::restore`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_operator_key: Option<SealedOperatorKey>,
}

/// An ACME account and the directory it is registered with.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AcmeAccount {
    pub directory_url: String,
    /// The ACME client's credentials, which carry the account key.
    pub credentials: serde_json::Value,
}

/// A certificate chain and the ACME directory that issued it, as earlier releases sealed it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SealedCertificate {
    pub directory_url: String,
    /// DER, hex, leaf first.
    pub chain: Vec<String>,
}

/// An end of a log: its last entry's offset, the command seal chain's link after it, and the digest of the lines since
/// the last `mac` line or the start of its segment through it (`log::journal::lines`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SealedEnd {
    pub seq: u64,
    pub index: u32,
    pub link: alloy::primitives::B256,
    pub lines: alloy::primitives::B256,
}

impl SealedEnd {
    /// Its last entry's offset.
    pub(crate) fn offset(&self) -> crate::log::Offset {
        crate::log::Offset { seq: self.seq, index: self.index }
    }
}

/// A signer's identity as a promotion confirmed it: its address and ML-DSA-65 public key in standard base64.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SealedIdentity {
    pub signer: AccountId,
    pub pq_public_key: String,
}

/// An operator's ML-DSA-65 key a member's follower checked, in standard base64, with the vault's signer and signer
/// epoch it was checked under.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SealedOperatorKey {
    pub enclave: AccountId,
    pub epoch: u64,
    pub pq_public_key: String,
}

/// A checkpoint: the last command of a log and the state root after it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Head {
    pub seq: u64,
    /// 0x-prefixed keccak-256 state root, as the log writes it.
    pub root: String,
}

impl fmt::Debug for KeySet {
    /// What the set holds, without its secrets.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeySet")
            .field("acme_account", &self.acme_account.as_ref().map(|account| &account.directory_url))
            .field("certificate", &self.certificate.as_ref().map(|certificate| &certificate.directory_url))
            .field("predecessor_head", &self.predecessor_head)
            .field("handed_checkpoint", &self.handed_checkpoint)
            .field("log_check", &self.log_check)
            .field("holders", &self.holders)
            .field("promotion_end", &self.promotion_end)
            .field("promotion_outgoing", &self.promotion_outgoing)
            .field("held_operator_key", &self.held_operator_key)
            .finish_non_exhaustive()
    }
}

impl KeySet {
    /// Returns a fresh signing key, ML-DSA-65 seed, journal key, X-Wing seed and TLS key from the enclave's RNG, with
    /// no account or certificate yet.
    /// Error cases:
    /// - the TLS key cannot be generated
    pub fn generate() -> anyhow::Result<Self> {
        let tls = KeyPair::generate().context("generating the TLS key")?;
        Ok(Self {
            signing_key: hex::encode(SigningKey::generate().to_bytes()),
            ml_dsa_seed: Some(hex::encode(random_secret())),
            journal_key: Some(hex::encode(random_secret())),
            encryption_seed: Some(hex::encode(random_secret())),
            tls_key: hex::encode(tls.serialize_der()),
            acme_account: None,
            certificate: None,
            predecessor_head: None,
            handed_checkpoint: None,
            handover_tails: Vec::new(),
            handover_tail: None,
            log_check: None,
            holders: Vec::new(),
            promotion_end: None,
            promotion_outgoing: None,
            held_operator_key: None,
        })
    }

    /// Returns a set holding `key`'s signing key, the published development identity's ML-DSA seed, journal key and
    /// X-Wing seed (which `EnclaveKey::test_key` and `from_secret` hold too), and a fresh TLS key: tests that replay a
    /// log the shared test key sealed a checkpoint under seal it, so a node's sealed keys open as that key.
    /// Error cases:
    /// - the TLS key cannot be generated
    #[cfg(test)]
    pub(crate) fn for_key(key: &EnclaveKey) -> anyhow::Result<Self> {
        let mut set = Self::generate()?;
        set.signing_key = hex::encode(key.key.to_bytes());
        (set.ml_dsa_seed, set.journal_key) = (Some(hex::encode([0x43; 32])), Some(hex::encode([0x43; 32])));
        set.encryption_seed = Some(hex::encode([0x43; 32]));
        Ok(set)
    }

    /// Returns this set as a release from before the hybrid identity seals and hands it over: without the ML-DSA-65
    /// seed, the journal key or the X-Wing seed.
    #[cfg(test)]
    pub(crate) fn without_post_quantum(self) -> Self {
        Self { ml_dsa_seed: None, journal_key: None, encryption_seed: None, ..self }
    }

    /// Returns this set as a release from before the encryption key seals and hands it over: without the X-Wing seed.
    #[cfg(test)]
    pub(crate) fn without_encryption_key(self) -> Self {
        Self { encryption_seed: None, ..self }
    }

    /// Returns whether the set carries the ML-DSA-65 seed, the journal key or the X-Wing seed.
    pub(crate) fn carries_post_quantum(&self) -> bool {
        self.ml_dsa_seed.is_some() || self.journal_key.is_some() || self.encryption_seed.is_some()
    }

    /// Fills in the ML-DSA-65 seed, the journal key and the X-Wing seed from the enclave's RNG where the set lacks
    /// them. Returns whether it filled any. Keys that a release from before the hybrid identity or the encryption key
    /// hands over lack some of them. Run it once on keys as they arrive, before they are used or sealed. Sealed keys
    /// keep what it filled, and the start rejects sealed keys without them.
    pub(crate) fn complete_post_quantum(&mut self) -> bool {
        let filled = self.ml_dsa_seed.is_none() || self.journal_key.is_none() || self.encryption_seed.is_none();
        self.ml_dsa_seed.get_or_insert_with(|| hex::encode(random_secret()));
        self.journal_key.get_or_insert_with(|| hex::encode(random_secret()));
        self.encryption_seed.get_or_insert_with(|| hex::encode(random_secret()));
        filled
    }

    /// Returns the signing key, the ML-DSA-65 key, the journal key and the X-Wing key.
    /// Error cases:
    /// - a secret is not 32 bytes of hex, or the signing secret is not a valid secp256k1 scalar
    /// - the set carries no ML-DSA seed, journal key or X-Wing seed: keys a release from before the hybrid identity
    ///   or the encryption key handed over that were not completed
    pub fn enclave_key(&self) -> anyhow::Result<EnclaveKey> {
        let missing = "the keys carry no ML-DSA-65 seed, journal key or X-Wing seed: a release from before the \
                       hybrid identity or the encryption key handed them over, and they were not completed";
        let ml_dsa_seed = self.ml_dsa_seed.as_deref().context(missing)?;
        let journal_key = self.journal_key.as_deref().context(missing)?;
        let encryption_seed = self.encryption_seed.as_deref().context(missing)?;
        EnclaveKey::from_secrets(
            &secret(&self.signing_key, "signing key")?,
            &secret(ml_dsa_seed, "ML-DSA-65 seed")?,
            secret(journal_key, "journal key")?,
            &secret(encryption_seed, "X-Wing seed")?,
        )
    }

    /// The TLS key.
    /// Error cases:
    /// - the key is not hex PKCS#8 DER of a key the TLS stack supports
    pub fn tls_key(&self) -> anyhow::Result<KeyPair> {
        let der = hex::decode(&self.tls_key).context("the sealed TLS key is not hex")?;
        KeyPair::try_from(der).context("the sealed TLS key does not load")
    }

    /// Records `chain` as an earlier release sealed its certificate with the keys, for tests.
    #[cfg(test)]
    pub(crate) fn set_certificate(&mut self, directory_url: &str, chain: &[rustls::pki_types::CertificateDer<'_>]) {
        let chain = chain.iter().map(hex::encode).collect();
        self.certificate = Some(SealedCertificate { directory_url: directory_url.to_owned(), chain });
    }
}

impl SealedIdentity {
    /// `signer`'s identity, with its ML-DSA-65 key `key`.
    pub(crate) fn of(signer: AccountId, key: &PqPublicKey) -> Self {
        Self { signer, pq_public_key: key.to_base64() }
    }

    /// The ML-DSA-65 key the identity names.
    /// Error cases:
    /// - the key is not 1,952 bytes of standard base64
    pub(crate) fn key(&self) -> anyhow::Result<PqPublicKey> {
        let key = PqPublicKey::from_base64(&self.pq_public_key);
        key.with_context(|| format!("the sealed ML-DSA-65 key of {}", self.signer))
    }
}

/// The 32-byte secret `text` holds in hex, named `what` in a refusal.
/// Error cases:
/// - `text` is not hex of 32 bytes
fn secret(text: &str, what: &str) -> anyhow::Result<[u8; 32]> {
    hex::decode(text)
        .with_context(|| format!("the sealed {what} is not hex"))?
        .try_into()
        .map_err(|_| anyhow::anyhow!("the sealed {what} is not 32 bytes"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::PublicKeyData;
    use rustls::pki_types::CertificateDer;

    #[test]
    fn a_set_round_trips_its_keys_and_prints_no_secret() {
        let mut keys = KeySet::generate().unwrap();
        keys.set_certificate("https://ca.test/dir", &[CertificateDer::from(vec![1, 2, 3])]);
        keys.predecessor_head = Some(Head { seq: 7, root: format!("0x{}", "ab".repeat(32)) });
        let restored: KeySet = serde_json::from_slice(&serde_json::to_vec(&keys).unwrap()).unwrap();
        assert_eq!(restored, keys);
        assert_eq!(restored.enclave_key().unwrap().address(), keys.enclave_key().unwrap().address());
        assert_eq!(
            restored.tls_key().unwrap().subject_public_key_info(),
            keys.tls_key().unwrap().subject_public_key_info()
        );

        let restored_key = restored.enclave_key().unwrap();
        assert_eq!(restored_key.pq_public_key(), keys.enclave_key().unwrap().pq_public_key());
        assert_eq!(
            restored_key.decryption_key().encryption_key(),
            keys.enclave_key().unwrap().decryption_key().encryption_key()
        );
        assert_eq!(restored_key.marks_key(), keys.enclave_key().unwrap().marks_key());

        let printed = format!("{keys:?}");
        let secrets = [
            &keys.signing_key,
            &keys.tls_key,
            keys.ml_dsa_seed.as_ref().unwrap(),
            keys.journal_key.as_ref().unwrap(),
            keys.encryption_seed.as_ref().unwrap(),
        ];
        assert!(secrets.iter().all(|secret| !printed.contains(*secret)), "{printed}");
    }

    #[test]
    fn keys_from_before_the_hybrid_identity_are_completed_once_and_kept() {
        let mut handed = serde_json::to_value(KeySet::generate().unwrap()).unwrap();
        let fields = handed.as_object_mut().unwrap();
        fields.remove("ml_dsa_seed");
        fields.remove("journal_key");
        fields.remove("encryption_seed");
        let mut keys: KeySet = serde_json::from_value(handed).expect("a set from before the hybrid identity parses");
        let refusal = keys.enclave_key().err().expect("an incomplete set loads no enclave key");
        assert!(refusal.to_string().contains("no ML-DSA-65 seed"), "{refusal:#}");

        assert!(keys.complete_post_quantum());
        let completed = keys.enclave_key().unwrap();
        // A second completion, as a restart's, changes nothing: the identity is kept.
        let sealed = keys.clone();
        assert!(!keys.complete_post_quantum());
        assert_eq!(keys, sealed);
        let reopened: KeySet = serde_json::from_slice(&serde_json::to_vec(&keys).unwrap()).unwrap();
        assert_eq!(reopened.enclave_key().unwrap().pq_public_key(), completed.pq_public_key());
        assert_eq!(reopened.enclave_key().unwrap().marks_key(), completed.marks_key());
        let encryption_key = |key: &EnclaveKey| key.decryption_key().encryption_key().clone();
        assert_eq!(encryption_key(&reopened.enclave_key().unwrap()), encryption_key(&completed));
    }

    #[test]
    fn keys_from_before_the_encryption_key_gain_one_and_keep_their_identity() {
        let complete = KeySet::generate().unwrap();
        let handed = complete.clone().without_encryption_key();
        assert!(handed.carries_post_quantum(), "the ML-DSA seed and journal key still count");
        let refusal = handed.enclave_key().err().expect("a set without an X-Wing seed loads no enclave key");
        assert!(refusal.to_string().contains("X-Wing seed"), "{refusal:#}");
        let mut keys = handed.clone();
        assert!(keys.complete_post_quantum());
        let (before, after) = (complete.enclave_key().unwrap(), keys.enclave_key().unwrap());
        // The signing and ML-DSA keys are the ones handed over; only the encryption key is new.
        assert_eq!((after.address(), after.pq_public_key()), (before.address(), before.pq_public_key()));
        assert_ne!(after.decryption_key().encryption_key(), before.decryption_key().encryption_key());
        assert_eq!(keys.journal_key, complete.journal_key);
    }

    #[test]
    fn a_verified_head_round_trips_and_a_set_without_one_encodes_as_before() {
        let mut keys = KeySet::generate().unwrap();
        let encoded: serde_json::Value = serde_json::to_value(&keys).unwrap();
        assert!(encoded.get("log_check").is_none(), "a set with no verified head names one: {encoded}");
        let seq = 7;
        let (link, root) = (alloy::primitives::B256::repeat_byte(1), alloy::primitives::B256::repeat_byte(2));
        keys.log_check = Some(crate::log_check::VerifiedHead { seq, link, root });
        let restored: KeySet = serde_json::from_slice(&serde_json::to_vec(&keys).unwrap()).unwrap();
        assert_eq!(restored.log_check, keys.log_check);
        // So does a promotion's end.
        assert!(encoded.get("promotion_end").is_none(), "a set with no promotion end names one: {encoded}");
        keys.promotion_end = Some(SealedEnd { seq, index: 2, link, lines: link });
        let restored: KeySet = serde_json::from_slice(&serde_json::to_vec(&keys).unwrap()).unwrap();
        assert_eq!(restored.promotion_end, keys.promotion_end);
        // And the outgoing signer's identity, with its ML-DSA-65 key.
        assert!(encoded.get("promotion_outgoing").is_none(), "a set with no outgoing identity names one: {encoded}");
        let outgoing = EnclaveKey::test_key();
        let (signer, key) = (AccountId(outgoing.address()), outgoing.pq_public_key());
        let identity = SealedIdentity::of(signer, key);
        keys.promotion_outgoing = Some(identity.clone());
        let restored: KeySet = serde_json::from_slice(&serde_json::to_vec(&keys).unwrap()).unwrap();
        assert_eq!(restored.promotion_outgoing, Some(identity));
        assert_eq!(&restored_key(&keys), key);
        // An outgoing identity that names no ML-DSA key is none a promotion seals: a set holding one does not open.
        let mut keyless = serde_json::to_value(&keys).unwrap();
        keyless["promotion_outgoing"]["pq_public_key"] = serde_json::Value::Null;
        assert!(
            serde_json::from_value::<KeySet>(keyless).is_err(),
            "a set whose outgoing identity names no key opened"
        );
        // And the operator key a member's follower checked.
        assert!(encoded.get("held_operator_key").is_none(), "a set with no checked key names one: {encoded}");
        let checked = SealedOperatorKey { enclave: signer, epoch: 3, pq_public_key: key.to_base64() };
        keys.held_operator_key = Some(checked.clone());
        let restored: KeySet = serde_json::from_slice(&serde_json::to_vec(&keys).unwrap()).unwrap();
        assert_eq!(restored.held_operator_key, Some(checked));
    }

    /// The ML-DSA-65 key the outgoing identity sealed with `keys` names, once they are sealed and opened again.
    fn restored_key(keys: &KeySet) -> PqPublicKey {
        let restored: KeySet = serde_json::from_slice(&serde_json::to_vec(keys).unwrap()).unwrap();
        restored.promotion_outgoing.expect("an outgoing identity").key().unwrap()
    }

    #[test]
    fn two_generated_sets_share_no_key() {
        let (a, b) = (KeySet::generate().unwrap(), KeySet::generate().unwrap());
        assert_ne!(a.enclave_key().unwrap().address(), b.enclave_key().unwrap().address());
        assert_ne!(a.enclave_key().unwrap().pq_public_key(), b.enclave_key().unwrap().pq_public_key());
        assert_ne!(a.journal_key, b.journal_key);
        assert_ne!(a.encryption_seed, b.encryption_seed);
        assert_ne!(a.tls_key, b.tls_key);
    }

    #[test]
    fn a_damaged_set_refuses_to_load_its_keys() {
        let keys = KeySet::generate().unwrap();
        for (what, change) in [
            ("short signing key", Box::new(|k: &mut KeySet| k.signing_key.truncate(62)) as Box<dyn Fn(&mut KeySet)>),
            ("zero signing key", Box::new(|k: &mut KeySet| k.signing_key = "00".repeat(32))),
            ("non-hex TLS key", Box::new(|k: &mut KeySet| k.tls_key = "zz".into())),
            ("short ML-DSA seed", Box::new(|k: &mut KeySet| k.ml_dsa_seed = Some("00".repeat(31)))),
            ("non-hex journal key", Box::new(|k: &mut KeySet| k.journal_key = Some("zz".repeat(32)))),
            ("short X-Wing seed", Box::new(|k: &mut KeySet| k.encryption_seed = Some("00".repeat(31)))),
        ] {
            let mut damaged = keys.clone();
            change(&mut damaged);
            assert!(damaged.enclave_key().is_err() || damaged.tls_key().is_err(), "{what} loaded");
        }
    }
}
