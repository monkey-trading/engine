//! Handing the enclave's keys, and the log's tail, to the next release. An upgrade changes the
//! launch measurement, and a config change the config hash, so the new release cannot open the
//! running release's sealed file; the running release hands it the keys instead, only once each
//! has attested the other and the vault's governance has made the new release its current one.
//! An election an operator registry names moves the vault's release at its effective time, and the
//! elected operator's enclave then takes the keys — and the final log segment — from the incumbent
//! whose handover endpoint the registry recorded (#44).
//!
//! The new release (the successor, `take`) connects to the running release's handover listener
//! (the predecessor, `Predecessor`), which answers with a fresh challenge, and sends a quote over
//! the challenge, a fresh HPKE (RFC 9180) public key for the X-Wing KEM, and its config's hash. The predecessor checks
//! the quote against the vendor's chain at trusted time; the release it proves, the measurement and
//! that config, against the vault's current release at custody finality, once the vault's
//! generation has folded it, as its checkpoint endpoint reads it and a strict majority of the custody
//! providers reads it at the same block (`quorum`); the chip's CPU model against `tee.cpu_models`, at
//! that model's own minimum TCB; and the guest policy against its own. It then stops sequencing,
//! takes its final checkpoint, seals the log's tail segment — the archive serves only completed
//! segments, and the API is already down when the successor could fetch it — and sends the keys, that
//! checkpoint, and the segment encrypted to the successor's key, with its own quote over the
//! ciphertext. The successor checks that quote, its CPU model included, opens the keys, accepts them
//! only if the vault already names their signing key, seals them for its own release, writes the
//! segment, requires the log to end at the handed-over checkpoint, and confirms by signing with the
//! handed-over key, on both halves (`signatures`); the predecessor, which stopped sequencing, then exits or, as a rotation-set
//! member, follows its successor, so the two never sign at once. A successor that follows the log
//! asks for the entries past its tip alone (`tail`). The successor serves
//! only once its log reaches the predecessor's final checkpoint (`node::keys::check_predecessor_head`)
//! and the vault names the key. It seals them in the vault's generation of its release, once that
//! generation has folded it (`folded_release`), and once the vault names the successor, no start
//! unseals the predecessor's copy, even if governance names that release again (`ensure_named`).
//!
//! The host carries the connection, so it can delay or drop it. It cannot read the keys, which only
//! the attested successor can decrypt; substitute another successor, since the vault names the
//! release and the quote proves it; replay an earlier request or confirmation, which bind another
//! connection's challenge; or forge the confirmation, which only the handed-over key signs, nor its
//! acknowledgement, which the predecessor signs with the same key. A predecessor that has stopped
//! keeps serving successors until one confirms, since the vault names the successor and its own copy
//! of the keys no longer opens; a successor that sees no acknowledgement keeps the keys sealed but
//! refuses to start, since the predecessor may still hold them. The successor checks the predecessor's
//! certificates at the host's time, before trusted time runs; an enclave the host runs can still only
//! hand over the key the vault already names. The segment it writes is hash-checked against the
//! listing the predecessor signed into its quote-bound message, and the log it forms must end at
//! the checkpoint inside the encrypted keys, so a host that swaps the segment bytes is caught before
//! the confirmation goes out.
//!
//! Delivered secrets are no part of the keys (`tee::secrets`). An approved upgrade moves them first,
//! with no stop, since reading the vault can already take a delivered key (`secrets`). An election
//! moves none: the elected operator's enclave brings its own, as #359 decides. Nor is a member's
//! certificate (`tee::certificates`), which no handover moves.
//!
//! The mock TEE's quotes and stand-in measurements prove nothing: two mock enclaves hand over to
//! each other for development only, and a real enclave never accepts a mock one.

use std::time::Duration;

