//! Vouching for a standby key. The member's enclave quotes over report data binding the standby key,
//! its ML-DSA-65 key's id, its TLS key's hash, the candidate, its release, the deployment and the
//! purpose `engine.standby.v2`, with a nonce and an expiry (`request`). An attested enclave that holds
//! the vault's signer key, or a standby key the schedule lists as promotable, verifies that quote as a
//! handover's predecessor
//! verifies a successor's, checks the candidate's registration through the custody quorum, and signs
//! the schedule's vouch digest with both halves of its pair (`answer`), which the candidate registers with the
//! key (`StandbyRegistration`). The digest names the standby key's ML-DSA-65 key's id and the code hashes of
//! that key's blob halves, which the voucher rebuilds from the attested key (`engine_wire::pq_blob`) and the
//! schedule reads from the key store its registration stores the blob in, so neither half pairs the key's
//! address with another ML-DSA-65 key or blob. The member-to-member transport carries both messages. The
//! operator's enclave checks the same quote (`admit`) to take the member's statuses: on the attested key until
//! the key is registered, and on both halves of a registered key once it holds the ML-DSA key the quote binds.

use std::time::Duration;

use alloy::primitives::{Address, B256, FixedBytes, U256, keccak256};
use alloy::sol_types::SolValue;
use anyhow::{Context, bail, ensure};
use engine_core::eip712::Signature;
use engine_core::types::{AccountId, Millis};
use engine_verify::CpuModel;
use engine_wire::{PqPublicKey, Signer, verify_hybrid};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tracing::info;

use crate::config::TeeProvider;
use crate::handover::evidence::{self, CollateralCache, Evidence, Quoting, same_policy};
use crate::handover::padded;
use crate::standby_key::StandbyKeys;
use crate::standby_key::chain::{StandbyChain, StandbyDomain, vouch_view};
use crate::tee::sealing::{Platform, Release};
use crate::tee::{Attestor, EnclaveKey, HybridSignature, SignerPair};
use crate::trusted_time::TrustedClock;

/// The purpose the standby key's attestation binds: from v2, with the ML-DSA-65 key's id.
const PURPOSE: &[u8] = b"engine.standby.v2";
/// The domain the schedule's vouch digest hashes first, as `StandbyCheck.STANDBY_VOUCH_DOMAIN` declares it
/// before hashing: from v2, naming the standby key's ML-DSA-65 key and its blob's code hashes.
const VOUCH_DOMAIN: &[u8] = b"engine.standby-vouch.v2";
/// The furthest past trusted time a vouch's expiry may lie: one hour, so a vouch a registration has
/// not used soon is dead.
pub(crate) const MAX_VOUCH_LIFETIME: Duration = Duration::from_secs(60 * 60);
/// The expiry a request asks for past the time trusted time has reached: half the bound, so a voucher
/// whose trusted time runs behind the requester's still signs.
const REQUEST_LIFETIME: Duration = Duration::from_secs(30 * 60);

/// A request for a vouch: the standby key, what its attestation binds, and the quote.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub(crate) struct VouchRequest {
    /// The candidate the key is for.
    pub candidate: AccountId,
    /// The standby key's address.
    pub key: AccountId,
    /// The standby key's ML-DSA-65 public key, standard base64, whose id the quote binds.
    pub pq_public_key: String,
    /// The SHA-256 of the TLS key's DER SubjectPublicKeyInfo.
    pub tls_public_key_sha256: B256,
    /// The release's launch measurement, which the quote proves.
    pub launch_digest: FixedBytes<48>,
    /// The SHA-256 of the config the release runs.
    pub config_sha256: B256,
    pub nonce: u64,
    /// The vouch's expiry, in Unix seconds.
    pub expiry: u64,
    /// The member's quote over the request's report data.
    pub evidence: Evidence,
}

impl VouchRequest {
    /// When it was quoted, in Unix seconds: `REQUEST_LIFETIME` before the expiry its quote binds.
    pub(crate) fn quoted_at(&self) -> u64 {
        self.expiry.saturating_sub(REQUEST_LIFETIME.as_secs())
    }
}

/// A vouch: the schedule's vouch digest for the request, signed with both halves of the voucher's pair.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub(crate) struct VouchReply {
    /// The key that signed: the vault's signer, or a standby key the schedule lists as promotable.
    pub voucher: AccountId,
    /// The voucher's ML-DSA-65 public key, standard base64, whose id the vault or the schedule records for it.
    pub voucher_pq_public_key: String,
    /// 65-byte `r || s || v` over the digest, with no message prefix.
    pub vouch: Signature,
    /// The ML-DSA-65 signature over `engine.hybrid.v1 ‖ digest`, standard base64.
    pub pq_vouch: String,
}

