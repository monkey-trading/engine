//! Read-only public-log audits using the vault's canonical finalized signer history.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::num::NonZeroUsize;
use std::path::Path;

use anyhow::{Context, ensure};
use engine_core::types::AccountId;

use crate::checkpoints::{CheckpointChain, CheckpointRpc, SignerHistory, View, accepted_history};
use crate::config::{CustodyProvider, NodeConfig};
use crate::log::{self, Checkpoint, CheckpointDomain, CheckpointParent, LogEntry, SealChecks};
use crate::sequencer::replay::Audited;
use crate::sequencer::replay::ranges::{Trust, replay_ranges};
use crate::sequencer::{Identities, Replayed};

mod pq;
use pq::{PqReport, Snapshots};
pub(crate) mod stored;
pub use stored::StoredReport;

/// What an audit checked of the ML-DSA halves against the vault's signer epochs, as `engine replay` prints it: the log's
/// with a signer that names its ML-DSA key, and the daily snapshots' its ranges went on from, under custody.
#[derive(Debug, Default)]
pub struct PqChecks {
    pub log: Option<PqReport>,
    pub snapshots: Option<Snapshots>,
    /// The v3 checkpoints checked against the vault's stored fields.
    pub stored: Option<StoredReport>,
}

/// The independently authenticated finalized prefix used by one complete replay pass.
#[derive(Debug)]
struct AuditTrust {
    parent: CheckpointParent,
    authorities: SignerHistory,
}

impl fmt::Display for PqChecks {
    /// Each report there is, a line each.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.log.iter().try_for_each(|log| writeln!(f, "{log}"))?;
        self.snapshots.iter().try_for_each(|snapshots| writeln!(f, "{snapshots}"))?;
        self.stored.iter().try_for_each(|stored| writeln!(f, "{stored}"))
    }
}

/// Verifies a public log against configured custody and an independently trusted current signer, its
/// command seals checked as `seals` says.
/// Error cases:
/// - custody configuration, canonical RPC reads, accepted history, or the log fails verification
/// - the supplied signer differs from finalized custody, or the log omits its finalized anchor
pub async fn replay_path_with_custody(
    path: &Path,
    cfg: &NodeConfig,
    (signer, identities): (AccountId, &Identities),
    seals: SealChecks,
) -> anyhow::Result<Replayed> {
    let (chain, domain) = custody_chain(cfg)?;
    replay_with_chain_expecting(path, &chain, domain, (signer, identities), seals).await
}

/// `replay_path_with_custody` in ranges from the daily snapshots in `snapshots`, `jobs` at once, no range
/// starting after the vault's finalized checkpoint (`replay_ranges`), each range's seals checked as `checks` says
/// and held to the ML-DSA keys it names.
/// Error cases:
/// - as `replay_path_with_custody`, or the replay in ranges fails (`replay_ranges`)
pub async fn replay_ranges_with_custody(
    path: &Path,
    snapshots: &Path,
    cfg: &NodeConfig,
    signer: AccountId,
    checks: (SealChecks, &Identities),
    jobs: NonZeroUsize,
) -> anyhow::Result<Audited> {
    let (chain, domain) = custody_chain(cfg)?;
    replay_ranges_with_chain(path, snapshots, (&chain, domain), signer, checks, jobs).await
}

/// `replay_with_chain_expecting` in ranges, as `replay_ranges_with_custody` says.
/// Error cases:
/// - as `replay_ranges_with_custody`
async fn replay_ranges_with_chain(
    path: &Path,
    snapshots: &Path,
    (chain, domain): (&impl CheckpointChain, CheckpointDomain),
    signer: AccountId,
    checks: (SealChecks, &Identities),
    jobs: NonZeroUsize,
) -> anyhow::Result<Audited> {
    let AuditTrust { parent, authorities } = build_trust(path, chain, domain, signer).await?;
    replay_ranges(path, snapshots, Trust::Custody { domain, signer, parent, authorities }, checks, jobs)
}