use anyhow::{Context, ensure};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest as _, Sha256};
use sha3::{Digest as _, Keccak256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;

use crate::checkpoints::{CheckpointChain, CheckpointRpc, CurrentRelease, Observation, View};
use crate::config::NodeConfig;
use crate::log::CheckpointDomain;
use crate::tee::keys::KeySet;
use crate::tee::sealing::Release;
use crate::tee::{EnclaveKey, HybridSignature};

pub(crate) mod admission;
pub(crate) use admission::Requester;
pub(crate) mod assigned;
mod copy;
pub(crate) use copy::{Finalized, accepted_before, copy_start, replay_restored, sync_predecessor_log};
pub(crate) mod discovery;
pub(crate) mod evidence;
pub(crate) use evidence::{Evidence, same_policy};
pub(crate) mod hostname;
pub(crate) use hostname::check_operator_hostname;
pub(crate) mod kem;
pub(crate) use kem::{Format, KEM_ID, Kx, OneTimeKey, ensure_kem, ensure_requested_kem};
pub(crate) mod key_set;
pub(crate) use key_set::{KEY_SET_FORMAT, ensure_requested_key_set, requested_key_set};
mod predecessor;
#[cfg(test)]
pub(crate) use predecessor::checks::{tail_over, tail_room};
pub(crate) use predecessor::{DrainReply, Predecessor};
mod published;
pub(crate) use published::Published;
pub(crate) mod quorum;
pub(crate) mod secrets;
pub(crate) use secrets::fetch_secrets;
mod messages;
pub(crate) use messages::StandbySignature;
use messages::{Challenge, Confirm, Reply, Request};
pub(crate) mod signatures;
pub(crate) use signatures::{SIGNATURES, Signatures, ensure_requested_signatures};
#[cfg(test)]
pub(crate) mod stand_in;
mod successor;
#[cfg(test)]
pub(crate) use successor::take;
pub(crate) use successor::take_with;
pub(crate) mod tail;
pub(crate) mod turns;

/// A read-only client for the vault `[checkpoints]` reads, or `None` without `[checkpoints]`.
/// Error cases:
/// - `[checkpoints]` is set without EVM custody, or the vault address or RPC settings are malformed
pub(crate) fn vault_reader(cfg: &NodeConfig) -> anyhow::Result<Option<CheckpointRpc>> {
    let Some(checkpoints) = &cfg.checkpoints else { return Ok(None) };
    let evm = cfg.custody.evm.as_ref().context("[checkpoints] needs EVM custody")?;
    let domain = CheckpointDomain { chain_id: cfg.custody.chain_id, vault: cfg.custody.vault.parse()? };
    CheckpointRpc::read_only(checkpoints, domain, evm.usdc, evm.withdrawal_finality_tag, 0).map(Some)
}

/// The vault's current release, and its generation, at finality, once the generation has folded it
/// (see `folded_release`).
/// Error cases:
/// - the vault cannot be read, or its generation has not folded the release it names
pub(crate) async fn current_release(vault: &impl CheckpointChain) -> anyhow::Result<CurrentRelease> {
    let finalized = vault.observe(View::Finalized, &[]).await?;
    folded_release(vault, &finalized).await
}

/// The release the vault names at `at`, and its generation, once the generation has folded it: the
/// vault's `syncedRelease` is that release. A registry-driven change waits for `syncRelease` to raise
/// the generation, and a round trip back to a release no fold saw leave would keep the generation its
/// superseded sealed copy was made in, so keys are handed over and sealed only under a folded one.
/// Error cases:
/// - the vault cannot be read, or its generation has not folded the release it names
pub(crate) async fn folded_release(vault: &impl CheckpointChain, at: &Observation) -> anyhow::Result<CurrentRelease> {
    let current = vault.current_release(at).await?;
    if vault.reads_release_fold() {
        ensure!(
            vault.synced_release(at).await? == current.id,
            "the vault has not folded the change to release 0x{} into its generation: anyone may call syncRelease",
            hex::encode(current.id)
        );
    }
    Ok(current)
}

/// The generation of `current`, once it is `release`: governance names one release at a time, so
/// an approved upgrade or config change supersedes the release before it, and naming a release
/// again starts a new generation.
/// Error cases:
/// - `current` is another release
pub(crate) fn ensure_named(current: CurrentRelease, release: &Release) -> anyhow::Result<u64> {
    ensure!(
        current.id == release.id(),
        "the vault's current release is 0x{}, not 0x{} (launch measurement 0x{}, config 0x{})",
        hex::encode(current.id),
        hex::encode(release.id()),
        hex::encode(release.launch_digest),
        hex::encode(release.config_sha256)
    );
    Ok(current.generation)
}

/// The largest message either side reads; collateral, the largest part, stays under 300 KiB.
const MAX_MESSAGE_BYTES: u32 = 1 << 20;
/// The largest log segment frame either side reads: the same bound the archive serves a segment
/// under, so every segment a predecessor can publish it can also hand over.
const MAX_SEGMENT_BYTES: u32 = 64 << 20;
/// How long a peer gets to connect, to write a message, or to acknowledge a confirmation.
pub(crate) const MESSAGE_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a successor waits for the challenge, which the predecessor sends as it accepts the
/// connection: a connection with none by then is retried.
const CHALLENGE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the successor waits for the keys: the predecessor's drain and its vendor fetch.
pub(crate) const REPLY_TIMEOUT: Duration = Duration::from_secs(300);
/// The most signer epochs `vault_signers` reads, one call each: far past any deployment's history, whose
/// epochs only a promotion or the timelock's `setSigner` adds.
const MAX_SIGNER_EPOCHS: u64 = 1 << 16;

/// The report data a successor's quote binds: the connection's challenge, its public key, its
/// config's hash and the newest protocol version its build `reads`, for this deployment, as this
/// release's holder takes it: under X-Wing, naming `KEY_SET_FORMAT`.
fn request_report_data(
    domain: CheckpointDomain,
    challenge: &[u8; 32],
    public_key: &[u8],
    config_sha256: &[u8; 32],
    reads: &str,
) -> [u8; 64] {
    request_report_data_tagged(kem::HYBRID_REQUEST_TAG, domain, challenge, public_key, config_sha256, reads)
}

/// `request_report_data` in a KEM's format, for a request naming a key-set format, under their tag.
/// Error cases:
/// - no tag binds the key-set format in that KEM's format (see `Format::request_tag`)
fn request_report_data_in(
    (format, key_set): (Format, Option<u32>),
    domain: CheckpointDomain,
    challenge: &[u8; 32],
    public_key: &[u8],
    config_sha256: &[u8; 32],
    reads: &str,
) -> anyhow::Result<[u8; 64]> {
    let tag = format.request_tag(key_set)?;
    Ok(request_report_data_tagged(tag, domain, challenge, public_key, config_sha256, reads))
}

/// `request_report_data` under `tag`.
fn request_report_data_tagged(
    tag: &[u8],
    domain: CheckpointDomain,
    challenge: &[u8; 32],
    public_key: &[u8],
    config_sha256: &[u8; 32],
    reads: &str,
) -> [u8; 64] {
    let mut hash = Sha256::new();
    hash.update(tag);
    hash.update(domain.chain_id.to_be_bytes());
    hash.update(domain.vault.0);
    hash.update(challenge);
    hash.update(public_key);
    hash.update(config_sha256);
    hash.update((reads.len() as u64).to_be_bytes());
    hash.update(reads.as_bytes());
    padded(hash.finalize().into())
}

/// A request's report data bound to the assignment it takes (#596): `report_data` hashed with the
/// signer epoch, the turn, the assignment's position and its generation, under a tag of its own, so a
/// host cannot carry a request read for one assignment to another.
pub(crate) fn bound_report_data(
    domain: CheckpointDomain,
    report_data: &[u8; 64],
    binding: &assigned::Binding,
) -> [u8; 64] {
    let mut hash = Sha256::new();
    hash.update(b"engine.handover.binding.v1");
    hash.update(domain.chain_id.to_be_bytes());
    hash.update(domain.vault.0);
    hash.update(report_data);
    hash.update(binding.epoch.to_be_bytes());
    hash.update(binding.turn.to_be_bytes());
    hash.update(binding.position.to_be_bytes());
    hash.update(binding.generation.to_be_bytes());
    padded(hash.finalize().into())
}

/// The report data the predecessor's quote binds: the request it answers, and the keys it sent.
fn keys_report_data(domain: CheckpointDomain, request: &[u8; 64], encapped_key: &[u8], ciphertext: &[u8]) -> [u8; 64] {
    keys_report_data_in(Format::XWing, domain, request, encapped_key, ciphertext)
}

/// `keys_report_data` in `format`, under its tag.
fn keys_report_data_in(
    format: Format,
    domain: CheckpointDomain,
    request: &[u8; 64],
    encapped_key: &[u8],
    ciphertext: &[u8],
) -> [u8; 64] {
    let mut hash = Sha256::new();
    hash.update(format.keys_tag());
    hash.update(domain.chain_id.to_be_bytes());
    hash.update(domain.vault.0);
    hash.update(request);
    hash.update(Sha256::digest([encapped_key, ciphertext].concat()));
    padded(hash.finalize().into())
}

/// The successor's enclave key's hybrid confirmation of its handover request (`confirm_digest`).
/// Error cases:
/// - AWS-LC fails to sign
fn sign_confirm(key: &EnclaveKey, domain: CheckpointDomain, request: &[u8; 64]) -> anyhow::Result<HybridSignature> {
    key.sign_hybrid(confirm_digest(domain, request))
}

/// The successor's confirmation on ECDSA alone, to a holder from before hybrid signatures (`signatures`).
#[expect(clippy::disallowed_methods, reason = "the one upgrade from a holder from before hybrid member messages")]
fn sign_confirm_classical(key: &EnclaveKey, domain: CheckpointDomain, request: &[u8; 64]) -> String {
    key.sign_digest(confirm_digest(domain, request))
}

/// The holder's enclave key's hybrid acknowledgement of a successor's confirmation (`confirmed_digest`).
/// Error cases:
/// - AWS-LC fails to sign
fn sign_confirmed(key: &EnclaveKey, domain: CheckpointDomain, request: &[u8; 64]) -> anyhow::Result<HybridSignature> {
    key.sign_hybrid(confirmed_digest(domain, request))
}

/// What the successor signs with the handed-over key to confirm the request it made.
fn confirm_digest(domain: CheckpointDomain, request: &[u8; 64]) -> [u8; 32] {
    let mut hash = Keccak256::new();
    hash.update(b"engine.handover.confirm.v1");
    hash.update(domain.chain_id.to_be_bytes());
    hash.update(domain.vault.0);
    hash.update(request);
    hash.finalize().into()
}

/// What the predecessor signs to acknowledge the confirmation of the request it answered.
fn confirmed_digest(domain: CheckpointDomain, request: &[u8; 64]) -> [u8; 32] {
    let mut hash = Keccak256::new();
    hash.update(b"engine.handover.confirmed.v1");
    hash.update(domain.chain_id.to_be_bytes());
    hash.update(domain.vault.0);
    hash.update(request);
    hash.finalize().into()
}

/// What a successor's standby key signs, hybrid, to bind a request to its own enclave: the request's report
/// data, which binds the connection's challenge, the one-time public key, the config, the assignment taken
/// and the standby key with its ML-DSA-65 key's id (`signatures::standby_report_data`). An enclave that runs
/// the member's release on another host holds another standby key, which the member's candidate never
/// registered and no admission names.
fn member_digest(domain: CheckpointDomain, request: &[u8; 64]) -> [u8; 32] {
    let mut hash = Keccak256::new();
    hash.update(b"engine.handover.member.v1");
    hash.update(domain.chain_id.to_be_bytes());
    hash.update(domain.vault.0);
    hash.update(request);
    hash.finalize().into()
}

/// A SHA-256 in the first half of report data, the second half zero.
pub(crate) fn padded(digest: [u8; 32]) -> [u8; 64] {
    let mut report_data = [0u8; 64];
    report_data[..32].copy_from_slice(&digest);
    report_data
}

/// HPKE's `info` in `format`: the deployment the keys belong to.
fn hpke_info(format: Format, domain: CheckpointDomain) -> Vec<u8> {
    [format.keys_info_tag(), &domain.chain_id.to_be_bytes(), &domain.vault.0].concat()
}

/// Encrypts `keys` to `public_key` for this deployment and request: the encapsulated key and the
/// ciphertext.
/// Error cases:
/// - the public key is not an X-Wing key, or encryption fails
fn seal_keys(
    domain: CheckpointDomain,
    public_key: &[u8],
    request: &[u8; 64],
    keys: &KeySet,
) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    let plaintext = serde_json::to_vec(keys).context("encoding the keys")?;
    kem::seal_in::<Kx>(&hpke_info(Format::XWing, domain), public_key, request, &plaintext)
        .context("encrypting the keys to the successor's X-Wing key")
}