/// A standby key pair as a vouch names it: the key's address, its ML-DSA-65 key's PQ key id, and the code hashes
/// of that key's blob halves.
pub(super) struct Pair {
    pub key: AccountId,
    pub pq_key_id: [u8; 32],
    pub code_hashes: [[u8; 32]; 2],
}

/// What the candidate registers with the schedule once a vouch for its standby key arrives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StandbyRegistration {
    pub key: AccountId,
    /// The standby key's ML-DSA-65 public key, whose blob the registration stores.
    pub pq_public_key: PqPublicKey,
    /// The code hashes of that key's blob halves, which the vouch names and the key store must record.
    pub code_hashes: [[u8; 32]; 2],
    pub nonce: u64,
    pub expiry: u64,
    pub vouch: Signature,
    /// The ML-DSA-65 half of the vouch.
    pub pq_vouch: Vec<u8>,
    /// The voucher's pair: its address and its ML-DSA-65 key's PQ key id, which the schedule must hold for it.
    pub voucher: SignerPair,
}

/// What a vouching enclave answers with.
pub(crate) struct Voucher<'a, C> {
    /// This enclave's attestation, which takes peers of its own kind only.
    pub provider: TeeProvider,
    /// The CPU models a peer's quote may come from, each at its own minimum TCB.
    pub cpu_models: &'a [CpuModel],
    /// This release's platform, whose policy a peer's must match.
    pub platform: Platform,
    pub trusted: &'a TrustedClock,
    pub chain: &'a C,
    pub domain: StandbyDomain,
    /// The enclave's turn signing key, which vouches while the vault names it.
    pub signer: Option<&'a EnclaveKey>,
    /// The enclave's standby keys, which vouch while the schedule lists them as promotable.
    pub standby: Option<&'a StandbyKeys>,
}

impl StandbyRegistration {
    /// The registration `reply` vouches for, once both halves of its vouch verify over the digest of
    /// `request` in `domain` under the voucher's pair it names: ECDSA recovers the voucher, and ML-DSA-65
    /// verifies under the voucher's ML-DSA-65 key. Whether the schedule takes that pair as a voucher is
    /// the caller's to read (`chain::may_vouch`).
    /// Error cases:
    /// - either ML-DSA-65 key is not 1,952 bytes of base64
    /// - either half of the vouch does not verify under the voucher's pair
    pub(crate) fn new(domain: &StandbyDomain, request: &VouchRequest, reply: &VouchReply) -> anyhow::Result<Self> {
        let pq_public_key = PqPublicKey::from_base64(&request.pq_public_key)
            .map_err(|e| anyhow::anyhow!("the standby key's ML-DSA-65 key: {e}"))?;
        let voucher_pq = PqPublicKey::from_base64(&reply.voucher_pq_public_key)
            .map_err(|e| anyhow::anyhow!("the voucher's ML-DSA-65 key: {e}"))?;
        let pair = request_pair(request, &pq_public_key);
        let digest = request_digest(domain, request, &pair);
        let voucher = Signer::hybrid(reply.voucher.0, voucher_pq.clone());
        verify_hybrid(&voucher, &digest, &reply.vouch.to_string(), Some(&reply.pq_vouch))
            .map_err(|e| anyhow::anyhow!("the vouch is not its voucher {}'s: {e}", reply.voucher))?;
        let pq_vouch = engine_wire::decode_pq_signature(&reply.pq_vouch)
            .map_err(|e| anyhow::anyhow!("the vouch's ML-DSA-65 half: {e}"))?;
        Ok(Self {
            key: request.key,
            pq_public_key,
            code_hashes: pair.code_hashes,
            nonce: request.nonce,
            expiry: request.expiry,
            vouch: reply.vouch,
            pq_vouch,
            voucher: SignerPair { address: reply.voucher, pq_key_id: B256::from(voucher_pq.key_id()) },
        })
    }
}

