//! The successor's side: ask the running release for the keys, check its quote over them and that
//! the vault names their signing key, take the log segments past the restored tip, require the log
//! to reach the handed-over checkpoint, seal the keys for this release, and confirm.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::Path;

use anyhow::{Context, bail, ensure};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;
use engine_wire::{Signer, verify_hybrid};
use sha2::Digest as _;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tracing::{error, info};

use crate::checkpoints::{CheckpointChain, View};
use crate::config::NodeConfig;
use crate::handover::admission::Requester;
use crate::handover::assigned::{Binding, Bound};
use crate::handover::evidence::{self, CollateralCache, Peer, Quoting};
use crate::handover::signatures::{Signed, signed};
use crate::handover::tail::{TailRefused, Tip, Unacknowledged, tail_report_data_in, version_name};
use crate::handover::{
    CHALLENGE_TIMEOUT, Challenge, Confirm, Finalized, Format, MESSAGE_TIMEOUT, OneTimeKey, REPLY_TIMEOUT, Reply,
    Request, Signatures, bound_report_data, confirmed_digest, keys_report_data_in, open_keys, receive, receive_bytes,
    request_report_data_in, requested_key_set, send, sign_confirm, sign_confirm_classical,
};
use crate::log::{CheckpointDomain, LogEntry, Manifest, SegmentInfo, segment_seq};
use crate::metrics::Metrics;
use crate::tee::keys::{Head, KeySet};
use crate::tee::sealing::{KeyStore, Platform, Release, Sealer};
use crate::tee::{Attestor, EnclaveKey};

/// `take_with`, reading the latest assignment through `cfg`'s own reader.
/// Error cases:
/// - as `take_with`, or the custody section or the vault address is malformed
#[cfg(test)]
pub(crate) async fn take(
    cfg: &NodeConfig,
    address: &str,
    parts: (&dyn Sealer, &dyn Attestor, Option<&Requester>),
    vault: &impl CheckpointChain,
    reached_ms: Option<engine_core::types::Millis>,
    metrics: &Metrics,
) -> anyhow::Result<KeyStore> {
    let assignments = crate::handover::assigned::for_config(cfg, "successor_assignments")?;
    take_with(cfg, address, parts, vault, reached_ms, metrics, assignments).await
}