/// Decrypts the keys sent for this deployment and request to `key`, in its format.
/// Error cases:
/// - the encapsulated key is malformed, or the ciphertext does not decrypt to a key set
fn open_keys(
    domain: CheckpointDomain,
    key: &OneTimeKey,
    request: &[u8; 64],
    encapped_key: &[u8],
    ciphertext: &[u8],
) -> anyhow::Result<KeySet> {
    let plaintext = key
        .open(&hpke_info(key.format(), domain), request, encapped_key, ciphertext)
        .context("the keys do not decrypt")?;
    let keys: KeySet = serde_json::from_slice(&plaintext).context("the decrypted keys do not parse")?;
    key_set::received(keys, key.format())
}

/// Writes `message` as a 4-byte big-endian length and its JSON, within `MESSAGE_TIMEOUT`, so a
/// peer that stops reading cannot hold the other side.
/// Error cases:
/// - the write fails or takes longer
pub(crate) async fn send(stream: &mut (impl AsyncWrite + Unpin), message: &impl Serialize) -> anyhow::Result<()> {
    let body = serde_json::to_vec(message).context("encoding a handover message")?;
    let len = u32::try_from(body.len()).ok().filter(|len| *len <= MAX_MESSAGE_BYTES).context("message too large")?;
    let write = async {
        stream.write_all(&len.to_be_bytes()).await?;
        stream.write_all(&body).await?;
        stream.flush().await
    };
    tokio::time::timeout(MESSAGE_TIMEOUT, write)
        .await
        .context("sending a handover message timed out")?
        .context("sending a handover message")
}

