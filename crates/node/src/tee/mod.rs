//! Enclave identity and remote attestation.
//!
//! The enclave holds four keys:
//!
//! - a secp256k1 key, whose EVM address the vault and the log identify;
//! - an ML-DSA-65 key (`engine_wire::hybrid`), whose id the attestation binds beside the address, so that the
//!   enclave's identity is hybrid;
//! - a journal key, which keys the enclave's own symmetric checks;
//! - an X-Wing key, which clients wrap their requests to (`engine_wire::wrap`).
//!
//! None of the four leaves the enclave in plaintext. They are generated inside, and sealed to the release on the host's
//! disk (`sealing`) so that a restart keeps them. They are handed to the next release only encrypted to that release's
//! attested key (`handover`). Mock configurations can explicitly select a published development identity, and hardware
//! configurations reject that option.
//!
//! The attestation report data carries the SHA-256 of an attestation bundle. The bundle holds the address, the ML-DSA
//! key's id, the encryption key's id, the SHA-256 of the config file, and the hash of the API's TLS public key (see
//! `tls`). A hardware quote therefore proves that this identity belongs to an enclave running this measurement with
//! this config. It also proves that this TLS key terminates the enclave's client connections, and that only the enclave
//! opens what clients wrap to this encryption key. Every signed digest carries a domain tag, the chain id and vault it
//! is meant for, and a sequence number or nonce, so no signature can be replayed in another context.
//!
//! `sign_hybrid` signs an API answer, a stream frame at a chain point, a checkpoint the vault takes, a
//! withdrawal authorization and what the enclave stores outside itself (`stored`) with both keys;
//! `sign_chained` signs a frame between chain points with ECDSA alone, since the next point's ML-DSA half
//! covers it, and `seal_command` a command, which the log's next `pq` seal covers (`sign_pq`). Every other
//! signature here is ECDSA alone, for the reason or until the feature named at its site;
//! `crates/node/clippy.toml` refuses any new caller of the classical primitives outside the hybrid signer.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, ensure};
use aws_lc_rs::signature::{ML_DSA_65_SIGNING, PqdsaKeyPair};
use engine_core::Fixed;
use engine_core::eip712::{self, B256};
use engine_core::types::AccountId;
pub(crate) use engine_verify::MOCK_QUOTE_MARKER;
pub use engine_verify::{Attestation, AttestationBundle};
use engine_wire::PqPublicKey;
use engine_wire::wrap::DecryptionKey;
use k256::ecdsa::SigningKey;
use k256::elliptic_curve::Generate;
use ring::rand::{SecureRandom, SystemRandom};
use sha2::Sha256;

pub(crate) mod certificates;
pub(crate) mod clock;
pub(crate) mod keys;
pub(crate) mod release_file;
pub(crate) mod sealing;
pub(crate) mod secrets;
#[cfg(target_os = "linux")]
pub(crate) mod snp;

mod digests;
mod stored;

pub(crate) use digests::*;
pub use stored::SignerPair;
pub(crate) use stored::{StoredSignature, verify_pinned, verify_stored};

/// Mints each quote's report entry name.
static NEXT_REPORT: AtomicU64 = AtomicU64::new(0);

/// A source of hardware attestation quotes over caller-chosen report data.
pub trait Attestor: Send + Sync {
    /// A quote binding `report_data`, and the provider that produced it.
    /// Error cases:
    /// - the platform cannot produce a quote
    fn attest(&self, report_data: [u8; 64]) -> anyhow::Result<(String, Vec<u8>)>;
}

/// The enclave's keys: the secp256k1 signing key, the ML-DSA-65 key with its public half as
/// verifiers read it, the journal key, and the X-Wing key clients wrap their requests to. Generated inside the
/// enclave and leave it only sealed or encrypted to an attested successor.
pub struct EnclaveKey {
    key: SigningKey,
    pq: PqdsaKeyPair,
    pq_public: PqPublicKey,
    journal_key: [u8; 32],
    decryption: DecryptionKey,
}

/// The two halves of a hybrid signature: ECDSA as `0x` hex, and ML-DSA-65 as base64.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HybridSignature {
    pub ecdsa: String,
    pub pq: String,
}

/// No hardware. The "quote" says so, so nobody can mistake it for a real one.
pub struct MockAttestor;

/// Linux configfs-tsm, the kernel's common interface for TDX and SEV-SNP guests (Linux 6.7+).
/// Write the report data to `inblob`, read the quote from `outblob`.
pub struct ConfigfsTsm {
    root: PathBuf,
}