/// This release's keys, taken from the release whose handover listener is at `address`, reading the
/// vault through `vault`, and sealed for this release in the vault's generation of it. The keys are
/// accepted only if the vault already names their signing key, and names this release at finality or
/// from the turn the finalised schedule names for it at `reached_ms`, a time true time has certainly
/// reached (`turns`): a handover never brings in a key a host-run enclave chose. The log
/// segments past the restored tip ride with the keys, each bound to its listing inside the
/// ciphertext: every segment is hash-checked and chained to the tip before the confirmation goes
/// out, and the last must reach the handed-over checkpoint. Without the predecessor's signed
/// acknowledgement the keys are not sealed, and the start fails under `handover_unconfirmed`: the
/// predecessor may still run. The request binds the latest assignment `assignments` reads, when it
/// names this release, read again before the keys are sealed (#596), and, with `requester`, this
/// enclave's standby key signs it, with the admission naming that key, which a holder requires unless
/// the schedule lists the key as the turn's member's promotable one.
/// Error cases:
/// - `[tee.sealing]` is missing, or this enclave cannot quote
/// - the predecessor cannot be reached in time, refuses, or its quote does not bind the keys it sent
/// - the keys do not decrypt, carry no final checkpoint, or name a signer the vault does not, or the
///   vault's current release is another one
/// - a segment differs from its listing, breaks the chain from the tip, or the log does not reach
///   the handed-over checkpoint
/// - the log's genesis carried from another source than the config's `[genesis.carry]` (`carry::boot::check_copy`)
/// - the keys cannot be sealed, or the predecessor does not acknowledge the confirmation
/// - the latest assignment cannot be read, or moved before the keys were sealed
pub(crate) async fn take_with(
    cfg: &NodeConfig,
    address: &str,
    (sealer, attestor, requester): (&dyn Sealer, &dyn Attestor, Option<&Requester>),
    vault: &impl CheckpointChain,
    reached_ms: Option<engine_core::types::Millis>,
    metrics: &Metrics,
    assignments: Option<std::sync::Arc<dyn crate::handover::assigned::Assignments>>,
) -> anyhow::Result<KeyStore> {
    let sealing = cfg.tee.sealing.as_ref().context("--predecessor needs [tee.sealing]")?;
    let domain = CheckpointDomain { chain_id: cfg.custody.chain_id, vault: cfg.custody.vault.parse()? };
    let platform = sealer.platform()?;
    let dir = cfg.node.log_dir.as_path();
    // A cut a crash interrupted is finished before the take reads the copy's tip and writes onto it: once
    // the confirmation stops the predecessor, a marker left behind would cut the handed-over tail.
    crate::standby::finish_cut(dir)?;
    let log_tip = manifest_tip(dir);
    let release = Release { launch_digest: platform.launch_digest, config_sha256: cfg.file_sha256 };
    let bound = Bound::read(assignments, &release).await?;
    let collateral = CollateralCache::new(evidence::PREFETCH_REUSE);
    let signing = (bound.binding.as_ref(), requester);
    let Answered { mut stream, request, mut keys, peer, signatures } =
        ask(cfg, address, attestor, &platform, (log_tip, None), signing, &collateral).await?;
    let head = keys.predecessor_head.clone().context("the keys carry no final checkpoint")?;
    let tails = std::mem::take(&mut keys.handover_tails);
    // The vault names the key before anything is written: a handover never lands the log of a
    // release or key the vault does not name.
    let enclave = keys.enclave_key()?;
    keys.tls_key()?;
    let observation = vault.observe(View::Finalized, &[]).await?;
    let finalized = observation.state.clone();
    let named = finalized.signer;
    ensure!(
        named == AccountId(enclave.address()),
        "the handed-over key {} is not the vault's signer {named}",
        enclave.address_hex()
    );
    let generation = match bound.skip_generation() {
        Some(generation) => generation,
        None => crate::handover::turns::named_generation(vault, &observation, &release, reached_ms).await?.0,
    };
    let signers = crate::handover::vault_signers(vault, &observation).await?;
    let snapshots = cfg.daily_snapshots.as_ref().map(|daily| daily.dir.as_path());
    let finalized = Finalized::read(vault, &observation, snapshots).await;
    let trust = (signers, finalized.as_ref());
    let taken = take_segments(&mut stream, cfg, domain, &tails, log_tip, &head, trust, metrics).await?;
    // A log the start would refuse under this config is refused while the predecessor still holds the keys.
    crate::carry::boot::check_copy(cfg, &taken, false)?;
    let store = bound.seal(&release, (&sealing.dir, sealer), generation, keys).await?;
    info!(
        enclave = %enclave.address_hex(),
        predecessor_launch_digest = %hex::encode(peer.launch_digest),
        generation = store.generation(),
        head_seq = head.seq,
        "sealed the keys the predecessor handed over"
    );
    confirm(&mut stream, domain, (&request, signatures), &enclave, address).await?;
    Ok(store)
}

/// A request the predecessor answered with the keys: the connection, the request's report data,
/// the opened keys, and what the predecessor's quote proves about its release.
pub(super) struct Answered {
    pub stream: TcpStream,
    pub request: [u8; 64],
    pub keys: KeySet,
    pub peer: Peer,
    /// The signatures the holder takes, which the confirmation and its acknowledgement are in.
    pub signatures: Signatures,
}