/// The read-only checkpoint chain and deployment `cfg`'s custody names.
/// Error cases:
/// - the config names no EVM custody or no `[checkpoints]`, or an invalid vault, or the chain client fails
fn custody_chain(cfg: &NodeConfig) -> anyhow::Result<(CheckpointRpc, CheckpointDomain)> {
    ensure!(cfg.custody.provider == CustodyProvider::Evm, "custody-backed audit requires EVM custody");
    let checkpoints = cfg.checkpoints.as_ref().context("custody-backed audit requires [checkpoints]")?;
    let evm = cfg.custody.evm.as_ref().context("custody-backed audit requires [custody.evm]")?;
    let domain = CheckpointDomain {
        chain_id: cfg.custody.chain_id,
        vault: cfg.custody.vault.parse().context("custody audit vault address")?,
    };
    let chain = CheckpointRpc::read_only(checkpoints, domain, evm.usdc, evm.finality_tag, evm.confirmations)?;
    Ok((chain, domain))
}

/// Builds independently authenticated trust before applying the log through ordinary strict replay,
/// its command seals checked as `seals` says.
/// Error cases:
/// - finalized custody, accepted history, or the complete replay pass fails verification
#[cfg(test)]
async fn replay_with_chain(
    path: &Path,
    chain: &impl CheckpointChain,
    domain: CheckpointDomain,
    signer: AccountId,
    seals: SealChecks,
) -> anyhow::Result<Replayed> {
    replay_with_chain_expecting(path, chain, domain, (signer, &Identities::new()), seals).await
}

/// `replay_with_chain`, requiring the ML-DSA seals of each signer `identities` names a key for.
/// Error cases:
/// - as `replay_with_chain`, or the log's seals do not cover it
async fn replay_with_chain_expecting(
    path: &Path,
    chain: &impl CheckpointChain,
    domain: CheckpointDomain,
    (signer, identities): (AccountId, &Identities),
    seals: SealChecks,
) -> anyhow::Result<Replayed> {
    let trust = build_trust(path, chain, domain, signer).await?;
    let (parent, authorities) = (trust.parent, trust.authorities);
    crate::sequencer::replay_path_with_authorities(path, domain, (signer, identities), parent, authorities, seals)
}

/// Authenticates the finalized anchor and the signed-parent chain to it at one canonical block.
/// Error cases:
/// - signer, snapshot, log, finalized anchor, accepted identity, or signature is inconsistent
async fn build_trust(
    path: &Path,
    chain: &impl CheckpointChain,
    domain: CheckpointDomain,
    signer: AccountId,
) -> anyhow::Result<AuditTrust> {
    ensure!(signer.0 != [0; 20], "custody audit requires a nonzero independently trusted signer");
    let at = chain.observe(View::Finalized, &[]).await?;
    ensure!(at.view == View::Finalized, "custody audit requires a finalized observation");
    at.validate(&[])?;
    // While the guardian has retired the vault's signer, the current epoch's signer is the one
    // that accepted its checkpoints.
    let current = if at.state.signer_retired() {
        let epoch = at.lifecycle.as_ref().context("custody audit requires lifecycle evidence")?.signer_epoch;
        *chain.epoch_signers(&at, &[epoch]).await?.first().context("vault lacks its current signer epoch")?
    } else {
        at.state.signer
    };
    ensure!(current == signer, "finalized vault signer differs from the supplied trusted signer");
    let parent = at
        .state
        .checkpoint
        .as_ref()
        .map(|(seq, root)| -> anyhow::Result<_> {
            Ok(CheckpointParent { has_checkpoint: true, seq: *seq, root: root.parse()? })
        })
        .transpose()?
        .unwrap_or_default();
    let mut epochs = BTreeSet::new();
    let candidates = checkpoint_candidates(path, parent, &mut epochs)?;
    let authorities = accepted_history(
        chain,
        &at,
        domain,
        (parent, CheckpointParent::default(), &BTreeSet::new()),
        &candidates,
        (epochs, BTreeSet::new()),
    )
    .await?;
    Ok(AuditTrust { parent, authorities })
}

