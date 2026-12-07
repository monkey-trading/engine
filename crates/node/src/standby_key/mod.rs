//! A rotation-set member's standby key (#595): a hybrid signing key, secp256k1 and ML-DSA-65, and the TLS
//! key it would serve with, which the member's enclave generates for its current release and seals under that release
//! apart from the turn's keys, in a file of its own kind that never opens as them
//! (`tee::release_file`), with the ACME account its standby certificate is ordered under once
//! registered, so every start orders under that account. Another enclave vouches for it once its
//! attestation verifies (`vouch`), and the candidate registers it with the schedule, which promotes it
//! to the vault's signer, in a new signer epoch, once the operator in effect misses its heartbeats.
//!
//! The seal opens only while the schedule, read at the latest block a strict majority of the custody
//! providers agrees on (`chain`), lists the key as the candidate's promotable standby key, or as the
//! signer a promotion installed that is still its turn's latest assignment, or carried into the same
//! member's next drawn turn, under the signer epoch it started and the generation it reserved, until
//! the key is resealed as the turn's keys under that generation. In every other state the key holds
//! no authority, and a start seals a new one in its
//! place, which the candidate registers. Every take of the turn's keys, a member's or not, signs its
//! request with this release's key (`open_or_seal`), which a holder takes only while the schedule lists
//! it as promotable or an admission names it (`handover::admission`). On promotion the node keeps the key in memory and reseals it,
//! with its account, as the turn's keys (`KeyStore`) under the promotion's generation, so a restart
//! opens it as those and renews under the same account; the standby seal is deleted only once that
//! file is durable.
//!
//! The host holds the file and bounds what each thing it can do with it achieves:
//! - deleting it, or restarting the enclave before its registration lands, gives a new key, which the
//!   candidate registers in place of the old one;
//! - restoring a copy after the key's turn or promotion has moved on gives a key the schedule no
//!   longer lists, which does not open; restoring one beside a deleted turn-key file, within the same
//!   promotion, opens a copy of the signer's key the host kept, the two-copies residual `docs/security-model.md`
//!   states;
//! - altering it, or giving another release's or kind's file its name, fails authenticated
//!   decryption, and the start refuses.
//!
//! The seal is `engine.sealed-standby.v2`: the keys carry the ML-DSA-65 seed, so every message the key
//! signs for its member is hybrid (`sign_hybrid`, `sign_status`), and its attestation binds
//! the ML-DSA key's id (`vouch`). A file an earlier release sealed under v1 does not open as v2, and a
//! sealed set without the seed does not load (`KeySet::enclave_key`).

use std::fmt;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, ensure};
use engine_core::eip712::Signature;
use engine_core::types::AccountId;
use rcgen::PublicKeyData as _;
use sha2::{Digest as _, Sha256};
use tracing::info;

use crate::tee::keys::{AccountSeal, AcmeAccount, KeySet};
use crate::tee::release_file::{Kind, ReleaseFile, file_for};
use crate::tee::sealing::{KeyStore, Platform, Release, Sealer};
use crate::tee::{EnclaveKey, HybridSignature};

pub(crate) mod chain;
use chain::{Promotion, StandbyChain, StandbyDomain, StandbyState, standby_state};
pub(crate) mod vouch;

/// The standby seal, whose tag opens neither the turn's keys nor another kind as standby keys.
const STANDBY: Kind = Kind { tag: b"engine.sealed-standby.v2", suffix: "standby.json", what: "standby keys" };

/// What a start finds of its standby keys.
#[derive(Debug)]
pub(crate) enum StandbyStart {
    /// The keys to vouch for and register: the sealed ones while the schedule lists them as
    /// promotable, or new ones sealed now (`generated`).
    Standby { keys: StandbyKeys, generated: bool },
    /// The sealed key is the vault's signer by a promotion that is still its turn's latest
    /// assignment, and its reseal under the promotion's generation is not yet durable: the caller
    /// rechecks the promotion's prefixes against its log and reseals (`StandbyKeys::reseal`) before
    /// its first command.
    Promoted { keys: StandbyKeys, promotion: Promotion },
}