/// Connects to the predecessor at `address`, binds a request to its challenge — naming `tip` for a
/// tail handover, and `log_tip` for whole segments, and `binding`, the turn's assignment it takes, when
/// it read one (#596) — under this enclave's quote, signed with the standby key of `requester`, if given
/// (`member_digest`), with its admission, and opens the keys its quote-bound answer carries.
/// The quote's collateral is fetched into `collateral` before connecting, unless it holds a fresh fetch.
/// The predecessor's certificates are checked at the host's time, before trusted time runs: the vault
/// naming the key bounds what this accepts.
/// Error cases:
/// - the predecessor cannot be reached in time, refuses, or its quote does not bind the keys it sent
/// - this enclave cannot quote, or the keys do not decrypt
pub(super) async fn ask(
    cfg: &NodeConfig,
    address: &str,
    attestor: &dyn Attestor,
    platform: &Platform,
    (log_tip, tip): (Option<u64>, Option<&Tip>),
    (binding, requester): (Option<&Binding>, Option<&Requester>),
    collateral: &CollateralCache,
) -> anyhow::Result<Answered> {
    let domain = CheckpointDomain { chain_id: cfg.custody.chain_id, vault: cfg.custody.vault.parse()? };
    info!(
        predecessor = address,
        ?log_tip,
        tip = ?tip.map(|tip| tip.seq),
        standby = ?requester.map(|requester| requester.key.address()),
        "asking the running release for its keys"
    );
    // The collateral comes first: the predecessor gives the request a few seconds from its challenge.
    let quoting = Quoting::from(&cfg.tee);
    let collateral = evidence::prefetch(&quoting, attestor, platform, collateral).await?;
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
    let (secret, public) = OneTimeKey::generate(format);
    // A holder from before the standby check reads neither field, and refuses a request with one.
    let requester = requester.filter(|_| challenge.standby);
    let challenge: [u8; 32] = hex::decode(&challenge.nonce)
        .ok()
        .and_then(|nonce| nonce.try_into().ok())
        .context("the predecessor's challenge is not 32 bytes of hex")?;
    let reads = version_name(ProtocolVersion::LATEST);
    let request = match tip {
        Some(tip) => {
            tail_report_data_in((format, key_set), domain, &challenge, &public, (&cfg.file_sha256, &reads), tip)?
        }
        None => request_report_data_in((format, key_set), domain, &challenge, &public, &cfg.file_sha256, &reads)?,
    };
    let request = match binding {
        Some(binding) => bound_report_data(domain, &request, binding),
        None => request,
    };
    let Signed { request, standby, standby_signature, admission } = signed(domain, request, requester, signatures)?;
    let evidence = evidence::produce_with(&quoting, attestor, platform, request, Some(&collateral)).await?;
    let config_sha256 = hex::encode(cfg.file_sha256);
    let request_message = Request {
        public_key: hex::encode(&public),
        kem: format.kem(),
        key_set,
        config_sha256,
        log_tip,
        tail: tip.cloned(),
        reads,
        secrets_only: false,
        binding: binding.copied(),
        signatures: signatures.named(),
        standby,
        standby_signature,
        admission,
        evidence,
    };
    send(&mut stream, &request_message).await?;
    let reply =
        timeout(REPLY_TIMEOUT, receive(&mut stream)).await.context("the predecessor did not answer in time")??;
    let (encapped_key, ciphertext, evidence) = match reply {
        Reply::Keys { encapped_key, ciphertext, evidence } => (
            hex::decode(encapped_key).context("encapsulated key")?,
            hex::decode(ciphertext).context("ciphertext")?,
            evidence,
        ),
        Reply::Refused { reason } => {
            return Err(signatures.refused(format.refused(refused(cfg, "keys", &reason, requester))));
        }
        Reply::Missed { reason, miss } => return Err(TailRefused { miss, reason }.into()),
        Reply::Confirmed { .. } => bail!("the predecessor confirmed a handover it never made"),
        Reply::Secrets { .. } => bail!("the predecessor answered a request for the keys with secrets"),
    };
    // Before trusted time runs: the vault naming the key bounds what this accepts.
    let now = crate::clock::now_ms() / 1000;
    let peer = evidence::verify(
        cfg.tee.provider,
        &cfg.tee.cpu_models,
        &evidence,
        &keys_report_data_in(format, domain, &request, &encapped_key, &ciphertext),
        Some(now),
        None,
    )?;
    let keys = open_keys(domain, &secret, &request, &encapped_key, &ciphertext)?;
    format.warn_if_classical("keys");
    signatures.warn_if_classical("keys");
    Ok(Answered { stream, request, keys, peer, signatures })
}

