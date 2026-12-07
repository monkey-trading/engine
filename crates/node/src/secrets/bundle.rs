//! What an operator delivers: a version and the named secrets, under the operator's signature. The
//! signature covers the deployment, the version, and the contents, and not the release, so it still
//! proves who chose these secrets once an approved upgrade has moved them to the next release.
//! Errors here never quote what failed to parse, since a mistyped file can put a value where a
//! parser would repeat it.
//!
//! `engine admin` signs a bundle as EIP-712 typed data, `SecretsBundle`, under the deployment's domain, whose
//! `contents` is the keccak of the tagged encoding a bundle was first signed over (`digest`), so a Ledger can sign
//! it; an operator with an ML-DSA-65 key signs the same digest with it too (`hybrid`). A key file with no ML-DSA-65
//! key signs that keccak alone, as every bundle was signed before, so that the release before reads it; only an
//! operator without an ML-DSA-65 key may have signed such a bundle.

use std::fmt;
use std::path::Path;

use alloy::sol;
use alloy::sol_types::SolStruct;
use anyhow::{Context, bail, ensure};
use engine_core::auth::Operator;
use engine_core::eip712::{self, B256, Signature};
use engine_core::hybrid::PqAuth;
use engine_core::types::AccountId;
use serde::{Deserialize, Serialize};
use sha3::{Digest as _, Keccak256};

use crate::admin::AdminSigner;
use crate::admin::ledger::typed_digest;
use crate::config::{NamedSecret, SecretName, SecretUse, Values, WebhookUrl};
use crate::log::CheckpointDomain;

/// Domain tag of what the operator signs.
const SIGNED_TAG: &[u8] = b"engine.secrets.bundle.v1";

sol! {
    /// The operator's signature over secrets bundle `version`, whose names and values hash to `contents`.
    struct SecretsBundle {
        uint64 version;
        bytes32 contents;
    }
}

/// A version and the secrets it holds. `Debug` prints the names alone.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Bundle {
    /// Rises with each rotation; the enclave refuses anything older than it holds.
    pub version: u64,
    pub secrets: Values,
}

/// A bundle and the operator's signature over it, as it is delivered, sealed, and moved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SignedBundle {
    pub bundle: Bundle,
    /// 65-byte `r || s || v`, hex.
    signature: String,
    /// Whether the signatures are over the typed data (`typed_hashes`) rather than `digest` alone, as before
    /// `SecretsBundle`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    typed: bool,
    /// The ML-DSA-65 half, over the typed data's digest, of an operator with an ML-DSA-65 key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pq: Option<PqAuth>,
}

