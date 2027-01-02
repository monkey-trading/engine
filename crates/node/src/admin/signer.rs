//! What signs for the operator in `engine admin`: the ECDSA half, from a key file, a development option, or a
//! Ledger, and, for an operator whose ML-DSA-65 key the log records, the ML-DSA-65 half, from its own
//! passphrase-encrypted file (`pq_file`). Every surface it signs is EIP-712 typed data, so it signs from the two
//! hashes a Ledger takes: the ECDSA half over their digest `d`, and the ML-DSA-65 half, hedged, over
//! `engine.hybrid.v1 ‖ d`, as the enclave signs (`hybrid`).
//!
//! The benchmark worker, `benchmark_feed`, and the binary options volatility worker, `binary_vol`, also sign their
//! admin commands with `sign_admin`. Each worker reads the identity that the log records, with `recorded_identity`,
//! before it signs. The workers' commands therefore carry both halves once the log records the operator's ML-DSA-65
//! key id.

use std::fmt;

use anyhow::Context;
use aws_lc_rs::signature::{ML_DSA_65_SIGNING, PqdsaKeyPair};
use engine_core::auth::{Operator, RequestAuth};
use engine_core::command::{AdminCommand, AdminRequest};
use engine_core::eip712::{self, B256, Signature};
use engine_core::hybrid::{PqAuth, PqPublicKey, PqSignature, pq_message};
use engine_core::types::{AccountId, Millis};
use k256::ecdsa::SigningKey;

use crate::admin::ledger::{Ledger, typed_digest};

/// The operator's keys in `engine admin`.
pub(crate) struct AdminSigner {
    ecdsa: Ecdsa,
    pq: Option<PqKey>,
}

/// Where the ECDSA half signs.
enum Ecdsa {
    /// A secp256k1 key from a file or the environment: a development option.
    Key(SigningKey),
    /// The key on a Ledger, which the operator confirms each signature on.
    Ledger(Box<Ledger>),
}

/// An ML-DSA-65 key, decrypted from its file for this process alone.
pub(crate) struct PqKey {
    pair: PqdsaKeyPair,
    public: PqPublicKey,
}

/// Both halves of a signature over typed data: the ECDSA one, and the ML-DSA-65 one for a signer that has it.
pub(crate) struct Signed {
    pub ecdsa: Signature,
    pub pq: Option<PqAuth>,
}

impl fmt::Debug for PqKey {
    /// The key's id alone.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PqKey({})", self.public.key_id())
    }
}

impl PqKey {
    /// The ML-DSA-65 key FIPS 204 derives from `seed`.
    /// Error cases:
    /// - AWS-LC refuses the seed
    pub(crate) fn from_seed(seed: &[u8; 32]) -> anyhow::Result<Self> {
        let pair = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, seed)
            .map_err(|e| anyhow::anyhow!("the ML-DSA-65 key does not derive from its seed: {e}"))?;
        let public = PqPublicKey::from_bytes(aws_lc_rs::signature::KeyPair::public_key(&pair).as_ref())
            .context("AWS-LC's ML-DSA-65 public key is not 1952 bytes")?;
        Ok(Self { pair, public })
    }

    /// The ML-DSA-65 key whose seed is `key`'s scalar: the tests' operators' second halves.
    #[cfg(test)]
    pub(crate) fn twin(key: &SigningKey) -> Self {
        Self::from_seed(&key.to_bytes().into()).expect("a seed derives a key")
    }

    /// The public key.
    pub(crate) fn public_key(&self) -> &PqPublicKey {
        &self.public
    }

    /// The ML-DSA-65 half over `digest`, hedged: the key's signature over `engine.hybrid.v1 ‖ digest`, beside the
    /// key it verifies under.
    /// Error cases:
    /// - AWS-LC fails to sign, as on a failure of its random source
    pub(crate) fn sign(&self, digest: B256) -> anyhow::Result<PqAuth> {
        let mut signature = vec![0; ML_DSA_65_SIGNING.signature_len()];
        let len = self
            .pair
            .sign(&pq_message(digest), &mut signature)
            .map_err(|e| anyhow::anyhow!("ML-DSA-65 signing failed: {e}"))?;
        let signature = PqSignature::from_bytes(&signature[..len]).context("an ML-DSA-65 signature's length")?;
        Ok(PqAuth { public_key: self.public.clone(), signature })
    }
}

