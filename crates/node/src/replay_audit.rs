//! Read-only public-log audits using the vault's canonical finalized signer history.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::num::NonZeroUsize;
use std::path::Path;

use anyhow::{Context, ensure};
use engine_core::types::AccountId;

use crate::checkpoints::{
    CheckpointChain, CheckpointRpc, SignerHistory, View, accepted_history, accepted_history_over_gaps,
};
use crate::config::{CustodyProvider, NodeConfig};
use crate::log::{self, Checkpoint, CheckpointDomain, CheckpointParent, LogEntry, SealChecks};
use crate::sequencer::replay::Audited;
use crate::sequencer::replay::ranges::{Trust, replay_ranges};
use crate::sequencer::{Identities, Replayed};

pub mod links;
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
    /// The cumulative command prefix and stamp the checkpoint store records for each checkpoint the log lacks that
    /// the vault's record stands in for (`build_trust_over`).
    recorded: BTreeMap<u64, (engine_core::eip712::B256, u64)>,
    /// The seqs of the checkpoints the log lacks that the vault's records stand in for, each of which the replay must
    /// reach: proven at a gap's edge, or the anchor (`held_to_replay`).
    lacking: BTreeSet<u64>,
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
    trusted: (AccountId, &Identities),
    seals: SealChecks,
) -> anyhow::Result<Replayed> {
    replay_path_with_custody_filling(path, cfg, trusted, (seals, Vec::new())).await
}

/// `replay_path_with_custody`, taking the commands the log lacks from `fill`, ranges published on chain
/// (`Replay::fill_from`).
/// Error cases:
/// - as `replay_path_with_custody`, or the log lacks a command no range holds
pub(crate) async fn replay_path_with_custody_filling(
    path: &Path,
    cfg: &NodeConfig,
    (signer, identities): (AccountId, &Identities),
    (seals, fill): (SealChecks, Vec<crate::availability::published::Published>),
) -> anyhow::Result<Replayed> {
    let (chain, domain) = custody_chain(cfg)?;
    let chain = chain.with_max_interval(crate::custody::store_cap::read_configured(cfg, domain.vault).await?);
    replay_with_chain_expecting(path, &chain, domain, (signer, identities), (seals, fill)).await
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
    let AuditTrust { parent, authorities, .. } = build_trust(path, chain, domain, signer).await?;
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
    replay_with_chain_expecting(path, chain, domain, (signer, &Identities::new()), (seals, Vec::new())).await
}

/// `replay_with_chain`, requiring the ML-DSA seals of each signer `identities` names a key for.
/// Error cases:
/// - as `replay_with_chain`, or the log's seals do not cover it
async fn replay_with_chain_expecting(
    path: &Path,
    chain: &impl CheckpointChain,
    domain: CheckpointDomain,
    (signer, identities): (AccountId, &Identities),
    (seals, fill): (SealChecks, Vec<crate::availability::published::Published>),
) -> anyhow::Result<Replayed> {
    let trust = build_trust_over(path, chain, domain, (signer, !fill.is_empty())).await?;
    let (parent, lacking) = (trust.parent, trust.lacking);
    let trusted = (trust.parent, trust.authorities);
    let fill = (fill, trust.recorded, chain.max_interval());
    let replayed = crate::sequencer::replay_path_with_authorities_filling(
        path,
        domain,
        (signer, identities),
        trusted,
        seals,
        fill,
    )?;
    held_to_replay(&replayed, parent, &lacking)?;
    Ok(replayed)
}

/// Requires each checkpoint the log lacks whose vault record `build_trust_over` stood in for, `lacking`, to be one the
/// replay reached: proven at a gap's edge (`Replayed::proved`), whose root it held to that record, or the anchor
/// `parent`, which the replay requires it to reach. A record no gap's edge proves was never compared with the replay.
/// Error cases:
/// - a seq of `lacking` is neither
fn held_to_replay(replayed: &Replayed, parent: CheckpointParent, lacking: &BTreeSet<u64>) -> anyhow::Result<()> {
    let proved: BTreeSet<u64> = replayed.proved.iter().map(|proved| proved.seq).collect();
    let anchor = parent.has_checkpoint.then_some(parent.seq);
    if let Some(seq) = lacking.iter().find(|seq| !proved.contains(seq) && anchor != Some(**seq)) {
        anyhow::bail!(
            "the log lacks the vault's checkpoint at seq {seq}, and no gap's edge proved that a checkpoint entry stood \
             there, so the replay never reached its root"
        );
    }
    Ok(())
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
    build_trust_over(path, chain, domain, (signer, false)).await
}