impl HybridSignature {
    /// The halves as a log entry's `signature` and `pq_signature` fields hold them.
    pub(crate) fn fields(self) -> (String, Option<String>) {
        (self.ecdsa, Some(self.pq))
    }
}

impl Attestor for MockAttestor {
    /// A fake quote: a fixed marker followed by the report data.
    /// Error cases:
    /// - none; the mock always produces a quote
    fn attest(&self, report_data: [u8; 64]) -> anyhow::Result<(String, Vec<u8>)> {
        let mut quote = MOCK_QUOTE_MARKER.to_vec();
        quote.extend_from_slice(&report_data);
        Ok(("mock".into(), quote))
    }
}

impl Default for ConfigfsTsm {
    /// The standard configfs mount point.
    fn default() -> Self {
        Self { root: PathBuf::from("/sys/kernel/config/tsm/report") }
    }
}

impl Attestor for ConfigfsTsm {
    /// A quote from a fresh configfs-tsm report entry, removed afterwards.
    /// Error cases:
    /// - the report directory cannot be created (not a TDX / SEV-SNP guest, or no permission)
    /// - writing `inblob`, or reading `outblob` or `provider`, fails
    fn attest(&self, report_data: [u8; 64]) -> anyhow::Result<(String, Vec<u8>)> {
        let dir = self.report_entry();
        std::fs::create_dir(&dir)
            .with_context(|| format!("creating {} (is this a TDX/SEV-SNP guest?)", dir.display()))?;
        let result = (|| {
            std::fs::write(dir.join("inblob"), report_data).context("writing inblob")?;
            let quote = std::fs::read(dir.join("outblob")).context("reading outblob")?;
            let provider = std::fs::read_to_string(dir.join("provider")).context("reading provider")?;
            Ok((provider.trim().to_owned(), quote))
        })();
        let _ = std::fs::remove_dir(&dir);
        result
    }
}

impl ConfigfsTsm {
    /// A report entry no other quote uses: startup, a handover, and each delivery connection all
    /// quote, and an entry that exists refuses the second.
    fn report_entry(&self) -> PathBuf {
        let entry = NEXT_REPORT.fetch_add(1, Ordering::Relaxed);
        self.root.join(format!("engine-{}-{entry}", std::process::id()))
    }
}

impl EnclaveKey {
    /// Fresh keys from the enclave's RNG, which last this process only; `[tee.sealing]` keeps them
    /// across restarts.
    pub fn generate() -> Self {
        let signing = SigningKey::generate().to_bytes().into();
        Self::from_secrets(&signing, &random_secret(), random_secret(), &random_secret())
            .expect("freshly generated keys load")
    }

    /// The secret authenticating the derived marks cache's rows: SHA-256 of a domain tag and the
    /// journal key, stable across restarts and every release the sealed keys survive, so the cache
    /// can tell a row it wrote from one the host wrote while the node was stopped or running. It owes
    /// nothing to the signing key, whose secret a quantum computer could recover from the address.
    pub(crate) fn marks_key(&self) -> [u8; 32] {
        // In a nested scope: the file's `Digest` import is sha3's older generation, while sha2
        // 0.11 carries its own; sha2's re-export applies here alone.
        fn derive(secret: &[u8]) -> [u8; 32] {
            use sha2::Digest as _;
            let mut hash = Sha256::new();
            hash.update(b"engine.marks.cache.row.v2");
            hash.update(secret);
            hash.finalize().into()
        }
        derive(&self.journal_key)
    }

    /// The key the log's journal MACs are made under (`log::journal`): derived from the journal key under its
    /// own tag, apart from the chart history's.
    pub(crate) fn journal_mac_key(&self) -> crate::log::JournalKey {
        crate::log::JournalKey::derive(&self.journal_key)
    }