/// Reads one message `send` wrote.
/// Error cases:
/// - the read fails or ends early, the length is over `MAX_MESSAGE_BYTES`, or the JSON is not a `T`
pub(crate) async fn receive<T: DeserializeOwned>(stream: &mut (impl AsyncRead + Unpin)) -> anyhow::Result<T> {
    let mut len = [0u8; 4];
    stream.read_exact(&mut len).await.context("reading a handover message")?;
    let len = u32::from_be_bytes(len);
    ensure!(len <= MAX_MESSAGE_BYTES, "a handover message of {len} bytes is over the limit");
    let mut body = vec![0u8; len as usize];
    stream.read_exact(&mut body).await.context("reading a handover message")?;
    serde_json::from_slice(&body).context("a handover message does not parse")
}

/// Writes one raw frame `receive_bytes` reads: the protocol's length prefix, then the bytes
/// themselves, within `MESSAGE_TIMEOUT` so a peer that stops reading cannot hold the other side.
/// Error cases:
/// - `bytes` exceeds `MAX_SEGMENT_BYTES`, the write fails, or takes longer
async fn send_bytes(stream: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) -> anyhow::Result<()> {
    let len = u32::try_from(bytes.len()).ok().filter(|len| *len <= MAX_SEGMENT_BYTES).context("segment too large")?;
    let write = async {
        stream.write_all(&len.to_be_bytes()).await?;
        stream.write_all(bytes).await?;
        stream.flush().await
    };
    timeout(MESSAGE_TIMEOUT, write)
        .await
        .context("sending the log segment timed out")?
        .context("sending the log segment")
}