/// This release's standby keys, opened or generated, and their seal.
pub(crate) struct StandbyKeys {
    file: ReleaseFile,
    /// The sealing directory, which holds the turn's keys the reseal writes.
    dir: PathBuf,
    sealer: Arc<dyn Sealer>,
    platform: Platform,
    /// The signing key, the TLS key and its ACME account, as the reseal seals them as the turn's keys.
    keys: Mutex<KeySet>,
    signing: EnclaveKey,
    tls_public_key_sha256: [u8; 32],
}

/// The platform's sealing, shared by the standby seal and the turn's keys the reseal writes.
struct Shared(Arc<dyn Sealer>);

impl Sealer for Shared {
    /// The shared sealer's report.
    /// Error cases:
    /// - the platform cannot report
    fn platform(&self) -> anyhow::Result<Platform> {
        self.0.platform()
    }

    /// The shared sealer's key at `tcb`.
    /// Error cases:
    /// - the platform refuses the request
    fn sealing_key(&self, tcb: u64) -> anyhow::Result<[u8; 32]> {
        self.0.sealing_key(tcb)
    }
}

impl fmt::Debug for StandbyKeys {
    /// The key's address, without its secrets.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StandbyKeys").field("address", &self.address()).finish_non_exhaustive()
    }
}

impl AccountSeal for StandbyKeys {
    /// The account sealed with the standby keys.
    fn account(&self) -> Option<AcmeAccount> {
        self.lock().acme_account.clone()
    }

    /// Seals `account` with the standby keys over the standby seal; on failure the seal and the keys
    /// keep what they held.
    /// Error cases:
    /// - encryption, the write, a sync, or the rename fails
    fn seal_account(&self, account: Option<AcmeAccount>) -> anyhow::Result<()> {
        let mut keys = self.lock();
        let mut changed = keys.clone();
        changed.acme_account = account;
        self.write(&changed)?;
        *keys = changed;
        Ok(())
    }
}

impl StandbyKeys {
    /// This release's standby keys in `dir`, for this code running the config whose SHA-256 is
    /// `config_sha256`, as `candidate`'s: the sealed ones when the schedule in `domain` lists them as
    /// promotable, or as a promotion's signer whose reseal is not yet durable; otherwise new keys,
    /// sealed over the old. A promotion's key already resealed as the turn's keys is not opened again.
    /// Error cases:
    /// - the platform cannot report or derive the key, or the seal cannot be read, written and synced
    /// - the sealed file does not open under this release as standby keys
    /// - the chain cannot be read, which leaves the seal as it was
    /// - a turn-key file for the promotion's generation holds another key
    pub(crate) async fn open_or_generate(
        dir: &Path,
        sealer: Box<dyn Sealer>,
        config_sha256: [u8; 32],
        chain: &impl StandbyChain,
        domain: &StandbyDomain,
        candidate: AccountId,
    ) -> anyhow::Result<StandbyStart> {
        let sealer: Arc<dyn Sealer> = Arc::from(sealer);
        let platform = sealer.platform()?;
        let file = ReleaseFile::new(dir, STANDBY, Box::new(Shared(sealer.clone())), config_sha256)?;
        let Some(plaintext) = file.read()? else {
            let keys = Self::new(file, dir.to_owned(), sealer, platform, KeySet::generate()?)?;
            keys.seal()?;
            info!(key = %keys.address(), "sealed a new standby key");
            return Ok(StandbyStart::Standby { keys, generated: true });
        };
        let held = serde_json::from_slice(&plaintext).context("the sealed standby keys do not parse")?;
        let keys = Self::new(file, dir.to_owned(), sealer, platform, held)?;
        let reason = match standby_state(chain, domain, candidate, keys.address()).await? {
            // A key never registered is kept: a registration written or sent for it may still land,
            // and one for a key no enclave holds would leave the member unpromotable.
            StandbyState::Promotable | StandbyState::Unregistered => {
                return Ok(StandbyStart::Standby { keys, generated: false });
            }
            StandbyState::Promoted(promotion) => match keys.resealed(promotion.generation)? {
                None => return Ok(StandbyStart::Promoted { keys, promotion }),
                Some(_) => "it is already resealed as the turn's keys under the promotion's generation",
            },
            StandbyState::Unusable(reason) => reason,
        };
        info!(key = %keys.address(), reason, "the sealed standby key holds no authority: sealing a new one");
        let keys = Self::new(keys.file, keys.dir, keys.sealer, platform, KeySet::generate()?)?;
        keys.seal()?;
        info!(key = %keys.address(), "sealed a new standby key");
        Ok(StandbyStart::Standby { keys, generated: true })
    }