    /// Returns the keys that these secrets hold, from sealed or handed-over keys. The secrets are the secp256k1 scalar,
    /// the ML-DSA-65 seed (FIPS 204's ξ), the journal key and the X-Wing seed (its decapsulation key).
    /// Error cases:
    /// - `signing` is not a valid secp256k1 scalar
    /// - the ML-DSA-65 key does not derive from `ml_dsa_seed`
    pub(crate) fn from_secrets(
        signing: &[u8; 32],
        ml_dsa_seed: &[u8; 32],
        journal_key: [u8; 32],
        encryption_seed: &[u8; 32],
    ) -> anyhow::Result<Self> {
        let key = SigningKey::from_bytes(signing.into()).context("not a secp256k1 signing key")?;
        let pq = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, ml_dsa_seed)
            .map_err(|e| anyhow::anyhow!("the ML-DSA-65 key does not derive from its seed: {e}"))?;
        let pq_public = PqPublicKey::from_bytes(aws_lc_rs::signature::KeyPair::public_key(&pq).as_ref())
            .context("AWS-LC's ML-DSA-65 public key")?;
        Ok(Self { key, pq, pq_public, journal_key, decryption: DecryptionKey::from_seed(encryption_seed) })
    }

    /// Selects an explicitly configured public mock authority or generates a private fresh key.
    /// Error cases:
    /// - a published development key is requested beside real attestation
    pub(crate) fn for_config(cfg: &crate::config::TeeSection) -> anyhow::Result<Self> {
        ensure!(
            !cfg.use_published_mock_key || cfg.provider == crate::config::TeeProvider::Mock,
            "tee.use_published_mock_key requires tee.provider = \"mock\""
        );
        Ok(if cfg.use_published_mock_key { Self::published_mock_key() } else { Self::generate() })
    }

    /// Returns the public 0x4343…43 development identity, which is never a hardware identity. Its secp256k1 scalar,
    /// listed in config/test-keys.toml, its ML-DSA-65 seed, its journal key and its X-Wing seed are each 32 bytes of
    /// 0x43.
    fn published_mock_key() -> Self {
        Self::from_secrets(&[0x43; 32], &[0x43; 32], [0x43; 32], &[0x43; 32])
            .expect("the public development identity loads")
    }

    /// Returns keys holding `secret` as the signing key, with the published development identity's ML-DSA seed, journal
    /// key and X-Wing seed: tests that sign vectors fixed by their ECDSA key.
    #[cfg(test)]
    pub(crate) fn from_secret(secret: &[u8; 32]) -> Self {
        Self::from_secrets(secret, &[0x43; 32], [0x43; 32], &[0x43; 32]).expect("a valid test scalar")
    }

    /// The same explicit public authority used by the committed mock configurations.
    #[cfg(test)]
    pub(crate) fn test_key() -> Self {
        Self::published_mock_key()
    }

    /// The key's EVM address: the last 20 bytes of keccak-256 over the uncompressed public key.
    pub fn address(&self) -> [u8; 20] {
        eip712::address(self.key.verifying_key()).0
    }

    /// The address as `0x` hex.
    pub fn address_hex(&self) -> String {
        format!("0x{}", hex::encode(self.address()))
    }

    /// The ML-DSA-65 key's public half.
    pub fn pq_public_key(&self) -> &PqPublicKey {
        &self.pq_public
    }

    /// The hybrid identity this key's answers and frames verify under, as a client holds it.
    #[cfg(test)]
    pub(crate) fn signer(&self) -> engine_wire::Signer {
        engine_wire::Signer::hybrid(self.address(), self.pq_public.clone())
    }

    /// Returns the v3 bundle that an attestation of these keys binds. It holds the ML-DSA key's and the encryption
    /// key's ids, and the config file's and API TLS key's hashes.
    pub fn attestation_bundle(&self, config_sha256: [u8; 32], tls_public_key_sha256: [u8; 32]) -> AttestationBundle {
        AttestationBundle {
            enclave_address: self.address(),
            config_sha256,
            tls_public_key_sha256,
            pq_public_key: Some(self.pq_public.clone()),
            encryption_key: Some(self.decryption.encryption_key().clone()),
        }
    }

    /// Returns the X-Wing key clients wrap their requests to, which opens what they wrap (`api::wrapped`).
    pub(crate) fn decryption_key(&self) -> &DecryptionKey {
        &self.decryption
    }

    /// The hybrid signature over `digest` (`engine_wire::hybrid`): ECDSA over it, and ML-DSA-65,
    /// hedged, over `engine.hybrid.v1 ‖ digest`. The only caller of the classical primitive that signs
    /// a complete signature.
    /// Error cases:
    /// - AWS-LC fails to sign, as on a failure of its random source
    #[expect(clippy::disallowed_methods, reason = "the hybrid signer's ECDSA half")]
    pub(crate) fn sign_hybrid(&self, digest: [u8; 32]) -> anyhow::Result<HybridSignature> {
        let ecdsa = self.sign_digest(digest);
        Ok(HybridSignature { ecdsa, pq: self.sign_pq(digest)? })
    }

    /// The ML-DSA-65 half alone, hedged, over `engine.hybrid.v1 ‖ digest`, in base64: a chain point over
    /// an element whose ECDSA half was signed with it, as a stream frame already sent.
    /// Error cases:
    /// - AWS-LC fails to sign, as on a failure of its random source
    pub(crate) fn sign_pq(&self, digest: [u8; 32]) -> anyhow::Result<String> {
        let mut pq = vec![0; ML_DSA_65_SIGNING.signature_len()];
        let len = self
            .pq
            .sign(&engine_wire::pq_message(&digest), &mut pq)
            .map_err(|e| anyhow::anyhow!("ML-DSA-65 signing failed: {e}"))?;
        Ok(engine_wire::encode_pq_signature(&pq[..len]))
    }

    /// The ECDSA half alone over `digest`, an element of a hash chain each of whose elements hashes the
    /// one before: the ML-DSA half of the chain's next point, which `sign_hybrid` signs, covers it.
    #[expect(clippy::disallowed_methods, reason = "a chain element between ML-DSA chain points")]
    pub(crate) fn sign_chained(&self, digest: [u8; 32]) -> String {
        self.sign_digest(digest)
    }

    /// A log head's pair over its `digest`: ML-DSA-65 first, hedged, over `engine.hybrid.v1 ‖ digest`, then ECDSA over
    /// the digest bound to the ML-DSA half's keccak-256 (`log_heads::hybrid_head_digest`), so the ECDSA half covers the
    /// ML-DSA half and no relayer can post the head with another.
    /// Error cases:
    /// - AWS-LC fails to sign, as on a failure of its random source
    #[expect(clippy::disallowed_methods, reason = "a log head's ECDSA half, which binds its ML-DSA half")]
    pub(crate) fn sign_log_head(&self, digest: [u8; 32]) -> anyhow::Result<HybridSignature> {
        let pq = self.sign_pq(digest)?;
        let bound = crate::log_heads::hybrid_head_digest(digest, crate::log_heads::pq_hash(&pq)?);
        Ok(HybridSignature { ecdsa: self.sign_digest(bound), pq })
    }

    /// Signs the state root after `seq`, for the vault on `chain_id` that will store it: the historical v1
    /// digest, which no vault takes, signed only by a node with no `[checkpoints]`.
    #[expect(clippy::disallowed_methods, reason = "a v1 checkpoint, which no vault takes")]
    pub fn sign_checkpoint(&self, chain_id: u64, vault: &[u8; 20], seq: u64, root: &[u8; 32]) -> String {
        self.sign_digest(checkpoint_digest(chain_id, vault, seq, root))
    }

    /// Signs an atomic extension of the exact prior vault commitment with both halves, as a v2 vault's
    /// `postCheckpoint` takes them: ECDSA, then ML-DSA under its signer epoch's PQ key. Test-only: a node signs v3.
    /// Error cases:
    /// - AWS-LC fails to sign, as on a failure of its random source
    #[cfg(test)]
    pub(crate) fn sign_checkpoint_v2(
        &self,
        chain_id: u64,
        vault: &[u8; 20],
        seq: u64,
        root: &[u8; 32],
        parent: crate::log::CheckpointParent,
    ) -> anyhow::Result<HybridSignature> {
        self.sign_hybrid(checkpoint_digest_v2(chain_id, vault, seq, root, parent))
    }

    /// Signs a v3 checkpoint with both halves, as the checkpoint store's `postCheckpoint` takes them: ECDSA over
    /// `checkpoint_digest_v3`, then ML-DSA under its signer epoch's PQ key.
    /// Error cases:
    /// - AWS-LC fails to sign, as on a failure of its random source
    pub(crate) fn sign_checkpoint_v3(
        &self,
        domain: crate::log::CheckpointDomain,
        seq: u64,
        root: &[u8; 32],
        parent: crate::log::CheckpointParent,
        v3: &crate::log::CheckpointV3,
    ) -> anyhow::Result<HybridSignature> {
        self.sign_hybrid(checkpoint_digest_v3(domain.chain_id, &domain.vault.0, seq, root, parent, v3))
    }

    /// Signs journal integrity only; this signature grants no custody authority. A command's seal is an element
    /// of the command seal chain: the next `pq` seal's ML-DSA signature covers it (`log::journal`).
    #[cfg(test)]
    #[expect(clippy::disallowed_methods, reason = "a command seal chain element the next ML-DSA seal covers")]
    pub(crate) fn seal_command(&self, domain: crate::log::CheckpointDomain, link: B256) -> crate::log::CommandSeal {
        crate::log::CommandSeal {
            domain,
            signer: AccountId(self.address()),
            signature: self.sign_digest(crate::log::command_seal::seal_digest(domain, link)),
            epoch: None,
        }
    }

    /// Seals the command at `seq` in `engine.command-origin.seal.v2`, which also signs the seq and the vault signer
    /// `epoch` the enclave holds, as the sequencer seals every command it logs. Like a v1 seal it is an element of
    /// the command seal chain the next `pq` seal covers.
    #[expect(clippy::disallowed_methods, reason = "a command seal chain element the next ML-DSA seal covers")]
    pub(crate) fn seal_command_v2(
        &self,
        domain: crate::log::CheckpointDomain,
        seq: u64,
        epoch: u64,
        link: B256,
    ) -> crate::log::CommandSeal {
        crate::log::CommandSeal {
            domain,
            signer: AccountId(self.address()),
            signature: self.sign_digest(crate::log::command_seal::seal_digest_v2(domain, seq, epoch, link)),
            epoch: Some(epoch),
        }
    }

    /// Preserves the historical pre-V22 withdrawal bytes for replay of earlier logs.
    #[expect(clippy::disallowed_methods, reason = "the historical pre-V22 bytes, which no vault pays")]
    pub fn sign_withdrawal(
        &self,
        chain_id: u64,
        vault: &[u8; 20],
        account: AccountId,
        amount: Fixed,
        nonce: u64,
    ) -> String {
        self.sign_digest(withdrawal_digest(chain_id, vault, account, amount, nonce))
    }

    /// Signs a whole-USDC payout with both halves, as the vault's `withdraw` takes them, only after the
    /// caller has verified its durable approval boundary.
    /// Error cases:
    /// - the authorization fields cannot form a valid vault digest
    /// - AWS-LC fails to sign, as on a failure of its random source
    pub(crate) fn sign_payout(
        &self,
        withdrawal: &crate::sequencer::SignedWithdrawal,
    ) -> anyhow::Result<HybridSignature> {
        self.sign_hybrid(crate::withdrawals::digest(withdrawal)?.0)
    }

    /// 65-byte `r || s || v` with `v` in {27, 28}, as `ecrecover` expects. The classical primitive:
    /// only `sign_hybrid` and the sites that name the feature making them hybrid call it.
    #[expect(clippy::disallowed_methods, reason = "the classical primitive itself")]
    pub(crate) fn sign_digest(&self, digest: [u8; 32]) -> String {
        format!("0x{}", hex::encode(eip712::sign(&self.key, &B256::from(digest))))
    }
}