/// Reads one raw frame `send_bytes` wrote.
/// Error cases:
/// - the read fails or ends early, the length is over `MAX_SEGMENT_BYTES`, or the read stalls
async fn receive_bytes(stream: &mut (impl AsyncRead + Unpin)) -> anyhow::Result<Vec<u8>> {
    timeout(REPLY_TIMEOUT, async {
        let mut len = [0u8; 4];
        stream.read_exact(&mut len).await.context("reading the log segment's length")?;
        let len = u32::from_be_bytes(len);
        ensure!(len <= MAX_SEGMENT_BYTES, "a handover log segment of {len} bytes is over the limit");
        let mut body = vec![0u8; len as usize];
        stream.read_exact(&mut body).await.context("reading the log segment")?;
        anyhow::Ok(body)
    })
    .await
    .context("reading the log segment timed out")?
}

/// Where the elected successor takes the keys: the operator the election in effect replaced, as
/// the vault's registry recorded when the election was made, with the handover endpoint and API
/// hostname its candidacy registered.
#[derive(Debug)]
pub(crate) struct Source {
    pub endpoint: String,
    pub api_hostname: String,
    pub release: [u8; 32],
    pub candidate: engine_core::types::AccountId,
}

/// Resolves the incumbent the election in effect replaced, reading the vault's registry: `None`
/// when no election has been made, so a release the vault names without one starts with new keys
/// instead. `Some` requires the recorded handover endpoint: an election whose incumbent never
/// registered one cannot hand over, which the runbook must prevent.
/// Error cases:
/// - the chain cannot be read, or an election's incumbent registered no handover endpoint
pub(crate) async fn resolve_source(vault: &impl CheckpointChain) -> anyhow::Result<Option<Source>> {
    let source = vault.handover_source().await?;
    if source.candidate == engine_core::types::AccountId([0; 20]) {
        return Ok(None);
    }
    ensure!(
        !source.handover_endpoint.is_empty(),
        "the election in effect replaced an operator whose candidacy registered no handover endpoint: \
         the runbook registers the operator in effect as a candidate with one before an election can \
         hand over"
    );
    Ok(Some(Source {
        endpoint: source.handover_endpoint,
        api_hostname: source.api_hostname,
        release: source.release,
        candidate: source.candidate,
    }))
}