/// Reads candidate identities without opening a writer, repairing a manifest, or trusting the log: from a
/// log directory its segments several at once, each parsing only its entries that are not commands
/// (`log::uncommanded`), since the replay that follows checks the whole log.
/// Error cases:
/// - the path or a segment cannot be read, or the exact finalized checkpoint is absent
fn checkpoint_candidates(
    path: &Path,
    parent: CheckpointParent,
    epochs: &mut BTreeSet<u64>,
) -> anyhow::Result<Vec<Checkpoint>> {
    let found = fs::metadata(path).with_context(|| format!("no readable log at {}", path.display()))?;
    let mut candidates = Vec::new();
    let mut anchor_found = !parent.has_checkpoint;
    let mut visit = |entry| {
        if let LogEntry::Withdrawal(withdrawal) = &entry
            && let Some(auth) = &withdrawal.authorization
        {
            epochs.insert(auth.signer_epoch);
        }
        if let LogEntry::Checkpoint(checkpoint) = entry
            && checkpoint.parent.is_some()
            && parent.has_checkpoint
            && checkpoint.seq <= parent.seq
        {
            if checkpoint.seq == parent.seq {
                ensure!(
                    checkpoint.root.parse::<engine_core::eip712::B256>()? == parent.root,
                    "public log differs from the finalized vault anchor"
                );
                anchor_found = true;
            }
            candidates.push(checkpoint);
        }
        Ok(())
    };
    let mut scanned = Vec::new();
    if found.is_dir() {
        // The scan keeps each candidate and each withdrawal's signer epoch, nothing more, as it reads them.
        let jobs = std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN);
        let keep = |entry| match entry {
            LogEntry::Checkpoint(checkpoint)
                if checkpoint.parent.is_some() && parent.has_checkpoint && checkpoint.seq <= parent.seq =>
            {
                Some(Ok(checkpoint))
            }
            LogEntry::Withdrawal(withdrawal) => withdrawal.authorization.map(|auth| Err(auth.signer_epoch)),
            _ => None,
        };
        for found in log::uncommanded(path, jobs, keep)? {
            match found {
                Ok(checkpoint) => visit(LogEntry::Checkpoint(checkpoint))?,
                Err(epoch) => scanned.push(epoch),
            }
        }
    } else {
        log::read_file(path, &mut visit)?;
    }
    epochs.extend(scanned);
    ensure!(anchor_found, "public log is shorter than or omits the finalized vault anchor");
    Ok(candidates)
}

/// `engine replay`'s replay of the log at `path` under the trust its flags give, `custody_config` with the
/// pinned signer, else the attestations `verified`, else the pinned signer, or none, in `domain`: in ranges
/// from a directory of daily snapshots, so many at once, or whole, its seals checked as `seals` says and held to the
/// ML-DSA keys its flags name (`identities`). With
/// `custody_config`, the log's ML-DSA halves are then checked under the pinned signer's ML-DSA key against the vault's
/// signer epochs (`pq::check`), and the hybrid signatures of the daily snapshots its ranges went on from
/// (`pq::check_snapshots`).
/// Error cases:
/// - the custody config cannot be loaded, or names no signer, or the replay fails
/// - the ML-DSA check fails (see `pq::check`), or a snapshot's (see `pq::check_snapshots`)
pub fn audit(
    path: &Path,
    ranges: Option<(std::path::PathBuf, NonZeroUsize)>,
    seals: SealChecks,
    custody_config: Option<std::path::PathBuf>,
    (signer, domain): (Option<(AccountId, engine_wire::PqPublicKey)>, Option<CheckpointDomain>),
    verified: &[crate::VerifiedAttestation],
) -> anyhow::Result<(Audited, PqChecks)> {
    let identities = identities(signer.clone(), verified);
    if let Some(config) = custody_config {
        let cfg = NodeConfig::load(&config)?;
        let (signer, key) = signer.ok_or_else(|| anyhow::anyhow!("--custody-config requires --signer"))?;
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let replayed = match ranges {
            Some((dir, jobs)) => {
                runtime.block_on(replay_ranges_with_custody(path, &dir, &cfg, signer, (seals, &identities), jobs))?
            }
            None => runtime
                .block_on(replay_path_with_custody(path, &cfg, (signer, &identities), seals))
                .map(Audited::from)?,
        };
        let (chain, custody) = custody_chain(&cfg)?;
        let checks = runtime.block_on(custody_checks(path, &chain, custody, (signer, key), &replayed.snapshots))?;
        return Ok((replayed, checks));
    }
    let signer = signer.map(|(signer, _)| signer);
    if verified.len() > 1 {
        let attested = verified.iter().map(|v| v.enclave_address).collect();
        return match ranges {
            Some((dir, jobs)) => {
                crate::replay_ranges_with_attested(path, &dir, domain, attested, (seals, &identities), jobs)
            }
            None => crate::sequencer::replay::replay_path_with_attested_expecting(
                path,
                domain,
                attested,
                seals,
                &identities,
            )
            .map(Audited::from),
        }
        .map(|audited| (audited, PqChecks::default()));
    }
    let trusted = crate::reconcile_signer(signer, verified.first())?;
    match ranges {
        Some((dir, jobs)) => crate::replay_ranges_with_trust(path, &dir, domain, trusted, (seals, &identities), jobs),
        None => crate::sequencer::replay_path_expecting(path, domain, trusted, seals, &identities).map(Audited::from),
    }
    .map(|audited| (audited, PqChecks::default()))
}