/// The predecessor's refusal to send its `what` for `reason`, which names, for a request no admission
/// came with, the key this enclave signed it with and how an operator admits that key.
pub(super) fn refused(cfg: &NodeConfig, what: &str, reason: &str, requester: Option<&Requester>) -> anyhow::Error {
    let unadmitted = requester.filter(|requester| requester.admission.is_none());
    let Some(requester) = unadmitted else { return anyhow::anyhow!("the predecessor keeps its {what}: {reason}") };
    let dir = cfg.tee.sealing.as_ref().map(|sealing| sealing.dir.join(crate::handover::admission::ADMISSION_FILE));
    anyhow::anyhow!(
        "the predecessor keeps its {what}: {reason}. This enclave signed with its standby key {} (ML-DSA-65 key \
         0x{}) for release 0x{}: the key that answers for this release signs an admission naming both, `engine admin \
         sign-admission`, into {}, or, for a turn's member, the candidate registers it as its standby key",
        requester.key.address(),
        hex::encode(requester.key.pq_public_key().key_id()),
        hex::encode(requester.key.release().id()),
        dir.map_or_else(|| "the sealing directory".into(), |dir| dir.display().to_string())
    )
}

/// Takes the whole segments the keys name (`tails`) past the copy's listed tip `log_tip` into the
/// log in `dir`, each checked against its listing and chained to the one before, then requires the
/// log to replay, authenticated against `signers`, every signer the vault recorded, and every command
/// sealed by one of them, the seals checked ahead by `cfg`'s replay workers, to the handed-over checkpoint: the
/// confirmation ends the predecessor, so an invalid transfer, or a copy whose command prefix is not the
/// predecessor's, must be caught here. The log replays from the daily snapshot in `snapshots` that
/// `copy_start` gives under `finalized`, the vault's finalized checkpoint, or whole, which counts in
/// `metrics.full_replays`, a whole one once the segments the local window removed from `cfg`'s log are back from the
/// archive (`replay_restored`). Returns the engine the replay leaves.
/// Error cases:
/// - a segment is missing, differs from its listing, breaks the chain, or cannot be written
/// - a whole replay's segments cannot be put back, or the log does not replay, or does not end at the handed-over
///   checkpoint
#[allow(clippy::too_many_arguments)]
pub(super) async fn take_segments(
    stream: &mut TcpStream,
    cfg: &NodeConfig,
    domain: CheckpointDomain,
    tails: &[SegmentInfo],
    log_tip: Option<u64>,
    head: &Head,
    (signers, finalized): (std::collections::BTreeSet<AccountId>, Option<&Finalized>),
    metrics: &Metrics,
) -> anyhow::Result<engine_core::Engine> {
    let dir = cfg.node.log_dir.as_path();
    let snapshots = cfg.daily_snapshots.as_ref().map(|daily| daily.dir.as_path());
    let mut tip = log_tip;
    for listed in tails {
        let bytes = receive_bytes(stream).await.context("the predecessor named a log segment but sent no bytes")?;
        ensure_segment(dir, listed, &bytes, tip, head)?;
        tip = Some(listed.last_seq);
    }
    if tails.is_empty() {
        info!("the predecessor handed no log segments over: the restored log already reaches the head");
    }
    let start = crate::handover::copy_start(snapshots, dir, (domain, &signers), finalized).await;
    let (replayed, from) = crate::handover::replay_restored(cfg, start, domain, signers)
        .await
        .context("the restored log does not replay")?;
    if from.is_none() {
        metrics.full_replays.inc();
    }
    ensure!(
        replayed.last_signed_checkpoint.as_ref().is_some_and(|cp| cp.seq == head.seq && cp.root == head.root),
        "the restored log's last checkpoint is not the predecessor's final checkpoint (seq {}, root {})",
        head.seq,
        head.root
    );
    Ok(replayed.engine)
}