/// Every signer the vault has recorded, for authenticating the restored log: the current signer
/// and each immutable signer epoch at the same finalized observation, as normal recovery uses. A
/// log spanning a signer rotation replays as readily as a single-epoch one. Every epoch is read, so a
/// read that fails fails here rather than leaving a signer out, whose commands a copy would then refuse
/// or cut back.
/// Error cases:
/// - the vault records more than `MAX_SIGNER_EPOCHS` signer epochs, or an epoch's signer cannot be read
pub(crate) async fn vault_signers(
    vault: &impl CheckpointChain,
    at: &crate::checkpoints::Observation,
) -> anyhow::Result<std::collections::BTreeSet<engine_core::types::AccountId>> {
    let mut signers = std::collections::BTreeSet::from([at.state.signer]);
    // A chain without canonical lifecycle evidence names its current signer, and what an adapter that
    // needs no evidence reads for the first epoch.
    let Some(lifecycle) = at.lifecycle.as_ref() else {
        signers.extend(vault.epoch_signers(at, &[1]).await.unwrap_or_default());
        return Ok(signers);
    };
    let epochs = lifecycle.signer_epoch;
    ensure!(
        epochs <= MAX_SIGNER_EPOCHS,
        "the vault records {epochs} signer epochs, more than the {MAX_SIGNER_EPOCHS} a copy's replay reads"
    );
    for epoch in 1..=epochs {
        let named = vault.epoch_signers(at, &[epoch]).await;
        signers.extend(named.with_context(|| format!("reading the vault's signer of epoch {epoch}"))?);
    }
    Ok(signers)
}

#[cfg(test)]
mod tests;