/// What a custody audit checks against the vault `chain` reads, in `domain`, once the log at `path` has replayed: the
/// log's ML-DSA halves under `key`, `signer`'s, the hybrid signatures of `snapshots`, the daily snapshots its ranges
/// went on from, where there are any, and each v3 checkpoint against what the vault stored of it.
/// Error cases:
/// - the ML-DSA check fails (see `pq::check`), or a snapshot's (see `pq::check_snapshots`)
/// - a stored checkpoint differs from the log's entry (see `stored::check`)
async fn custody_checks(
    path: &Path,
    chain: &impl CheckpointChain,
    domain: CheckpointDomain,
    (signer, key): (AccountId, engine_wire::PqPublicKey),
    snapshots: &[std::path::PathBuf],
) -> anyhow::Result<PqChecks> {
    let log = Some(pq::check(path, chain, domain, (signer, &key)).await?);
    let snapshots = match snapshots {
        [] => None,
        snapshots => Some(pq::check_snapshots(chain, domain, snapshots).await?),
    };
    let stored = Some(stored::check(path, chain).await?);
    Ok(PqChecks { log, snapshots, stored })
}

/// `engine replay`'s `--signer`, with the ML-DSA key its flags name: `--pq-key`'s or, with `--attestation`, that of the
/// attestation naming `--signer`'s enclave, else the only one's, which the audit then refuses for naming another
/// enclave (`reconcile_signer`).
/// Error cases:
/// - `--signer` with neither `--pq-key` nor `--attestation`, or a key file that is no ML-DSA-65 key
/// - `--signer` that none of several attestations names
pub fn replay_signer(
    signer: Option<AccountId>,
    pq_key: Option<&Path>,
    verified: &[crate::VerifiedAttestation],
) -> anyhow::Result<Option<(AccountId, engine_wire::PqPublicKey)>> {
    let Some(signer) = signer else { return Ok(None) };
    let named = match verified.iter().find(|attested| attested.enclave_address == signer) {
        Some(named) => Some(named),
        None if verified.len() <= 1 => verified.first(),
        None => anyhow::bail!("--signer {signer} is the enclave of none of the {} attestations", verified.len()),
    };
    let key = match (pq_key, named) {
        (_, Some(attested)) => attested.pq_public_key.clone(),
        (Some(file), None) => {
            let text = fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
            engine_wire::PqPublicKey::from_base64(&text)
                .with_context(|| format!("{} is not an ML-DSA-65 key", file.display()))?
        }
        (None, None) => anyhow::bail!("--signer needs its ML-DSA key: name --pq-key or --attestation"),
    };
    Ok(Some((signer, key)))
}

/// The ML-DSA keys the replay expects, from outside the log: each verified attestation's, and `signer`'s as its flags
/// name it.
fn identities(
    signer: Option<(AccountId, engine_wire::PqPublicKey)>,
    verified: &[crate::VerifiedAttestation],
) -> Identities {
    let attested = verified.iter().map(|attested| (attested.enclave_address, attested.pq_public_key.clone()));
    attested.chain(signer).map(|(signer, key)| (signer, crate::sequencer::Expected::Key(key))).collect()
}

#[cfg(test)]
mod tests;