impl fmt::Debug for Bundle {
    /// The version and the names, without their values.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Bundle")
            .field("version", &self.version)
            .field("secrets", &self.secrets.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Bundle {
    /// The bundle in the operator's TOML file: `version = 1` and a `[secrets]` table of names and
    /// values.
    /// Error cases:
    /// - the file cannot be read, or is not that shape, reported by line without its text
    pub fn from_file(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).map_err(|e: toml::de::Error| {
            let line = e.span().map_or(0, |span| text[..span.start].matches('\n').count() + 1);
            anyhow::anyhow!(
                "{} line {line} is not a secrets bundle: `version` as an integer and a [secrets] table of lowercase \
                 names and string values, with no other keys",
                path.display()
            )
        })
    }

    /// What the operator's key signs: the tag, the deployment, the version, and each name and value
    /// in order, each with its length, so no two bundles share an encoding.
    pub fn digest(&self, domain: CheckpointDomain) -> B256 {
        let mut hash = Keccak256::new();
        hash.update(SIGNED_TAG);
        hash.update(domain.chain_id.to_be_bytes());
        hash.update(domain.vault.0);
        hash.update(self.version.to_be_bytes());
        for (name, value) in &self.secrets {
            for part in [name.to_string().as_bytes(), value.expose().as_bytes()] {
                hash.update((part.len() as u64).to_be_bytes());
                hash.update(part);
            }
        }
        B256::from(<[u8; 32]>::from(hash.finalize()))
    }

    /// The two hashes of the typed data the operator signs: the deployment's domain separator, and the struct hash
    /// of `SecretsBundle` naming this version and `digest`.
    pub fn typed_hashes(&self, domain: CheckpointDomain) -> (B256, B256) {
        let typed = SecretsBundle { version: self.version, contents: self.digest(domain) };
        (eip712::domain(domain.chain_id, domain.vault).separator(), typed.eip712_hash_struct())
    }

    /// This bundle under `signer`'s signature. A signer with an ML-DSA-65 key signs its typed data with both halves,
    /// and a Ledger signs the typed data too, as it signs nothing else. A key file with no ML-DSA-65 key signs `digest`
    /// alone, as a bundle was signed before the typed data: the release before reads such a bundle and cannot parse a
    /// typed one, so a rollback to it takes a bundle delivered while no ML-DSA-65 key is in use.
    /// Error cases:
    /// - the signer cannot sign (see `AdminSigner::sign_typed`)
    pub async fn sign_with(self, domain: CheckpointDomain, signer: &AdminSigner) -> anyhow::Result<SignedBundle> {
        if let Some(signature) = signer.sign_classical(self.digest(domain)) {
            let signature = format!("0x{}", hex::encode(signature));
            return Ok(SignedBundle { bundle: self, signature, typed: false, pq: None });
        }
        let (separator, struct_hash) = self.typed_hashes(domain);
        let signed = signer.sign_typed(separator, struct_hash).await?;
        let signature = format!("0x{}", hex::encode(signed.ecdsa));
        Ok(SignedBundle { bundle: self, signature, typed: true, pq: signed.pq })
    }

    /// This bundle under the hybrid signature of `key` and the ML-DSA-65 key whose seed is `key`'s scalar, as the
    /// tests' operators sign.
    #[cfg(test)]
    pub fn sign(self, domain: CheckpointDomain, key: &k256::ecdsa::SigningKey) -> SignedBundle {
        let (separator, struct_hash) = self.typed_hashes(domain);
        let digest = typed_digest(separator, struct_hash);
        let pq = crate::admin::PqKey::twin(key).sign(digest).expect("AWS-LC signs");
        let signature = format!("0x{}", hex::encode(eip712::sign(key, &digest)));
        SignedBundle { bundle: self, signature, typed: true, pq: Some(pq) }
    }

    /// This bundle under `key`'s ECDSA signature alone over `digest`, as a bundle was signed before the typed data.
    #[cfg(test)]
    pub fn sign_classical(self, domain: CheckpointDomain, key: &k256::ecdsa::SigningKey) -> SignedBundle {
        let signature = format!("0x{}", hex::encode(eip712::sign(key, &self.digest(domain))));
        SignedBundle { bundle: self, signature, typed: false, pq: None }
    }

    /// Checks a bundle being delivered against the fields that read it, before it is sealed or
    /// encrypted.
    /// Error cases:
    /// - it names a secret no field reads, which is a typo that would leave a field without its own
    /// - see `check_values`
    pub fn check(&self, named: &[NamedSecret]) -> anyhow::Result<()> {
        if let Some(name) = self.secrets.keys().find(|name| !named.iter().any(|field| field.name == **name)) {
            bail!("the bundle holds {name}, which no field of this config reads");
        }
        self.check_values(named)
    }

    /// Checks what each field reads from this bundle. A bundle a predecessor's config chose may hold
    /// more than this config reads: it stays whole, since the operator's signature covers it all.
    /// Error cases:
    /// - a value a field reads is malformed (see `SecretValue::check`), or a webhook's is not an
    ///   acceptable URL
    pub fn check_values(&self, named: &[NamedSecret]) -> anyhow::Result<()> {
        for field in named {
            let Some(value) = self.secrets.get(&field.name) else { continue };
            value.check(&field.name)?;
            if field.usage == SecretUse::WebhookUrl {
                WebhookUrl::parse(&field.field, value.expose())?;
            }
        }
        Ok(())
    }

    /// The names the config reads that this bundle lacks, each once.
    pub fn missing(&self, named: &[NamedSecret]) -> Vec<SecretName> {
        missing_from(&self.secrets, named)
    }
}

impl SignedBundle {
    /// Whether this bundle carries an ML-DSA-65 half over its typed data, as an operator with an ML-DSA-65 key signs.
    pub fn carries_pq(&self) -> bool {
        self.typed && self.pq.is_some()
    }

