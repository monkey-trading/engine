//! The followed operator's ML-DSA-65 key, under which its stream's chain points must verify
//! (`engine_wire::frames`). A follower fixes the key before it reads a frame, from its own configuration
//! or its own checks, never from the stream, so a stream that drops its points fails at the deadline
//! rather than reading as classical:
//! - a `--standby` node, which runs no enclave, takes the key whose id `[standby].pq_key_id` names, from
//!   the same verified attestation as `[standby].enclave`; each stint takes the key the operator's
//!   `/v1/attestation` serves and holds it to that id. A standby of the alpha deployment, whose
//!   releases attest no ML-DSA key, follows by ECDSA alone, only as `[standby].alpha_classical` says;
//! - a rotation-set member takes the key the operator's attestation binds once its own enclave's checks
//!   pass: the quote binds the bundle, under the member's provider, `[[tee.cpu_models]]` and guest
//!   policy, as a handover's evidence does (`handover::evidence`); the bundle names the followed enclave,
//!   the vault's signer; and the release the quote proves belongs to a candidate (`releaseOwner`), which
//!   only the registry's timelock's approval or installation, or its deployment, makes it, read at the
//!   latest block a strict majority of the custody providers agrees on. It need not be the release of the
//!   member the registry names: a member follows the key holder while a down successor's turn waits for
//!   its skip. A mock quote proves no release, so between mock enclaves only the first two hold. The key
//!   is taken once for each origin and enclave followed.
//!
//! Once the vault records each signer epoch's PQ key id, a member can read the key's id there instead.

use std::time::Duration;

use alloy::primitives::{Address, B256};
use anyhow::{Context, bail, ensure};
use engine_core::types::AccountId;
use engine_verify::{Attestation, AttestationBundle};
use engine_wire::{PqPublicKey, Signer};

use crate::config::{NodeConfig, TeeProvider};
use crate::custody::StandbyReader;
use crate::handover::evidence::{self, Evidence, same_policy};
use crate::liveness::operator::PeerChecks;
use crate::standby::{Followed, node_client};
use crate::standby_key::chain::{StandbyChain, StandbyDomain, release_owner};
use crate::tee::MOCK_QUOTE_MARKER;
use crate::tee::sealing::Release;

/// How long a read of the operator's attestation or its collateral may take.
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);
/// The most bytes an attestation or its collateral may carry.
const MAX_BYTES: usize = 1024 * 1024;

/// Where a follower takes the followed operator's ML-DSA key from, and the key it last took.
pub(crate) struct OperatorKeys {
    source: Source,
    /// The key last taken from an attestation this enclave checked, with the origin and enclave it was
    /// taken for.
    held: Option<(String, AccountId, PqPublicKey)>,
}

/// Where the key comes from.
enum Source {
    /// The key whose id `[standby].pq_key_id` names.
    Named(B256),
    /// None: `[standby].alpha_classical`, the alpha deployment's ECDSA alone.
    Classical,
    /// The key an attestation binds once this enclave's own checks, on this platform, pass.
    Attested(PeerChecks),
    /// A key a test fixes.
    #[cfg(test)]
    Fixed(PqPublicKey),
}

impl OperatorKeys {
    /// The key whose id `[standby].pq_key_id` names: a `--standby` node's.
    pub(crate) fn named(id: B256) -> Self {
        Self { source: Source::Named(id), held: None }
    }

    /// No key: frames verify by ECDSA alone, for a standby of the alpha deployment only
    /// (`[standby].alpha_classical`).
    pub(crate) fn classical() -> Self {
        Self { source: Source::Classical, held: None }
    }

    /// The key an attestation binds once `checks`, this enclave's provider, CPU models and platform,
    /// pass: a rotation-set member's.
    pub(crate) fn attested(checks: PeerChecks) -> Self {
        Self { source: Source::Attested(checks), held: None }
    }

    /// The key an attestation binds once a mock enclave's checks pass: a mock member's, as the rotation
    /// scenarios run them.
    #[cfg(test)]
    pub(crate) fn mock_attested() -> Self {
        let platform = crate::tee::sealing::Platform { launch_digest: [0; 48], policy: 0, tcb: 0 };
        Self::attested((TeeProvider::Mock, Vec::new(), platform))
    }