/// `build_trust`, for a replay that takes the commands a log lacks from ranges published on chain when `gaps`: a
/// checkpoint the log lacks, the anchor included, is then the vault's record of it, which the replay holds the root a
/// gap's edge proves to (`accepted_history_over_gaps`), and the replay alone refuses a log that omits the anchor.
/// Error cases:
/// - as `build_trust`
async fn build_trust_over(
    path: &Path,
    chain: &impl CheckpointChain,
    domain: CheckpointDomain,
    (signer, gaps): (AccountId, bool),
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
    let (mut epochs, mut named) = (BTreeSet::new(), BTreeSet::new());
    let mut candidates = checkpoint_candidates(path, (parent, gaps), (&mut epochs, &mut named))?;
    candidates.retain(|checkpoint| !crate::checkpoints::history::past_cap(checkpoint, chain.max_interval()));
    let candidates = crate::checkpoints::history::without_replaced(candidates);
    let chain_start = (parent, CheckpointParent::default(), &crate::checkpoints::Prior::default());
    let payouts = (epochs, BTreeSet::new());
    let authorities = match gaps {
        true => {
            // A payout may name a checkpoint the log lacks that no later checkpoint names as its parent.
            let named: Vec<CheckpointParent> =
                named.into_iter().map(|(seq, root)| CheckpointParent { has_checkpoint: true, seq, root }).collect();
            accepted_history_over_gaps(chain, &at, domain, chain_start, (&candidates, &named), payouts).await?
        }
        false => accepted_history(chain, &at, domain, chain_start, &candidates, payouts).await?,
    };
    // The store's record of each checkpoint the log lacks, whose prefix and stamp the replay holds a gap to.
    let mut recorded = BTreeMap::new();
    let held: BTreeSet<u64> = candidates.iter().map(|checkpoint| checkpoint.seq).collect();
    let lacking: BTreeSet<u64> = match gaps {
        true => authorities.checkpoints.iter().map(|accepted| accepted.seq).filter(|seq| !held.contains(seq)).collect(),
        false => BTreeSet::new(),
    };
    for &seq in &lacking {
        let stored = chain.stored_checkpoint(&at, seq).await?;
        if !stored.signer.is_zero() {
            recorded.insert(seq, (engine_core::eip712::B256::from(stored.prefix.0), stored.stamp));
        }
    }
    Ok(AuditTrust { parent, authorities, recorded, lacking })
}

/// Reads candidate identities without opening a writer, repairing a manifest, or trusting the log: from a
/// log directory its segments several at once, each parsing only its entries that are not commands
/// (`log::try_uncommanded`), since the replay that follows checks the whole log. Each payout's signer epoch goes into
/// `epochs`, and the checkpoint it proves against, by seq and root, into `named`. With `gaps`, a log that holds no entry
/// for the finalized checkpoint is left to the replay, which refuses it unless a gap's edge proved its root there or
/// the commands it took from chain end there.
/// Error cases:
/// - the path or a segment cannot be read, or the log's entry for the finalized checkpoint names another root
/// - without `gaps`, the log holds no entry for the finalized checkpoint
fn checkpoint_candidates(
    path: &Path,
    (parent, gaps): (CheckpointParent, bool),
    (epochs, named): (&mut BTreeSet<u64>, &mut BTreeSet<(u64, engine_core::eip712::B256)>),
) -> anyhow::Result<Vec<Checkpoint>> {
    let found = fs::metadata(path).with_context(|| format!("no readable log at {}", path.display()))?;
    let mut candidates = Vec::new();
    let mut anchor_found = gaps || !parent.has_checkpoint;
    let mut visit = |entry| {
        if let LogEntry::Withdrawal(withdrawal) = &entry
            && let Some(auth) = &withdrawal.authorization
        {
            epochs.insert(auth.signer_epoch);
            named.insert((auth.checkpoint_seq, auth.checkpoint_root));
        }
        // A rebuilt link is a checkpoint of the chain at its own seq, which the log holds after the commands since it.
        if let LogEntry::Checkpoint(checkpoint)
        | LogEntry::Link(crate::log::LinkEntry { work: crate::checkpoints::Work { checkpoint, .. }, .. }) = entry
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
        // The scan keeps each candidate and each withdrawal's authorization, nothing more, as it reads them.
        let jobs = std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN);
        let keep = |entry| match entry {
            LogEntry::Checkpoint(checkpoint)
            | LogEntry::Link(crate::log::LinkEntry { work: crate::checkpoints::Work { checkpoint, .. }, .. })
                if checkpoint.parent.is_some() && parent.has_checkpoint && checkpoint.seq <= parent.seq =>
            {
                Some(Ok(checkpoint))
            }
            LogEntry::Withdrawal(withdrawal) => withdrawal.authorization.map(Err),
            _ => None,
        };
        // Segments absent between two here are passed over: the replay that follows refuses them unless a range
        // published on chain fills them.
        for found in log::try_uncommanded(path, (jobs, log::Pairing::Withheld), |entry| Ok(keep(entry)))? {
            match found {
                Ok(checkpoint) => visit(LogEntry::Checkpoint(checkpoint))?,
                Err(auth) => scanned.push(auth),
            }
        }
    } else {
        log::read_file(path, &mut visit)?;
    }
    for auth in scanned {
        epochs.insert(auth.signer_epoch);
        named.insert((auth.checkpoint_seq, auth.checkpoint_root));
    }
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
/// A whole replay takes the commands the log lacks from the ranges published on chain that `engine watch` keeps in the
/// directory `published` (`Replay::fill_from`), or with `custody_config` from those its `[availability]` contract
/// holds whose postings the vault holds (`published_on_chain`); a replay in ranges takes none.
/// Error cases:
/// - the custody config cannot be loaded, or names no signer, or the replay fails
/// - the ML-DSA check fails (see `pq::check`), or a snapshot's (see `pq::check_snapshots`)
/// - a published range cannot be read
pub fn audit(
    path: &Path,
    (ranges, published): (Option<(std::path::PathBuf, NonZeroUsize)>, Option<&Path>),
    seals: SealChecks,
    custody_config: Option<std::path::PathBuf>,
    (signer, domain): (Option<(AccountId, engine_wire::PqPublicKey)>, Option<CheckpointDomain>),
    verified: &[crate::VerifiedAttestation],
) -> anyhow::Result<(Audited, PqChecks)> {
    // A replay in ranges takes no range published on chain: each range of the log replays apart, so a log that lacks
    // commands is replayed whole. The caller holds the log to the ranges after either (`check_published`).
    let fill = match ranges {
        None => published.map(crate::availability::published::read_dir).transpose()?.unwrap_or_default(),
        Some(_) => Vec::new(),
    };
    let identities = identities(signer.clone(), verified);
    if let Some(config) = custody_config {
        let cfg = NodeConfig::load(&config)?;
        let (signer, key) = signer.ok_or_else(|| anyhow::anyhow!("--custody-config requires --signer"))?;
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let replayed = match ranges {
            Some((dir, jobs)) => {
                runtime.block_on(replay_ranges_with_custody(path, &dir, &cfg, signer, (seals, &identities), jobs))?
            }
            // With custody, only the ranges the chain holds fill the log, each read back and rehashed to its
            // checkpoint's commitment; the watcher's files are held against the log after (`check_published`).
            None => {
                // A log that lacks nothing replays without them, so a failed read is a warning, and a log that lacks
                // commands is refused for want of them.
                let fill = runtime.block_on(published_on_chain(&cfg)).unwrap_or_else(|e| {
                    tracing::warn!("the ranges published on chain could not be read, so none fills the log: {e:#}");
                    Vec::new()
                });
                runtime
                    .block_on(replay_path_with_custody_filling(path, &cfg, (signer, &identities), (seals, fill)))
                    .map(Audited::from)?
            }
        };
        let (chain, custody) = custody_chain(&cfg)?;
        let checked = (&replayed.snapshots[..], &replayed.proved[..]);
        let checks = runtime.block_on(custody_checks(path, &chain, custody, (signer, key), checked))?;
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
                (seals, fill),
                &identities,
            )
            .map(Audited::from),
        }
        .map(|audited| (audited, PqChecks::default()));
    }
    let trusted = crate::reconcile_signer(signer, verified.first())?;
    match ranges {
        Some((dir, jobs)) => crate::replay_ranges_with_trust(path, &dir, domain, trusted, (seals, &identities), jobs),
        None => {
            crate::sequencer::replay_path_filling(path, domain, trusted, seals, &identities, fill).map(Audited::from)
        }
    }
    .map(|audited| (audited, PqChecks::default()))
}