/// Attests `bundle`: the quote binds its report data, and the attestation serves the bundle, and the ML-DSA key
/// and encryption key whose ids it binds, so a verifier can recompute it.
/// Error cases:
/// - the attestor cannot produce a quote
pub fn attest_bundle(attestor: &dyn Attestor, bundle: &AttestationBundle) -> anyhow::Result<Attestation> {
    let report_data = bundle.report_data();
    let (provider, quote) = attestor.attest(report_data)?;
    Ok(Attestation {
        provider,
        enclave_address: format!("0x{}", hex::encode(bundle.enclave_address)),
        config_sha256: format!("0x{}", hex::encode(bundle.config_sha256)),
        tls_public_key_sha256: format!("0x{}", hex::encode(bundle.tls_public_key_sha256)),
        pq_public_key: bundle.pq_public_key.as_ref().map(PqPublicKey::to_base64),
        encryption_key: bundle.encryption_key.as_ref().map(engine_wire::wrap::EncryptionKey::to_base64),
        bundle: format!("0x{}", hex::encode(bundle.encode())),
        report_data: format!("0x{}", hex::encode(report_data)),
        quote: format!("0x{}", hex::encode(quote)),
    })
}

/// 32 bytes from the OS random source, as the enclave's secrets are made.
pub(crate) fn random_secret() -> [u8; 32] {
    let mut secret = [0; 32];
    SystemRandom::new().fill(&mut secret).expect("the OS random source");
    secret
}

#[cfg(test)]
mod ml_dsa_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod vault_vector_tests;