/// A request for a vouch for `keys` as `candidate`'s standby keys in `domain`, quoted by `attestor`,
/// with a fresh nonce and an expiry `REQUEST_LIFETIME` past `now_ms`, the time trusted time has
/// reached.
/// Error cases:
/// - `now_ms` is before the epoch, or the RNG fails
/// - the attestor cannot quote, or a hardware quote's collateral cannot be fetched
pub(crate) async fn request(
    quoting: &Quoting<'_>,
    attestor: &dyn Attestor,
    keys: &StandbyKeys,
    domain: &StandbyDomain,
    candidate: AccountId,
    now_ms: Millis,
) -> anyhow::Result<VouchRequest> {
    request_with((quoting, attestor, None), keys, domain, candidate, now_ms).await
}

/// `request`, a hardware quote's collateral fetched afresh into `collateral`, when given, where a later step reuses
/// it (`evidence::produce_renewing`).
/// Error cases:
/// - see `request`
pub(crate) async fn request_with(
    (quoting, attestor, collateral): (&Quoting<'_>, &dyn Attestor, Option<&CollateralCache>),
    keys: &StandbyKeys,
    domain: &StandbyDomain,
    candidate: AccountId,
    now_ms: Millis,
) -> anyhow::Result<VouchRequest> {
    let mut nonce = [0u8; 8];
    SystemRandom::new().fill(&mut nonce).map_err(|_| anyhow::anyhow!("the RNG failed"))?;
    let now = u64::try_from(now_ms / 1000).context("a time before the epoch")?;
    let bound = (u64::from_be_bytes(nonce), now + REQUEST_LIFETIME.as_secs());
    quoted((quoting, attestor, collateral), keys, domain, candidate, bound).await
}

/// A request for a vouch for `keys` with `nonce` and `expiry`, quoted by `attestor`, its collateral fetched afresh
/// into `collateral` when given.
/// Error cases:
/// - the attestor cannot quote, or a hardware quote's collateral cannot be fetched
pub(super) async fn quoted(
    (quoting, attestor, collateral): (&Quoting<'_>, &dyn Attestor, Option<&CollateralCache>),
    keys: &StandbyKeys,
    domain: &StandbyDomain,
    candidate: AccountId,
    (nonce, expiry): (u64, u64),
) -> anyhow::Result<VouchRequest> {
    let (release, tls) = (keys.release(), keys.tls_public_key_sha256());
    let key = (keys.address(), keys.pq_public_key().key_id());
    let bound = report_data(domain, candidate, key, &tls, &release, nonce, expiry);
    let platform = keys.platform();
    let evidence = match collateral {
        Some(collateral) => evidence::produce_renewing(quoting, attestor, &platform, bound, collateral).await?,
        None => evidence::produce(quoting, attestor, &platform, bound).await?,
    };
    Ok(VouchRequest {
        candidate,
        key: keys.address(),
        pq_public_key: keys.pq_public_key().to_base64(),
        tls_public_key_sha256: B256::from(tls),
        launch_digest: FixedBytes(release.launch_digest),
        config_sha256: B256::from(release.config_sha256),
        nonce,
        expiry,
        evidence,
    })
}

/// Vouches for `request`'s standby key: its expiry lies after trusted time's upper bound and within
/// `MAX_VOUCH_LIFETIME` of its lower bound; its quote binds the request's report data at trusted
/// time from a CPU model the voucher lists at that model's minimum TCB, proves the request's
/// measurement, and runs under this release's policy; and, at the latest agreed block, the candidate
/// is registered on the release the quote proves, approved for it. Signs with both halves of the vault's
/// signer key pair while this enclave holds it, else of its standby key pair while the schedule lists it as
/// promotable, over the vouch digest naming the standby key's ML-DSA-65 key's id and the code hashes of its
/// blob, which it rebuilds from the key the quote binds.
/// Error cases:
/// - no trusted time sample, or any of those checks fails
/// - the chain cannot be read
/// - this enclave holds neither the vault's signer key nor a promotable standby key, or AWS-LC fails to sign
pub(crate) async fn answer<C: StandbyChain>(
    request: &VouchRequest,
    voucher: &Voucher<'_, C>,
) -> anyhow::Result<VouchReply> {
    let earliest = voucher.trusted.reached_ms().context("no trusted time sample to check the expiry at")?;
    let latest = voucher.trusted.since_sample_ms().context("no trusted time sample to check the expiry at")?;
    let expiry_ms = Millis::try_from(request.expiry).ok().and_then(|s| s.checked_mul(1000));
    let expiry_ms = expiry_ms.context("the expiry is out of range")?;
    ensure!(expiry_ms > latest, "the vouch would expire at {} s, which trusted time may have reached", request.expiry);
    let lifetime_ms = Millis::try_from(MAX_VOUCH_LIFETIME.as_millis()).expect("an hour fits in milliseconds");
    ensure!(
        expiry_ms <= earliest.saturating_add(lifetime_ms),
        "the vouch would expire at {} s, more than {} s past trusted time",
        request.expiry,
        MAX_VOUCH_LIFETIME.as_secs()
    );
    let domain = &voucher.domain;
    let (release, standby) =
        admit(request, domain, (voucher.provider, voucher.cpu_models, &voucher.platform), latest / 1000)?;
    let own = voucher.standby.map(StandbyKeys::address);
    let view = vouch_view(voucher.chain, domain, request.candidate, own).await?;
    let registered = view.release.with_context(|| format!("candidate {} is not registered", request.candidate))?;
    ensure!(
        registered.0 == release.id(),
        "the quote proves release 0x{}, not candidate {}'s registered release {registered}",
        hex::encode(release.id()),
        request.candidate
    );
    ensure!(view.approved, "the timelock has not approved release {registered} for candidate {}", request.candidate);
    let pq = standby.pq_key().context("an admitted standby key carries its ML-DSA-65 key")?;
    let digest = request_digest(domain, request, &request_pair(request, pq));
    let (address, key, signed) = if let Some(signer) =
        voucher.signer.filter(|signer| AccountId(signer.address()) == view.signer)
    {
        (view.signer, signer.pq_public_key(), signer.sign_hybrid(digest)?)
    } else if let Some(own) = voucher.standby.filter(|_| view.own_promotable) {
        (own.address(), own.pq_public_key(), own.sign_hybrid(digest)?)
    } else {
        bail!("this enclave holds neither the vault's signer key nor a standby key the schedule lists as promotable");
    };
    let reply = reply(address, key, signed)?;
    info!(candidate = %request.candidate, key = %request.key, voucher = %reply.voucher, "vouched for a standby key");
    Ok(reply)
}

/// The release `request`'s quote proves, and the standby key's hybrid identity it binds, once the quote
/// binds the request's report data in `domain` at `at_secs` (Unix seconds) from one of `cpu_models` at
/// that model's minimum TCB, proves the request's measurement, and runs under `platform`'s policy, as a
/// handover's predecessor checks a successor's.
/// Error cases:
/// - the ML-DSA-65 key is not 1,952 bytes of base64
/// - the quote does not verify, comes from an unlisted model or below its model's minimum, proves
///   another measurement, or runs under another policy
pub(crate) fn admit(
    request: &VouchRequest,
    domain: &StandbyDomain,
    (provider, cpu_models, platform): (TeeProvider, &[CpuModel], &Platform),
    at_secs: i64,
) -> anyhow::Result<(Release, Signer)> {
    let release = Release { launch_digest: request.launch_digest.0, config_sha256: request.config_sha256.0 };
    let tls = request.tls_public_key_sha256.0;
    let pq = PqPublicKey::from_base64(&request.pq_public_key)
        .map_err(|e| anyhow::anyhow!("the standby key's ML-DSA-65 key: {e}"))?;
    let key = (request.key, pq.key_id());
    let bound = report_data(domain, request.candidate, key, &tls, &release, request.nonce, request.expiry);
    let peer = evidence::verify(provider, cpu_models, &request.evidence, &bound, Some(at_secs), None)?;
    ensure!(
        peer.launch_digest == release.launch_digest,
        "the quote proves measurement 0x{}, not the request's",
        hex::encode(peer.launch_digest)
    );
    same_policy(platform, &peer)?;
    Ok((release, Signer::hybrid(request.key.0, pq)))
}

/// The report data a standby key's quote binds: the purpose, the deployment, the candidate, the key and
/// its ML-DSA-65 key's id, its TLS key's hash, the release, the nonce and the expiry, every field
/// fixed-length.
pub(super) fn report_data(
    domain: &StandbyDomain,
    candidate: AccountId,
    (key, pq_key_id): (AccountId, [u8; 32]),
    tls_public_key_sha256: &[u8; 32],
    release: &Release,
    nonce: u64,
    expiry: u64,
) -> [u8; 64] {
    let mut hash = Sha256::new();
    hash.update(PURPOSE);
    hash.update(domain.chain_id.to_be_bytes());
    hash.update(domain.vault);
    hash.update(domain.registry);
    hash.update(candidate.0);
    hash.update(key.0);
    hash.update(pq_key_id);
    hash.update(tls_public_key_sha256);
    hash.update(release.launch_digest);
    hash.update(release.config_sha256);
    hash.update(nonce.to_be_bytes());
    hash.update(expiry.to_be_bytes());
    padded(hash.finalize().into())
}

/// The reply of the voucher `address`, whose ML-DSA-65 key is `key`, with its hybrid signature `signed`.
/// Error cases:
/// - the ECDSA half is not 65 bytes of hex, which the enclave's signer never writes
fn reply(address: AccountId, key: &PqPublicKey, signed: HybridSignature) -> anyhow::Result<VouchReply> {
    Ok(VouchReply {
        voucher: address,
        voucher_pq_public_key: key.to_base64(),
        vouch: signed.ecdsa.parse().context("the vouch's ECDSA half")?,
        pq_vouch: signed.pq,
    })
}

/// `request`'s standby key pair, whose ML-DSA-65 key is `pq`: its PQ key id and the code hashes of its blob, rebuilt
/// from the key.
fn request_pair(request: &VouchRequest, pq: &PqPublicKey) -> Pair {
    Pair { key: request.key, pq_key_id: pq.key_id(), code_hashes: engine_wire::pq_blob::code_hashes(pq) }
}

/// The schedule's vouch digest for `request`'s standby key `pair` in `domain`, under the release the request's quote
/// proves.
fn request_digest(domain: &StandbyDomain, request: &VouchRequest, pair: &Pair) -> [u8; 32] {
    let release = Release { launch_digest: request.launch_digest.0, config_sha256: request.config_sha256.0 };
    vouch_digest(domain, request.candidate, pair, release.id(), request.nonce, request.expiry)
}

/// `StandbyCheck.vouchDigest(StandbyVouch(candidate, key, pqKeyId, codeHash0, codeHash1, release, nonce, expiry))`
/// for `pair`, in `domain`.
pub(super) fn vouch_digest(
    domain: &StandbyDomain,
    candidate: AccountId,
    pair: &Pair,
    release: [u8; 32],
    nonce: u64,
    expiry: u64,
) -> [u8; 32] {
    let deployment = (keccak256(VOUCH_DOMAIN), U256::from(domain.chain_id), domain.vault, domain.registry);
    let vouched = (
        domain.schedule,
        Address::from(candidate.0),
        Address::from(pair.key.0),
        B256::from(pair.pq_key_id),
        B256::from(pair.code_hashes[0]),
        B256::from(pair.code_hashes[1]),
        B256::from(release),
        nonce,
        expiry,
    );
    keccak256([deployment.abi_encode(), vouched.abi_encode()].concat()).0
}

/// The operator's vouching for candidates' standby keys, over its API (`POST /v1/standby/vouch`):
/// with the vault's signer key, which only the operator in effect's enclave holds, so it vouches for
/// the first members before rotation is on.
pub(crate) struct Service<C> {
    pub provider: TeeProvider,
    pub cpu_models: Vec<CpuModel>,
    pub platform: Platform,
    pub trusted: TrustedClock,
    pub chain: C,
    /// The chain and the vault, whose registry and schedule the first vouch reads.
    pub deployment: (u64, Address),
    pub signer: std::sync::Arc<EnclaveKey>,
    domain: tokio::sync::OnceCell<StandbyDomain>,
}

impl<C: StandbyChain> Service<C> {
    /// Vouching with `signer` over `chain`.
    pub(crate) fn new(
        (provider, cpu_models, platform): (TeeProvider, Vec<CpuModel>, Platform),
        trusted: TrustedClock,
        chain: C,
        deployment: (u64, Address),
        signer: std::sync::Arc<EnclaveKey>,
    ) -> Self {
        let domain = tokio::sync::OnceCell::new();
        Self { provider, cpu_models, platform, trusted, chain, deployment, signer, domain }
    }

    /// The vouch for `request` (see `answer`).
    /// Error cases:
    /// - the vault names no registry or the registry no schedule, or `answer` refuses
    pub(crate) async fn vouch(&self, request: &VouchRequest) -> anyhow::Result<VouchReply> {
        let (chain_id, vault) = self.deployment;
        let domain = *self.domain.get_or_try_init(|| StandbyDomain::read(&self.chain, chain_id, vault)).await?;
        let voucher = Voucher {
            provider: self.provider,
            cpu_models: &self.cpu_models,
            platform: self.platform,
            trusted: &self.trusted,
            chain: &self.chain,
            domain,
            signer: Some(self.signer.as_ref()),
            standby: None,
        };
        answer(request, &voucher).await
    }
}