    /// `key`, whatever the operator serves: for tests whose subject is not the key's source.
    #[cfg(test)]
    pub(crate) fn fixed(key: PqPublicKey) -> Self {
        Self { source: Source::Fixed(key), held: None }
    }

    /// The identity `followed`'s frames must be signed by: its enclave and the ML-DSA key this source
    /// takes for it.
    /// Error cases:
    /// - the operator's attestation cannot be read or parsed, or serves no ML-DSA key
    /// - by name: the served key's id is not `[standby].pq_key_id`, or the bundle does not bind it to the
    ///   followed enclave
    /// - by attestation: a check fails (see `attested_key`)
    pub(crate) async fn signer(&mut self, cfg: &NodeConfig, followed: &Followed) -> anyhow::Result<Signer> {
        let key = match &self.source {
            Source::Classical => return Ok(Signer::classical_only(followed.enclave.0)),
            Source::Named(id) => named_key(followed, *id).await?,
            Source::Attested(checks) => match &self.held {
                Some((origin, enclave, key)) if *origin == followed.origin && *enclave == followed.enclave => {
                    key.clone()
                }
                _ => {
                    let key = attested_key(cfg, checks, followed).await?;
                    self.held = Some((followed.origin.clone(), followed.enclave, key.clone()));
                    key
                }
            },
            #[cfg(test)]
            Source::Fixed(key) => key.clone(),
        };
        Ok(Signer::hybrid(followed.enclave.0, key))
    }
}

/// The key `followed`'s attestation serves, once its id is `id` and the bundle binds it to the followed
/// enclave.
/// Error cases:
/// - see `OperatorKeys::signer`
async fn named_key(followed: &Followed, id: B256) -> anyhow::Result<PqPublicKey> {
    let (_, bundle) = served(followed).await?;
    let key = bundle.pq_public_key.context("the operator's attestation binds no ML-DSA key")?;
    ensure!(
        key.key_id() == id.0,
        "the operator serves ML-DSA key 0x{}, not [standby].pq_key_id {id}: pin the id from the operator's verified \
         attestation",
        hex::encode(key.key_id())
    );
    Ok(key)
}

/// The key `followed`'s attestation binds, once this enclave's checks on its platform, `checks`, pass
/// (`checked_key`), at the host's time, which the registry naming the release bounds, and with the
/// release one the registry's timelock approved or installed, read through the custody quorum (`owned`).
/// Error cases:
/// - see `checked_key`
/// - the node has no `[log_heads]`, the chain cannot be read, or no candidate owns the release the quote
///   proves
async fn attested_key(cfg: &NodeConfig, checks: &PeerChecks, followed: &Followed) -> anyhow::Result<PqPublicKey> {
    let approve = async |release: Release| {
        let log_heads = cfg.log_heads.as_ref().context("a member's checks read the chain through [log_heads]")?;
        let chain = StandbyReader::connect_named(&cfg.custody, log_heads.contract, "operator_key")?;
        let vault: Address = cfg.custody.vault.parse().context("custody.vault")?;
        owned(&chain, (cfg.custody.chain_id, vault), &release).await
    };
    checked_key(checks, followed, (crate::clock::now_ms() / 1000, None), approve).await
}

