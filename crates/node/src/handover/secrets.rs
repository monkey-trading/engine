//! Moving the delivered secrets with an approved upgrade. Reading the vault can take a delivered key,
//! so the new release asks for them before anything else, and the running release, which can read
//! the vault, checks that the vault names the asker. Sequencing does not stop: the keys follow in
//! their own handover, once the new release can read the vault for itself.
//!
//! The new release cannot check who answers, since it cannot read the vault yet, so it trusts no
//! answer on the answerer's word: the bundle keeps the operator's signature, which must be the key
//! its own attested config names. A host that answers with an enclave of its own can only replay an
//! older bundle that key signed, as restoring an older sealed file can (`tee::secrets`). A bundle
//! signed before a rotation that config does not reflect is refused, and the operator delivers again.
//!
//! An election moves nothing. While the registry has rotation on, the vault's release changes only by
//! election or promotion, and the operator it names brings its own vendor accounts and provider keys
//! (#359): the running release refuses, and the elected enclave holds its own bundle.

use anyhow::{Context, bail};
use engine_core::auth::Operator;
use sha2::{Digest as _, Sha256};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tracing::info;

use crate::config::{NamedSecret, NodeConfig};
use crate::handover::evidence::{self, CollateralCache, Quoting};
use crate::handover::signatures::{Signed, signed};
use crate::handover::{
    CHALLENGE_TIMEOUT, Challenge, Format, MESSAGE_TIMEOUT, OneTimeKey, REPLY_TIMEOUT, Reply, Request, Requester,
    Signatures, padded, receive, requested_key_set, send,
};
use crate::log::CheckpointDomain;
use crate::secrets::SignedBundle;
use crate::tee::Attestor;
use crate::tee::sealing::Sealer;

/// The running release's bundle carries the operator's ECDSA signature alone, which this release, whose config names
/// the operator's ML-DSA-65 key, does not take: the first release to name the key needs a bundle delivered afresh.
#[derive(Debug)]
pub(crate) struct ClassicalBundle;

impl std::fmt::Display for ClassicalBundle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(CLASSICAL_BUNDLE)
    }
}

impl std::error::Error for ClassicalBundle {}

/// What the operator does when the running release's bundle is signed with ECDSA alone.
pub(crate) const CLASSICAL_BUNDLE: &str = "the running release's secrets bundle is signed with the ECDSA key alone, \
     and this release's config names the operator's ML-DSA-65 key: deliver the bundle again, signed with both \
     halves, with `engine admin deliver-secrets --pq-key-file`";

/// The report data a new release's request for the secrets binds, under its own tag, so a host cannot
/// turn it into a request for the keys, which would stop sequencing, or the reverse.
pub(super) fn request_report_data(
    domain: CheckpointDomain,
    challenge: &[u8; 32],
    public_key: &[u8],
    config_sha256: &[u8; 32],
) -> [u8; 64] {
    request_report_data_in(Format::XWing, domain, challenge, public_key, config_sha256)
}

/// `request_report_data` in `format`, under its tag.
pub(super) fn request_report_data_in(
    format: Format,
    domain: CheckpointDomain,
    challenge: &[u8; 32],
    public_key: &[u8],
    config_sha256: &[u8; 32],
) -> [u8; 64] {
    let mut hash = Sha256::new();
    hash.update(format.secrets_request_tag());
    hash.update(domain.chain_id.to_be_bytes());
    hash.update(domain.vault.0);
    hash.update(challenge);
    hash.update(public_key);
    hash.update(config_sha256);
    padded(hash.finalize().into())
}

/// The report data the running release's quote binds: the request it answers, and what it sent.
pub(super) fn reply_report_data(
    domain: CheckpointDomain,
    request: &[u8; 64],
    encapped_key: &[u8],
    ciphertext: &[u8],
) -> [u8; 64] {
    reply_report_data_in(Format::XWing, domain, request, encapped_key, ciphertext)
}

/// `reply_report_data` in `format`, under its tag.
pub(super) fn reply_report_data_in(
    format: Format,
    domain: CheckpointDomain,
    request: &[u8; 64],
    encapped_key: &[u8],
    ciphertext: &[u8],
) -> [u8; 64] {
    let mut hash = Sha256::new();
    hash.update(format.secrets_tag());
    hash.update(domain.chain_id.to_be_bytes());
    hash.update(domain.vault.0);
    hash.update(request);
    hash.update(Sha256::digest([encapped_key, ciphertext].concat()));
    padded(hash.finalize().into())
}

/// HPKE's `info` for a moved bundle.
pub(super) fn hpke_info(domain: CheckpointDomain) -> Vec<u8> {
    hpke_info_in(Format::XWing, domain)
}

/// `hpke_info` in `format`.
pub(super) fn hpke_info_in(format: Format, domain: CheckpointDomain) -> Vec<u8> {
    [format.secrets_tag(), &domain.chain_id.to_be_bytes(), &domain.vault.0].concat()
}