impl AdminSigner {
    /// A signer whose ECDSA half is `key`, with `pq` as its ML-DSA-65 half if it has one.
    pub(crate) fn from_key(key: SigningKey, pq: Option<PqKey>) -> Self {
        Self { ecdsa: Ecdsa::Key(key), pq }
    }

    /// A signer whose ECDSA half is on `ledger`, with `pq` as its ML-DSA-65 half if it has one.
    pub(crate) fn from_ledger(ledger: Ledger, pq: Option<PqKey>) -> Self {
        Self { ecdsa: Ecdsa::Ledger(Box::new(ledger)), pq }
    }

    /// The address the ECDSA half signs as.
    pub(crate) fn address(&self) -> AccountId {
        match &self.ecdsa {
            Ecdsa::Key(key) => eip712::address(key.verifying_key()),
            Ecdsa::Ledger(ledger) => ledger.address(),
        }
    }

    /// The id of the ML-DSA-65 half, if the signer has one.
    pub(crate) fn pq_key_id(&self) -> Option<B256> {
        self.pq.as_ref().map(|pq| pq.public.key_id())
    }

    /// The ML-DSA-65 half's public key, when the signer holds one.
    pub(crate) fn pq_public_key(&self) -> Option<&PqPublicKey> {
        self.pq.as_ref().map(PqKey::public_key)
    }

    /// Both halves over the EIP-712 digest of `separator` and `struct_hash`; on a Ledger, once the operator
    /// confirms it.
    /// Error cases:
    /// - the Ledger cannot sign, or the operator declines (see `Ledger::sign_typed`)
    /// - AWS-LC fails to sign
    #[expect(clippy::disallowed_methods, reason = "a key file's ECDSA half, beside its ML-DSA-65 half")]
    pub(crate) async fn sign_typed(&self, separator: B256, struct_hash: B256) -> anyhow::Result<Signed> {
        let digest = typed_digest(separator, struct_hash);
        let ecdsa = match &self.ecdsa {
            Ecdsa::Key(key) => eip712::sign(key, &digest),
            Ecdsa::Ledger(ledger) => ledger.sign_typed(separator, struct_hash).await?,
        };
        let pq = self.pq.as_ref().map(|pq| pq.sign(digest)).transpose()?;
        Ok(Signed { ecdsa, pq })
    }

    /// The key file's ECDSA half alone over `digest`, for a signer with no ML-DSA-65 key; `None` for one with an
    /// ML-DSA-65 key, which signs typed data with both halves, or on a Ledger, which signs typed data alone.
    #[expect(clippy::disallowed_methods, reason = "a key file's ECDSA half, for an operator with no ML-DSA-65 key")]
    pub(crate) fn sign_classical(&self, digest: B256) -> Option<Signature> {
        match (&self.ecdsa, &self.pq) {
            (Ecdsa::Key(key), None) => Some(eip712::sign(key, &digest)),
            _ => None,
        }
    }

    /// `command` signed for `operator`'s domain, with `nonce`, to expire at `expires_at`: both halves when `operator`
    /// names an ML-DSA-65 key id, as the log records it (`recorded_identity`), and the ECDSA half alone when it names
    /// none, which the engine requires.
    /// Error cases:
    /// - see `sign_typed`
    pub(crate) async fn sign_admin(
        &self,
        operator: &Operator,
        command: AdminCommand,
        nonce: u64,
        expires_at: Millis,
    ) -> anyhow::Result<AdminRequest> {
        let domain = eip712::domain(operator.chain_id, operator.vault);
        let (separator, struct_hash) = eip712::admin_typed_hashes(&domain, &command, nonce, expires_at);
        let Signed { ecdsa, pq } = self.sign_typed(separator, struct_hash).await?;
        let pq = pq.filter(|_| operator.pq_key_id.is_some());
        Ok(AdminRequest { command, auth: RequestAuth { nonce, expires_at, signature: ecdsa, pq } })
    }
}

#[cfg(test)]
mod tests;