/// The key `followed`'s attestation binds, once `checks`, this enclave's provider, CPU models and
/// platform, pass: the quote binds the bundle under that provider and those models, its chain to the
/// vendor roots, and `root_pem` in tests, valid at `now_secs`, and runs under the platform's guest
/// policy, and on hardware `approve` takes the release it proves. A mock quote proves no release.
/// Error cases:
/// - the attestation or its collateral cannot be read, or the bundle names another enclave or binds no
///   ML-DSA key
/// - the quote is another provider's, does not verify, or binds another bundle (see `evidence::verify`),
///   or runs under another guest policy
/// - `approve` refuses the release
async fn checked_key(
    checks: &PeerChecks,
    followed: &Followed,
    (now_secs, root_pem): (i64, Option<&str>),
    approve: impl AsyncFnOnce(Release) -> anyhow::Result<()>,
) -> anyhow::Result<PqPublicKey> {
    let (attestation, bundle) = served(followed).await?;
    // `/v1/attestation` writes the quote as `0x` hex, and a handover's evidence carries it bare.
    let quote_hex = attestation.quote.trim_start_matches("0x");
    let quote = hex::decode(quote_hex).context("the attestation's quote")?;
    let (provider, cpu_models, platform) = checks;
    let report_data = bundle.report_data();
    match provider {
        // A mock quote proves no measurement, so there is no release to check.
        TeeProvider::Mock => ensure!(
            attestation.provider == "mock" && quote == [MOCK_QUOTE_MARKER, &report_data[..]].concat(),
            "the operator's mock quote binds another bundle"
        ),
        TeeProvider::ConfigfsTsm => {
            let collateral = fetch(followed, "/v1/attestation/collateral").await?;
            let collateral = String::from_utf8(collateral).context("the operator's collateral is not text")?;
            let evidence = Evidence::served(attestation.provider.clone(), quote_hex.to_owned(), Some(collateral));
            let peer = evidence::verify(*provider, cpu_models, &evidence, &report_data, Some(now_secs), root_pem)?;
            same_policy(platform, &peer)?;
            approve(Release { launch_digest: peer.launch_digest, config_sha256: bundle.config_sha256 }).await?;
        }
    }
    bundle.pq_public_key.context("the operator's attestation binds no ML-DSA key")
}

/// Requires `release` to belong to a candidate, at the latest block of `chain` a strict majority of the
/// custody providers agrees on, for the vault `vault` on `chain_id`: only the registry's timelock, by
/// approving or installing a release, or its deployment makes one belong, and it then belongs for good,
/// so the release holding the keys counts whichever member's turn the registry names.
/// Error cases:
/// - the providers have no quorum, a read fails, or no candidate owns the release
async fn owned(chain: &impl StandbyChain, (chain_id, vault): (u64, Address), release: &Release) -> anyhow::Result<()> {
    let block = chain.latest().await?;
    let domain = StandbyDomain::at(&block, chain_id, vault).await?;
    let id = B256::from(release.id());
    if release_owner(&block, &domain, id).await?.is_none() {
        bail!("the operator's quote proves release {id}, which the registry's timelock never approved or installed");
    }
    Ok(())
}

/// The attestation `followed` serves, and its bundle, which must name the followed enclave.
/// Error cases:
/// - the read fails or is over `MAX_BYTES`, the attestation does not parse, its bundle does not decode
///   with the key it serves, or names another enclave
async fn served(followed: &Followed) -> anyhow::Result<(Attestation, AttestationBundle)> {
    let body = fetch(followed, "/v1/attestation").await?;
    let attestation: Attestation =
        serde_json::from_slice(&body).context("the operator's attestation does not parse")?;
    let key = attestation.pq_public_key.as_deref().map(PqPublicKey::from_base64).transpose();
    let key = key.context("the operator's attestation serves a malformed ML-DSA-65 key")?;
    let bundle = hex::decode(attestation.bundle.trim_start_matches("0x")).context("the attestation's bundle")?;
    let bundle = AttestationBundle::decode(&bundle, key).context("the operator's attestation bundle")?;
    ensure!(
        bundle.enclave_address == followed.enclave.0,
        "the operator's attestation names the enclave 0x{}, not the followed {}",
        hex::encode(bundle.enclave_address),
        followed.enclave
    );
    Ok((attestation, bundle))
}

/// The body `followed` serves at `path`.
/// Error cases:
/// - the request fails, times out, answers other than 200, or carries more than `MAX_BYTES`
async fn fetch(followed: &Followed, path: &str) -> anyhow::Result<Vec<u8>> {
    let client = node_client(followed.danger_accept_invalid_certs, FETCH_TIMEOUT)?;
    let url = format!("{}{path}", followed.origin.trim_end_matches('/'));
    let mut response = client.get(&url).send().await.with_context(|| format!("reading {url}"))?;
    ensure!(response.status().is_success(), "{url} answered {}", response.status());
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.with_context(|| format!("reading {url}"))? {
        ensure!(body.len() + chunk.len() <= MAX_BYTES, "{url} answered more than {MAX_BYTES} bytes");
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests;