/// This release's secrets, from the release whose handover listener is at `address`: the bundle the
/// operator signed, whole, which may hold more than this config reads. The request is signed with the
/// standby key of `requester`, hybrid, with its admission, which the running release requires (`admit`), or
/// with its ECDSA half alone to a release from before hybrid signatures (`signatures`).
/// Error cases:
/// - the predecessor cannot be reached in time or refuses, or its quote does not bind what it sent
/// - what it sent does not decrypt, is not signed by `operator`, or fails `Bundle::check_values`
pub(crate) async fn fetch_secrets(
    cfg: &NodeConfig,
    address: &str,
    (sealer, attestor, requester): (&dyn Sealer, &dyn Attestor, Option<&Requester>),
    operator: Operator,
    named: &[NamedSecret],
) -> anyhow::Result<SignedBundle> {
    let domain = CheckpointDomain { chain_id: cfg.custody.chain_id, vault: cfg.custody.vault.parse()? };
    let platform = sealer.platform()?;
    // The collateral comes first: the predecessor gives the request a few seconds from its challenge.
    let (quoting, collateral) = (Quoting::from(&cfg.tee), CollateralCache::new(evidence::PREFETCH_REUSE));
    let collateral = evidence::prefetch(&quoting, attestor, &platform, &collateral).await?;
    let mut stream = timeout(MESSAGE_TIMEOUT, TcpStream::connect(address))
        .await
        .context("connecting to the predecessor timed out")?
        .with_context(|| format!("connecting to the predecessor at {address}"))?;
    let challenge: Challenge = timeout(CHALLENGE_TIMEOUT, receive(&mut stream))
        .await
        .context("the predecessor sent no challenge in time")??;
    let format = Format::of_holder(challenge.kem)?;
    let key_set = requested_key_set(challenge.key_set)?;
    let signatures = Signatures::of_holder(challenge.signatures)?;
    let reads_pq = challenge.admission_pq;
    let (secret, public) = OneTimeKey::generate(format);
    // A holder from before the standby check reads neither field, and refuses a request with one.
    let requester = requester.filter(|_| challenge.standby);
    let challenge: [u8; 32] = hex::decode(&challenge.nonce)
        .ok()
        .and_then(|nonce| nonce.try_into().ok())
        .context("the predecessor's challenge is not 32 bytes of hex")?;
    let request = request_report_data_in(format, domain, &challenge, &public, &cfg.file_sha256);
    let Signed { request, standby, standby_signature, admission } = signed(domain, request, requester, signatures)?;
    let admission = admission.map(|admission| admission.for_holder(reads_pq));
    let evidence = evidence::produce_with(&quoting, attestor, &platform, request, Some(&collateral)).await?;
    let message = Request {
        public_key: hex::encode(&public),
        kem: format.kem(),
        key_set,
        config_sha256: hex::encode(cfg.file_sha256),
        log_tip: None,
        tail: None,
        reads: String::new(),
        secrets_only: true,
        binding: None,
        signatures: signatures.named(),
        standby,
        standby_signature,
        admission,
        evidence,
    };
    send(&mut stream, &message).await?;
    let reply =
        timeout(REPLY_TIMEOUT, receive(&mut stream)).await.context("the predecessor did not answer in time")??;
    let (encapped_key, ciphertext, evidence) = match reply {
        Reply::Secrets { encapped_key, ciphertext, evidence } => (
            hex::decode(encapped_key).context("encapsulated key")?,
            hex::decode(ciphertext).context("ciphertext")?,
            evidence,
        ),
        Reply::Refused { reason } | Reply::Missed { reason, .. } => {
            let refusal = super::admission::refused(cfg, ("secrets", &reason), requester, signatures);
            return Err(signatures.refused(format.refused(refusal)));
        }
        Reply::Keys { .. } | Reply::Confirmed { .. } => {
            bail!("the predecessor answered a request for secrets with keys")
        }
    };
    // At the host's time, before trusted time runs: the operator's signature bounds what this accepts.
    let now = crate::clock::now_ms() / 1000;
    let bound = reply_report_data_in(format, domain, &request, &encapped_key, &ciphertext);
    evidence::verify(cfg.tee.provider, &cfg.tee.cpu_models, &evidence, &bound, Some(now), None)?;
    let plaintext = secret
        .open(&hpke_info_in(format, domain), &request, &encapped_key, &ciphertext)
        .context("the moved bundle does not decrypt")?;
    let signed = SignedBundle::from_bytes(&plaintext)?;
    if operator.pq_key_id.is_some() && !signed.carries_pq() {
        return Err(ClassicalBundle.into());
    }
    signed.check_signed_by(domain, &operator).context("the moved bundle is not this config's operator's")?;
    signed.bundle.check_values(named)?;
    info!(version = signed.bundle.version, "took the delivered secrets from the running release");
    format.warn_if_classical("secrets");
    signatures.warn_if_classical("secrets");
    Ok(signed)
}