/// The ranges published on chain whose postings the vault holds, read through `cfg`'s custody quorum from the contract
/// its `[availability]` names; none without that section.
/// Error cases:
/// - the custody section builds no reader, or a read fails (`standing_ranges`)
pub(crate) async fn published_on_chain(
    cfg: &NodeConfig,
) -> anyhow::Result<Vec<crate::availability::published::Published>> {
    let (Some(availability), Some(log_heads)) = (&cfg.availability, &cfg.log_heads) else { return Ok(Vec::new()) };
    let reader = crate::custody::WatchReader::connect(&cfg.custody, log_heads.contract)?;
    let at = reader.observe().await?.at;
    crate::watch::availability::standing_ranges(&reader, availability.contract, at).await
}

/// What a custody audit checks against the vault `chain` reads, in `domain`, once the log at `path` has replayed: the
/// log's ML-DSA halves under `key`, `signer`'s, the hybrid signatures of `snapshots`, the daily snapshots its ranges
/// went on from, where there are any, and each v3 checkpoint, and each the log lacks that a gap's edge `proved`, against
/// what the vault stored of it.
/// Error cases:
/// - the ML-DSA check fails (see `pq::check`), or a snapshot's (see `pq::check_snapshots`)
/// - a stored checkpoint differs from the log's entry, or the proven checkpoint (see `stored::check`)
async fn custody_checks(
    path: &Path,
    chain: &impl CheckpointChain,
    domain: CheckpointDomain,
    (signer, key): (AccountId, engine_wire::PqPublicKey),
    (snapshots, proved): (&[std::path::PathBuf], &[crate::sequencer::replay::Proved]),
) -> anyhow::Result<PqChecks> {
    let log = Some(pq::check(path, chain, domain, (signer, &key)).await?);
    let snapshots = match snapshots {
        [] => None,
        snapshots => Some(pq::check_snapshots(chain, domain, snapshots).await?),
    };
    let stored = Some(stored::check(path, chain, proved).await?);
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