    /// This release's standby keys in `dir`, for the config whose SHA-256 is `config_sha256`, or new ones
    /// sealed now when it has none: what every take signs its request with (`successor::ask`), any
    /// enclave's, a member's or not. A holder takes the key only where the schedule lists it as the turn's
    /// member's promotable key or an admission names it (`handover::admission`), so opening it here reads
    /// no chain, and a key the schedule does not list signs for nothing else.
    /// Error cases:
    /// - the platform cannot report or derive the key, or the seal cannot be read, written and synced
    /// - the sealed file does not open under this release as standby keys
    pub(crate) fn open_or_seal(dir: &Path, sealer: Box<dyn Sealer>, config_sha256: [u8; 32]) -> anyhow::Result<Self> {
        let sealer: Arc<dyn Sealer> = Arc::from(sealer);
        let platform = sealer.platform()?;
        let file = ReleaseFile::new(dir, STANDBY, Box::new(Shared(sealer.clone())), config_sha256)?;
        let Some(plaintext) = file.read()? else {
            let keys = Self::new(file, dir.to_owned(), sealer, platform, KeySet::generate()?)?;
            keys.seal()?;
            info!(key = %keys.address(), "sealed a new standby key for this release's handover requests");
            return Ok(keys);
        };
        let held = serde_json::from_slice(&plaintext).context("the sealed standby keys do not parse")?;
        Self::new(file, dir.to_owned(), sealer, platform, held)
    }

    /// The signing key's address.
    pub(crate) fn address(&self) -> AccountId {
        AccountId(self.signing.address())
    }

    /// The ML-DSA-65 key's public half, whose id the standby key's attestation binds.
    pub(crate) fn pq_public_key(&self) -> &engine_wire::PqPublicKey {
        self.signing.pq_public_key()
    }

    /// The hybrid identity the key's messages verify under: its address and its ML-DSA-65 key.
    #[cfg(test)]
    pub(crate) fn identity(&self) -> engine_wire::Signer {
        engine_wire::Signer::hybrid(self.signing.address(), self.signing.pq_public_key().clone())
    }

    /// Signs `digest` as it is, with no message prefix, with the ECDSA half alone: 65-byte
    /// `r || s || v`, `v` in {27, 28}. Its callers each name, in an `#[expect]`, why one message stays
    /// classical.
    #[expect(clippy::disallowed_methods, reason = "the standby key's ECDSA primitive, refused at its callers")]
    pub(crate) fn sign(&self, digest: [u8; 32]) -> Signature {
        self.signing.sign_digest(digest).parse().expect("sign_digest writes 65 bytes of 0x hex")
    }

    /// The hybrid signature over a member message's digest: a handover or secrets request's
    /// (`handover::member_digest`), or a log-check answer's (`log_check::answer_digest`).
    /// Error cases:
    /// - AWS-LC fails to sign
    pub(crate) fn sign_hybrid(&self, digest: [u8; 32]) -> anyhow::Result<HybridSignature> {
        self.signing.sign_hybrid(digest)
    }