/// Confirms the handover by signing the request with the handed-over key, and requires the
/// predecessor's acknowledgement, signed with the same key: on both halves, or, to a holder from before hybrid
/// signatures (`signatures`), on ECDSA alone. Without it the keys stay sealed here but the start fails under
/// `handover_unconfirmed`: the predecessor may still run.
/// Error cases:
/// - the confirmation cannot be signed, the exchange fails, or the acknowledgement is missing or a half of it is
///   not the key's
pub(super) async fn confirm(
    stream: &mut TcpStream,
    domain: CheckpointDomain,
    (request, signatures): (&[u8; 64], Signatures),
    enclave: &EnclaveKey,
    address: &str,
) -> anyhow::Result<()> {
    let confirmed = async {
        let (confirm, identity) = match signatures {
            Signatures::Hybrid => {
                let signed = sign_confirm(enclave, domain, request)?;
                let identity = Signer::hybrid(enclave.address(), enclave.pq_public_key().clone());
                (Confirm { signature: signed.ecdsa, pq_signature: Some(signed.pq) }, identity)
            }
            Signatures::Classical => {
                let signature = sign_confirm_classical(enclave, domain, request);
                (Confirm { signature, pq_signature: None }, Signer::classical_only(enclave.address()))
            }
        };
        send(stream, &confirm).await?;
        match timeout(MESSAGE_TIMEOUT, receive(stream)).await?? {
            Reply::Confirmed { signature, pq_signature } => {
                let digest = confirmed_digest(domain, request);
                verify_hybrid(&identity, &digest, &signature, pq_signature.as_deref())
                    .map_err(|e| anyhow::anyhow!("the acknowledgement is not the signing key's: {e}"))
            }
            Reply::Keys { .. } | Reply::Secrets { .. } => bail!("the predecessor answered the confirmation with keys"),
            Reply::Refused { reason } | Reply::Missed { reason, .. } => {
                bail!("the predecessor refused the confirmation: {reason}")
            }
        }
    };
    if let Err(e) = confirmed.await {
        error!(
            alert = "handover_unconfirmed",
            "the predecessor {address} did not acknowledge the handover, so it may still run: the keys are sealed \
             here, but this release must not start until the predecessor has stopped, or both may sign: \
             {e:#}"
        );
        return Err(e.context(Unacknowledged));
    }
    Ok(())
}

/// The last seq the restored copy holds: the last listed segment's end, if the manifest exists.
pub(super) fn manifest_tip(dir: &Path) -> Option<u64> {
    Manifest::load(dir).ok().and_then(|manifest| manifest.segments.last().map(|listed| listed.last_seq))
}