    /// The key whose ECDSA signature this bundle carries for `domain`.
    /// Error cases:
    /// - the signature is malformed or recovers no key
    pub fn signer(&self, domain: CheckpointDomain) -> anyhow::Result<AccountId> {
        let signature: Signature =
            self.signature.parse().map_err(|_| anyhow::anyhow!("the bundle's signature is malformed"))?;
        eip712::recover(&self.signed_digest(domain), &signature).context("the bundle's signature recovers no key")
    }

    /// Checks this bundle carries `operator`'s signature for `domain`: the ECDSA half by its address and, for an
    /// operator with an ML-DSA-65 key, the ML-DSA-65 half under that key over the typed data, which a bundle signed
    /// with ECDSA alone does not carry. Whether the second half is needed follows from `operator` alone.
    /// Error cases:
    /// - the ECDSA signature is malformed, or not `operator`'s address's
    /// - `operator` names an ML-DSA-65 key id, and the bundle carries no ML-DSA-65 half, or not one by that key
    pub fn check_signed_by(&self, domain: CheckpointDomain, operator: &Operator) -> anyhow::Result<()> {
        let signer = self.signer(domain)?;
        ensure!(
            signer == operator.address,
            "the bundle is signed by {signer}, not the operator key {}",
            operator.address
        );
        let Some(key_id) = operator.pq_key_id else { return Ok(()) };
        let pq = self.pq.as_ref().filter(|_| self.typed).with_context(|| {
            format!("the bundle carries no ML-DSA-65 signature, which operator {} signs with key {key_id}", signer)
        })?;
        ensure!(
            pq.verifies(key_id, self.signed_digest(domain)),
            "the bundle's ML-DSA-65 signature is not operator {signer}'s key {key_id}'s"
        );
        Ok(())
    }

    /// The digest the bundle's signatures are over: the typed data's, or before it `Bundle::digest`.
    fn signed_digest(&self, domain: CheckpointDomain) -> B256 {
        if self.typed {
            let (separator, struct_hash) = self.bundle.typed_hashes(domain);
            typed_digest(separator, struct_hash)
        } else {
            self.bundle.digest(domain)
        }
    }

    /// The encoding the delivery encrypts and the seal holds.
    /// Error cases:
    /// - encoding fails
    pub fn to_bytes(&self) -> anyhow::Result<Vec<u8>> {
        serde_json::to_vec(self).map_err(|_| anyhow::anyhow!("encoding the bundle failed"))
    }

    /// Decodes `to_bytes`.
    /// Error cases:
    /// - the bytes are not a signed bundle
    pub fn from_bytes(bytes: &[u8]) -> anyhow::Result<Self> {
        serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!("the decrypted bundle does not parse"))
    }
}

/// The names the config reads that `values` lacks, each once.
pub(crate) fn missing_from(values: &Values, named: &[NamedSecret]) -> Vec<SecretName> {
    let mut missing: Vec<SecretName> =
        named.iter().filter(|field| !values.contains_key(&field.name)).map(|field| field.name.clone()).collect();
    missing.sort();
    missing.dedup();
    missing
}

#[cfg(test)]
mod tests;