    /// The hybrid signature over a member's copy's `status` for the deployment of `chain_id` and
    /// `vault`, in answer to `nonce`, which the operator's liveness rule asks for.
    /// Error cases:
    /// - AWS-LC fails to sign
    pub(crate) fn sign_status(
        &self,
        status: &crate::liveness::Status,
        (chain_id, vault): (u64, alloy::primitives::Address),
        member: AccountId,
        nonce: &[u8; 32],
    ) -> anyhow::Result<HybridSignature> {
        self.signing.sign_hybrid(status.digest(chain_id, vault, member, nonce))
    }

    /// The TLS key the member would serve with once promoted, which its standby certificate is for.
    /// Error cases:
    /// - the sealed key does not load
    pub(crate) fn tls_key(&self) -> anyhow::Result<rcgen::KeyPair> {
        self.lock().tls_key()
    }

    /// The SHA-256 of the TLS key's DER SubjectPublicKeyInfo, which the attestation binds.
    pub(crate) fn tls_public_key_sha256(&self) -> [u8; 32] {
        self.tls_public_key_sha256
    }

    /// The release the keys are sealed for.
    pub(crate) fn release(&self) -> Release {
        self.file.release()
    }

    /// What the platform reported when the keys were opened.
    pub(crate) fn platform(&self) -> Platform {
        self.platform
    }

    /// Reseals the keys as the turn's keys under the promotion's `generation`, in the file a restart
    /// opens as this release's keys in that generation, then deletes the standby seal, only once
    /// that file is durable. A file already there must hold this key: one an interrupted reseal wrote.
    /// Error cases:
    /// - the turn's file cannot be opened, or holds another key, which keeps the standby seal
    /// - the turn's file cannot be written and synced, which keeps the standby seal
    /// - the standby seal cannot be deleted, or the directory synced
    pub(crate) fn reseal(self, generation: u64) -> anyhow::Result<KeyStore> {
        let store = match self.resealed(generation)? {
            Some(store) => store,
            None => KeyStore::create(
                &self.dir,
                self.sealer.as_ref(),
                self.release().config_sha256,
                generation,
                self.lock().clone(),
            )?,
        };
        let path = file_for(&self.dir, &self.release(), &STANDBY);
        if let Err(e) = std::fs::remove_file(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e).with_context(|| format!("deleting {}", path.display()));
        }
        File::open(&self.dir)
            .and_then(|dir| dir.sync_all())
            .with_context(|| format!("syncing {}", self.dir.display()))?;
        info!(key = %self.address(), generation, "resealed the standby key as the turn's keys");
        Ok(store)
    }

    /// The turn's keys sealed for this release in `generation`, when that file holds this key, or
    /// `None` when there is no file.
    /// Error cases:
    /// - the file does not open, or holds another key
    fn resealed(&self, generation: u64) -> anyhow::Result<Option<KeyStore>> {
        let config_sha256 = self.release().config_sha256;
        let Some(store) = KeyStore::open(&self.dir, self.sealer.as_ref(), config_sha256, generation)? else {
            return Ok(None);
        };
        let sealed = AccountId(store.keys().enclave_key()?.address());
        ensure!(
            sealed == self.address(),
            "the turn's keys for generation {generation} hold {sealed}, not the standby key {}",
            self.address()
        );
        Ok(Some(store))
    }

    /// Standby keys holding `keys`, sealed in `file`.
    /// Error cases:
    /// - the signing key or the TLS key does not load
    fn new(
        file: ReleaseFile,
        dir: PathBuf,
        sealer: Arc<dyn Sealer>,
        platform: Platform,
        keys: KeySet,
    ) -> anyhow::Result<Self> {
        let signing = keys.enclave_key()?;
        let tls_public_key_sha256 = Sha256::digest(keys.tls_key()?.subject_public_key_info()).into();
        Ok(Self { file, dir, sealer, platform, keys: Mutex::new(keys), signing, tls_public_key_sha256 })
    }

    /// Seals the keys over the standby seal.
    /// Error cases:
    /// - encryption, the write, a sync, or the rename fails
    fn seal(&self) -> anyhow::Result<()> {
        self.write(&self.lock())
    }

    /// Seals `keys` over the standby seal.
    /// Error cases:
    /// - encryption, the write, a sync, or the rename fails
    fn write(&self, keys: &KeySet) -> anyhow::Result<()> {
        self.file.write(serde_json::to_vec(keys).context("encoding the standby keys")?)
    }

    /// Names `end`, the copy a promoted member verified before its first write, and `outgoing`, the outgoing signer's
    /// identity it confirmed, for the reseal to seal with the keys (`KeySet::promotion_end`, `promotion_outgoing`): a
    /// restart before that write keeps the copy through the end, and every restart holds the outgoing signer to it.
    pub(crate) fn end_promotion_at(
        &self,
        end: crate::tee::keys::SealedEnd,
        outgoing: Option<crate::tee::keys::SealedIdentity>,
    ) {
        let mut keys = self.lock();
        (keys.promotion_end, keys.promotion_outgoing) = (Some(end), outgoing);
    }

    /// The operator key a follower of this member checked, as the keys seal it (`KeySet::held_operator_key`).
    pub(crate) fn held_operator_key(&self) -> Option<crate::tee::keys::SealedOperatorKey> {
        self.lock().held_operator_key.clone()
    }

    /// Seals `held`, the operator key a follower of this member checked, with the keys, once it differs from the one
    /// they seal; on failure the seal keeps what it held.
    /// Error cases:
    /// - encryption, the write, a sync, or the rename fails
    pub(crate) fn seal_held_operator_key(&self, held: crate::tee::keys::SealedOperatorKey) -> anyhow::Result<()> {
        let mut keys = self.lock();
        if keys.held_operator_key.as_ref() == Some(&held) {
            return Ok(());
        }
        let mut changed = keys.clone();
        changed.held_operator_key = Some(held);
        self.write(&changed)?;
        *keys = changed;
        Ok(())
    }

    /// The keys, whether or not a panic interrupted an earlier holder: `seal_account` replaces them
    /// whole.
    fn lock(&self) -> MutexGuard<'_, KeySet> {
        self.keys.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