/// Verifies one handed-over segment against its listing, the chain from `tip`, and the head, then
/// writes it durably: the staged file and manifest are synced before their names publish, and the
/// directory with them, so the confirmed handover survives a VM stop. An existing file is left
/// alone only when it is byte-identical; anything else refuses before the confirmation goes out.
/// Error cases:
/// - the listing is not canonical, the bytes differ from it, the chain breaks, or the file exists
///   with other bytes
/// - the directory, file, or manifest cannot be written or synced
fn ensure_segment(dir: &Path, listed: &SegmentInfo, bytes: &[u8], tip: Option<u64>, head: &Head) -> anyhow::Result<()> {
    ensure!(
        segment_seq(&listed.file) == Some(listed.first_seq),
        "the predecessor's segment listing is not canonical for seq {}",
        listed.first_seq
    );
    ensure!(
        bytes.len() as u64 == listed.bytes && hex::encode(sha2::Sha256::digest(bytes)) == listed.sha256,
        "the predecessor's segment {} differs from its listing",
        listed.file
    );
    ensure!(
        match tip {
            Some(tip) => listed.first_seq == tip + 1,
            // A successor with no local copy receives the whole log, which starts at seq 0.
            None => listed.first_seq == 0,
        },
        "the predecessor's segment {} does not continue the log at seq {}",
        listed.file,
        tip.map_or(0, |tip| tip + 1)
    );
    // The last handed-over segment must carry the final checkpoint itself.
    if listed.last_seq == head.seq {
        let mut tail: Option<(u64, String)> = None;
        for line in bytes.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
            if let Ok(LogEntry::Checkpoint(cp)) = serde_json::from_slice(line) {
                tail = Some((cp.seq, cp.root));
            }
        }
        ensure!(
            tail.as_ref().is_some_and(|(seq, root)| *seq == head.seq && *root == head.root),
            "the handed-over log's last checkpoint is not the predecessor's final checkpoint (seq {}, \
             root {})",
            head.seq,
            head.root
        );
    }
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let target = dir.join(&listed.file);
    match std::fs::read(&target) {
        Ok(existing) if existing == bytes => {
            // Already here from an interrupted earlier attempt: make sure it is listed and durable
            // before the tip advances past it.
            append_manifest(dir, listed)?;
            sync_dir(dir)?;
            info!(file = %listed.file, "the predecessor's segment is already here");
        }
        Ok(_) if !manifest_lists(dir, &listed.file) => {
            // An unlisted leftover of an interrupted attempt is redoable: the handover's copy,
            // hash-checked against the listing inside the keys, replaces it.
            std::fs::remove_file(&target).with_context(|| format!("removing {}", target.display()))?;
            write_linked(dir, listed, bytes)?;
        }
        Ok(_) => bail!("{} exists with other bytes and is listed: refusing to overwrite it", target.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            write_linked(dir, listed, bytes)?;
        }
        Err(e) => return Err(e).with_context(|| format!("reading {}", target.display())),
    }
    Ok(())
}

/// Whether the manifest lists `file`.
fn manifest_lists(dir: &Path, file: &str) -> bool {
    std::fs::read_to_string(dir.join(crate::log::MANIFEST)).is_ok_and(|text| text.contains(file))
}

/// Writes one segment durably: staged and synced, linked, listed, and the directory synced.
fn write_linked(dir: &Path, listed: &SegmentInfo, bytes: &[u8]) -> anyhow::Result<()> {
    let staged = dir.join(format!("{}.staging", listed.file));
    write_synced(&staged, bytes)?;
    std::fs::rename(&staged, dir.join(&listed.file)).with_context(|| format!("linking {}", listed.file))?;
    append_manifest(dir, listed)?;
    sync_dir(dir)?;
    info!(file = %listed.file, first_seq = listed.first_seq, last_seq = listed.last_seq, "wrote the predecessor's segment");
    Ok(())
}

/// Appends `listed` to the manifest unless it is already listed, staging and syncing first so a
/// crash leaves the old or the new whole file, never a torn one.
fn append_manifest(dir: &Path, listed: &SegmentInfo) -> anyhow::Result<()> {
    let manifest = dir.join(crate::log::MANIFEST);
    let text = match std::fs::read_to_string(&manifest) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", manifest.display())),
    };
    if text.contains(&listed.file) {
        return Ok(());
    }
    let mut text = text;
    text.push_str(&serde_json::to_string(listed).context("encoding the segment listing")?);
    text.push('\n');
    let staged = dir.join(format!("{}.staging", crate::log::MANIFEST));
    write_synced(&staged, text.as_bytes())?;
    std::fs::rename(&staged, &manifest).with_context(|| format!("linking {}", manifest.display()))?;
    Ok(())
}

/// Writes `bytes` to `path` and syncs them to storage.
fn write_synced(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let mut file = OpenOptions::new().create(true).write(true).truncate(true).open(path)?;
    file.write_all(bytes).with_context(|| format!("writing {}", path.display()))?;
    file.sync_all().with_context(|| format!("syncing {}", path.display()))?;
    Ok(())
}

/// Syncs the directory entry naming everything written under it.
fn sync_dir(dir: &Path) -> anyhow::Result<()> {
    OpenOptions::new().read(true).open(dir)?.sync_all().with_context(|| format!("syncing {}", dir.display()))
}