impl StandbyKeys {
    /// New standby keys sealed in `dir` under the mock sealer, for tests outside this module.
    pub(crate) fn for_test(dir: &Path) -> Self {
        Self::sealed_for_test(dir, [0x11; 48], [0xc1; 32])
    }

    /// The signing key, for tests that sign as the member's link does.
    pub(crate) fn signing_for_test(&self) -> EnclaveKey {
        self.lock().enclave_key().unwrap()
    }

    /// New standby keys sealed in `dir` for the release of `launch_digest` and a config file hashing
    /// to `config_sha256`, as a member node's first start under the mock TEE seals them: for scenarios
    /// that register them before the node starts.
    pub(crate) fn sealed_for_test(dir: &Path, launch_digest: [u8; 48], config_sha256: [u8; 32]) -> Self {
        let sealer: Arc<dyn Sealer> = Arc::new(crate::tee::sealing::MockSealer { launch_digest });
        let platform = sealer.platform().unwrap();
        let file = ReleaseFile::new(dir, STANDBY, Box::new(Shared(sealer.clone())), config_sha256).unwrap();
        let keys = Self::new(file, dir.to_owned(), sealer, platform, KeySet::generate().unwrap()).unwrap();
        keys.seal().unwrap();
        keys
    }

    /// The standby keys sealed in `dir` for the release of `launch_digest` and `config_sha256`, as a
    /// restart under the mock TEE opens them while the schedule lists them as promotable.
    pub(crate) fn reopened_for_test(dir: &Path, launch_digest: [u8; 48], config_sha256: [u8; 32]) -> Self {
        let sealer: Arc<dyn Sealer> = Arc::new(crate::tee::sealing::MockSealer { launch_digest });
        let platform = sealer.platform().unwrap();
        let file = ReleaseFile::new(dir, STANDBY, Box::new(Shared(sealer.clone())), config_sha256).unwrap();
        let held = serde_json::from_slice(&file.read().unwrap().expect("sealed standby keys")).unwrap();
        Self::new(file, dir.to_owned(), sealer, platform, held).unwrap()
    }
}

#[cfg(test)]
mod tests;
