//! Starts the watcher's dispute follower from a daily snapshot that the vault vouches for.
//!
//! A daily snapshot is a trading server's signed copy of its engine's state at its first checkpoint of each UTC day.
//! Without one, the follower's first pass replays the watcher's copy of the log from its first command. That replay
//! takes about a day for a month of launch flow, and the watcher plays no dispute until it ends. With a snapshot, the
//! first pass replays only the commands after the snapshot's checkpoint.
//!
//! # Trust
//!
//! The trading server's signing key signs the snapshots. The watcher exists to challenge that key, so the key's
//! signature alone is not enough. The watcher therefore limits its candidates to the vault's latest settled checkpoint
//! (`latestPastWindow`) and those before it. A checkpoint is settled once its challenge window has passed and no
//! challenge holds it or an earlier checkpoint. No strike can then reject the checkpoint, and every later game starts
//! from the settled root or a later one. A member's start limits its snapshots by the vault's checkpoint at a final
//! block instead, whose window may still be open.
//!
//! The watcher accepts a snapshot only when every check below passes:
//! - its checkpoint is at or before the latest settled checkpoint;
//! - the watcher's copy has that checkpoint at the snapshot's offset, with the listed root;
//! - the vault has a checkpoint at the snapshot's seq, with the same root, the same signer and the command prefix that
//!   the snapshot carries;
//! - both halves of the snapshot's signature are by that signer and by the PQ key id that the vault records for the
//!   checkpoint's signer epoch;
//! - the replay state that the snapshot carries is consistent with its engine and checkpoint (`Carried::check`);
//! - the engine's state root is the checkpoint's root.
//!
//! # Mechanism
//!
//! The watcher tries a start once in each process, before the follower's first pass. It reads the vault through its
//! custody quorum at the poll's final block. An offset is a checkpoint's place in the log, and each snapshot is of the
//! checkpoint at one offset.
//!
//! The watcher searches its sources in turn: each mirror that `[follow]` lists, then each operator, and last its own
//! directory alone (`daily_snapshots::snapshot_start_trying`). The search of an origin also tries the snapshots that
//! the directory holds, newest first among the origin's. Each source may try at most `TRIED_OFFSETS` offsets and take
//! at most `SOURCE_WAIT` in all. A source that lists false snapshots, or serves them slowly, therefore leaves the
//! sources after it their own tries. A mirror is searched before every operator, so no trading server delays it.
//!
//! A fetch puts each candidate into `snapshots` under the data directory. When `[follow]` sets a bucket, a fetch
//! follows a trading server's redirect only to that bucket's object. Without one, a fetch follows a redirect to any
//! object of the file's name over `http` or `https`, and the file must still match its listing.
//!
//! The watcher pins the state it accepts in the dispute states (`States::pin`), and the follower starts from it. Each
//! rejected snapshot raises Warning `snapshot_start_refused`, and the watcher removes it from the directory and tries
//! an older one. An older snapshot is as safe as a newer one, because the watcher checks each against the vault's
//! settled checkpoint.
//!
//! A failed read of the chain, or a poll with no final block, defers the start to the next poll. So does a failed read
//! of the copy's last checkpoint. The next poll goes on from the source and offset where the search stopped. Once
//! `READ_WAIT` has passed since the first poll that deferred the start, the next poll that would defer it ends the
//! start instead. The follower then replays the copy from its first command, as it does when no snapshot passes.
//! Once a snapshot is pinned, the directory stores that snapshot alone.
//!
//! This module replays no log and stores no state itself. It reads the copy's last checkpoint, and the search reads the
//! checkpoint entry at each candidate's offset. The follower and the store are in `crate::dispute::states`.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use alloy::primitives::{Address, B256, Bytes};
use alloy::sol_types::SolCall;
use anyhow::{Context, ensure};
use engine_core::types::AccountId;
use tracing::{debug, info, warn};

use crate::checkpoints::store::latestPastWindowCall;
use crate::custody::{BlockRef, WatchReader};
use crate::daily_snapshots::{
    AcceptedRoots, Bounds, Fetching, Signed, SnapshotBucket, Unread, drop_listed, keep_only, snapshot_start_trying,
    snapshots_prefix,
};
use crate::dispute::states::States;
use crate::log::CheckpointDomain;
use crate::standby::archive::ArchiveClient;
use crate::tee::SignerPair;
use crate::watch::WatchConfig;
use crate::watch::availability::chain::AvailabilityChain;
use crate::watch::prove::posted::signerPqAtEpochCall;

/// The directory under the watcher's data directory that stores the daily snapshot its disputes start from.
pub(crate) const SNAPSHOTS_DIR: &str = "snapshots";
/// The most offsets that the search of one source tries, newest first. Seven offsets are a week of daily snapshots. A
/// replay from a snapshot a week old takes about a quarter of the time of a replay of a month of launch flow.
const TRIED_OFFSETS: usize = 7;
/// The most time that the searches of one source may take in all. It is as long as the fetch of one snapshot may take
/// (`daily_snapshots::fetch`). A source that serves slowly therefore delays the start by about that much at most.
const SOURCE_WAIT: Duration = Duration::from_secs(30 * 60);
/// How long a start may still defer, counted from the first poll that deferred the start. After that, the next poll
/// that would defer the start ends it, and the follower replays the copy from its first command. That replay takes
/// about a day for a month of launch flow, so ten minutes of waiting cost little beside it.
const READ_WAIT: Duration = Duration::from_secs(10 * 60);

/// The vault's record of a checkpoint it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Record {
    /// The checkpoint's state root.
    pub root: B256,
    /// The command prefix after the checkpoint's command.
    pub prefix: B256,
    /// The address that signed the checkpoint.
    pub signer: AccountId,
    /// The signer epoch under which the vault accepted the checkpoint.
    pub epoch: u64,
}

/// The reads of the vault that a start makes, all at one block.
pub(crate) trait SettledVault: Sync {
    /// Returns the seq of the vault's latest settled checkpoint, or none while no checkpoint is settled.
    /// Error cases:
    /// - the read fails
    fn settled(&self) -> impl Future<Output = anyhow::Result<Option<u64>>> + Send;

    /// Returns the vault's record of the checkpoint at `seq`. Returns none where the vault holds no checkpoint there,
    /// as at a checkpoint that a strike rejected.
    /// Error cases:
    /// - the read fails
    fn record(&self, seq: u64) -> impl Future<Output = anyhow::Result<Option<Record>>> + Send;

    /// Returns the PQ key id that the vault records for signer epoch `epoch`. The id is zero for an epoch with no
    /// ML-DSA key.
    /// Error cases:
    /// - the read fails
    fn pq_key_id(&self, epoch: u64) -> impl Future<Output = anyhow::Result<B256>> + Send;

    /// Returns the signer of each epoch from the first to `epoch`.
    /// Error cases:
    /// - a read fails
    fn signers(&self, epoch: u64) -> impl Future<Output = anyhow::Result<BTreeSet<AccountId>>> + Send;
}

/// The vault, read through the watcher's custody quorum at one agreed block.
pub(crate) struct AtBlock<'a> {
    pub reader: &'a WatchReader,
    pub at: BlockRef,
}

impl AtBlock<'_> {
    /// Returns the result of the view call `call` to `to` at this block.
    /// Error cases:
    /// - the providers have no quorum on the call, or its result does not decode
    async fn view<C: SolCall + Send>(&self, to: Address, call: C) -> anyhow::Result<C::Return> {
        let data = Bytes::from(call.abi_encode());
        let out = AvailabilityChain::view(self.reader, self.at, "replay_dispute_snapshot", to, data).await?;
        C::abi_decode_returns(&out).context("decoding a read of the vault for a snapshot start")
    }
}

impl SettledVault for AtBlock<'_> {
    async fn settled(&self) -> anyhow::Result<Option<u64>> {
        let store = crate::checkpoints::store::address(AccountId(self.reader.vault().into_array()));
        let past = self.view(store, latestPastWindowCall {}).await?;
        Ok(past.found.then_some(past.seq))
    }

    async fn record(&self, seq: u64) -> anyhow::Result<Option<Record>> {
        let stored = self.reader.stored(self.at, seq).await?;
        // The store returns an empty record for a checkpoint it does not hold.
        Ok((!stored.signer.is_zero()).then(|| Record {
            root: stored.root,
            prefix: stored.prefix,
            signer: AccountId(stored.signer.into_array()),
            epoch: stored.epoch,
        }))
    }

    async fn pq_key_id(&self, epoch: u64) -> anyhow::Result<B256> {
        self.view(self.reader.vault(), signerPqAtEpochCall { epoch }).await
    }

    async fn signers(&self, epoch: u64) -> anyhow::Result<BTreeSet<AccountId>> {
        self.reader.signers(self.at, epoch).await
    }
}

/// The roots and signer pairs that the vault accepted, as `snapshot_start_trying` reads them.
struct Accepted<'a, V>(&'a V);

impl<V: SettledVault> AcceptedRoots for Accepted<'_, V> {
    /// Returns the root of the checkpoint that the vault holds at `seq`. Returns none where the vault holds none, or
    /// where the read fails. The start reads the record again before it accepts a snapshot (`take`).
    async fn root_at(&self, seq: u64) -> Option<B256> {
        self.0.record(seq).await.ok().flatten().map(|record| record.root)
    }

    /// Returns the pair of the checkpoint that the vault holds at `seq`. The pair is the checkpoint's signer and the
    /// PQ key id of its signer epoch.
    /// Error cases:
    /// - a read fails, marked `Unread`, which ends the search with no alert
    /// - the vault holds no checkpoint at `seq`
    async fn signer_at(&self, seq: u64) -> anyhow::Result<SignerPair> {
        let record = self.0.record(seq).await.map_err(|e| unread(e, "the vault's record of the checkpoint"))?;
        let record = record.with_context(|| format!("the vault holds no checkpoint at seq {seq}"))?;
        let read = self.0.pq_key_id(record.epoch).await;
        let pq_key_id = read.map_err(|e| unread(e, "the PQ key id of the checkpoint's signer epoch"))?;
        Ok(SignerPair { address: record.signer, pq_key_id })
    }
}

/// How a start ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Start {
    /// The state after this many commands is pinned.
    Pinned(u64),
    /// No snapshot is pinned, and the follower replays the copy from its first command.
    Whole,
    /// A read failed, the custody quorum admitted no provider, or the poll had no final block. The next poll tries
    /// again.
    Later,
}

/// What one start may spend: `TRIED_OFFSETS`, `SOURCE_WAIT` and `READ_WAIT`, or less in a test.
#[derive(Clone, Copy, Debug)]
struct Limits {
    /// The most offsets that the search of one source tries.
    offsets: usize,
    /// The most time that the searches of one source take in all.
    source: Duration,
    /// How long the start may still defer, counted from its first deferral.
    read: Duration,
}

/// How far a start has gone through its sources. A deferred start goes on from here at the next poll.
#[derive(Debug, Default)]
struct Progress {
    /// The source that the start is at. It is an index into `origins`. It equals the number of origins while the start
    /// searches its own directory.
    source: usize,
    /// The offsets of that source at which every candidate failed. A snapshot that `take` rejected counts as one.
    offsets: usize,
    /// The seq below which the next search of that source starts. It tries no offset that it passed before.
    keep_from: Option<u64>,
    /// The time that the searches of that source have taken.
    spent: Duration,
}

/// Where the watcher's dispute follower fetches the daily snapshots it may start from, and where it stores them.
pub(crate) struct Snapshots {
    dir: PathBuf,
    client: ArchiveClient,
    /// The origins whose manifests list the snapshots, mirrors first and then operators.
    origins: Vec<String>,
    /// The bucket that `[follow]` sets, if any. When it is set, a trading server's redirect may lead only there.
    bucket: Option<SnapshotBucket>,
    /// How far the start has gone.
    progress: Progress,
    /// Whether an origin has answered, with its manifest or with a `404`.
    answered: bool,
    /// When the first poll that deferred the start began waiting for its reads.
    waiting_since: Option<Instant>,
    limits: Limits,
}

impl Snapshots {
    /// Returns where the watcher that `cfg` describes fetches its snapshots. It fetches from `[follow]`'s mirrors and
    /// then its operators, and from its bucket. It stores the snapshots in `snapshots` under its data directory.
    /// Error cases:
    /// - the archive's client cannot be built, or the vault or the bucket's URL does not parse
    pub(crate) fn for_watch(cfg: &WatchConfig) -> anyhow::Result<Self> {
        let follow = &cfg.follow;
        let client =
            crate::standby::archive::archive_client(follow.danger_accept_invalid_certs)?.with_mirrors(&follow.mirrors);
        let vault: AccountId = cfg.custody.vault.parse().context("custody.vault")?;
        let bucket = follow
            .bucket
            .as_deref()
            .map(|public| {
                let public = public.parse().with_context(|| format!("follow.bucket {public}"))?;
                SnapshotBucket::new(&public, &snapshots_prefix(cfg.custody.chain_id, vault))
            })
            .transpose()?;
        let origins = follow.mirrors.iter().chain(&follow.operators).cloned().collect();
        Ok(Self::new(cfg.data_dir.join(SNAPSHOTS_DIR), client, origins, bucket))
    }

    /// Returns where snapshots are fetched with `client` from `origins` and stored in `dir`. When `bucket` is set, a
    /// redirect is followed only to it.
    pub(crate) fn new(
        dir: PathBuf,
        client: ArchiveClient,
        origins: Vec<String>,
        bucket: Option<SnapshotBucket>,
    ) -> Self {
        let limits = Limits { offsets: TRIED_OFFSETS, source: SOURCE_WAIT, read: READ_WAIT };
        Self {
            dir,
            client,
            origins,
            bucket,
            progress: Progress::default(),
            answered: false,
            waiting_since: None,
            limits,
        }
    }

    /// Returns these snapshots, the search of each source trying at most `offsets` offsets, for a test.
    #[cfg(test)]
    fn trying(mut self, offsets: usize) -> Self {
        self.limits.offsets = offsets;
        self
    }

    /// Returns these snapshots, each source's searches taking at most `source` and the start waiting at most `read`
    /// for failed reads, for a test.
    #[cfg(test)]
    fn waiting(mut self, source: Duration, read: Duration) -> Self {
        self.limits.source = source;
        self.limits.read = read;
        self
    }

    /// Pins in `states` the state of the first snapshot that passes every check in the module documentation. The
    /// copy is at `copy`, a log in `domain`. The vault is read through `vault`, which is `None` when the poll has no
    /// final block.
    ///
    /// It returns `Start::Pinned` with the position pinned, which is the number of commands the snapshot holds. It
    /// returns `Start::Whole` in each of these cases:
    /// - no snapshot passes;
    /// - the vault has settled no checkpoint;
    /// - the copy holds no checkpoint.
    ///
    /// After a failed read, or with no final block, it returns what `unread` returns. Each rejected snapshot raises
    /// Warning `snapshot_start_refused`.
    pub(crate) async fn start(
        &mut self,
        vault: Option<&impl SettledVault>,
        (copy, domain): (&Path, CheckpointDomain),
        states: &Arc<States>,
    ) -> Start {
        let outcome = match vault {
            Some(vault) => self.try_start(vault, (copy, domain), states).await,
            None => Err(anyhow::Error::new(Unread).context("the poll has no final block to read the vault at")),
        };
        match outcome {
            Ok(Some(position)) => Start::Pinned(position),
            Ok(None) => Start::Whole,
            Err(e) if e.is::<Unread>() => self.unread(e),
            Err(e) => {
                warn!(alert = "snapshot_start_refused", "the disputes replay the whole copy: {e:#}");
                Start::Whole
            }
        }
    }

    /// Returns `Start::Later` for a start that the failed read `e` stopped, until `READ_WAIT` has passed since the
    /// first poll that deferred the start. After that, it raises Warning `snapshot_start_refused` and returns
    /// `Start::Whole`. The custody quorum's failure to admit a provider counts as a failed read.
    pub(crate) fn unread(&mut self, e: anyhow::Error) -> Start {
        let since = *self.waiting_since.get_or_insert_with(Instant::now);
        let waited = since.elapsed();
        if waited < self.limits.read {
            info!(?waited, "the disputes' start from a daily snapshot waits for the next poll: {e:#}");
            return Start::Later;
        }
        warn!(alert = "snapshot_start_refused", "the disputes replay the whole copy: {e:#}");
        Start::Whole
    }

    /// Returns the position pinned. It searches each source in turn, from where `progress` stands, as the module
    /// documentation describes. It returns none in each of these cases:
    /// - no source has a snapshot that passes;
    /// - the vault has settled no checkpoint;
    /// - the copy holds no checkpoint.
    ///
    /// When the origins are searched and none of them answered, it raises Warning `snapshot_start_refused`.
    /// Error cases:
    /// - a read fails before a snapshot is pinned, marked `Unread`
    /// - the vault holds no record of its settled checkpoint
    async fn try_start(
        &mut self,
        vault: &impl SettledVault,
        (copy, domain): (&Path, CheckpointDomain),
        states: &Arc<States>,
    ) -> anyhow::Result<Option<u64>> {
        let Some((limit, signers)) = self.limit(vault, copy).await? else { return Ok(None) };
        while self.progress.source <= self.origins.len() {
            let searched = self.search_source(vault, (limit, &signers), (copy, domain), states).await?;
            if let Some(position) = searched {
                return Ok(Some(position));
            }
            let next = self.progress.source + 1;
            if next == self.origins.len() && !self.answered {
                warn!(alert = "snapshot_start_refused", "no origin's daily snapshot manifest could be read");
            }
            self.progress = Progress { source: next, ..Progress::default() };
        }
        info!(limit, "no daily snapshot passes its checks: the disputes replay the whole copy");
        Ok(None)
    }

    /// Returns the position pinned from the source that `progress` is at. Returns none once that source has no
    /// candidate left, has tried `TRIED_OFFSETS` offsets, or has taken `SOURCE_WAIT`. Candidates are no newer than
    /// `limit`, and of the checkpoints of `signers`. The search of an origin also tries the snapshots in the directory.
    /// After each snapshot that `take` rejects, the search removes that snapshot and tries older ones.
    /// Error cases:
    /// - a read fails before a snapshot is pinned, marked `Unread`
    async fn search_source(
        &mut self,
        vault: &impl SettledVault,
        (limit, signers): (u64, &BTreeSet<AccountId>),
        (copy, domain): (&Path, CheckpointDomain),
        states: &Arc<States>,
    ) -> anyhow::Result<Option<u64>> {
        let origin = self.origins.get(self.progress.source).cloned();
        let source = origin.as_deref().unwrap_or("the watcher's own directory").to_owned();
        let origins = origin.as_slice();
        let fetching =
            origin.as_ref().map(|_| Fetching { client: &self.client, origins, bucket: self.bucket.as_ref() });
        while self.progress.offsets < self.limits.offsets {
            let bounds = Bounds { finalized: limit, before: None, keep_from: self.progress.keep_from };
            let left = self.limits.offsets - self.progress.offsets;
            let (ids, roots) = ((domain, signers), Accepted(vault));
            let search = snapshot_start_trying(fetching, (&self.dir, copy), ids, bounds, &roots, left);
            let began = Instant::now();
            let searched = tokio::time::timeout(self.limits.source.saturating_sub(self.progress.spent), search).await;
            self.progress.spent += began.elapsed();
            let Ok(tried) = searched else {
                let limit = self.limits.source;
                warn!(
                    alert = "snapshot_start_refused",
                    %source,
                    "the search of {source} for daily snapshots took longer than {limit:?} in all, so the start tries \
                     the next source"
                );
                return Ok(None);
            };
            self.answered |= origin.is_some() && tried.answered;
            for listing in &tried.refused {
                if let Err(e) = drop_listed(&self.dir, listing) {
                    warn!(seq = listing.seq, "a rejected daily snapshot was not removed: {e:#}");
                }
            }
            self.progress.offsets += tried.offsets;
            self.progress.keep_from = tried.passed.or(self.progress.keep_from);
            // The search stops at a failed read, which is no proof against the snapshot it was checking.
            if let Some(e) = tried.unread {
                return Err(e);
            }
            let Some((signed, listing)) = tried.found else { return Ok(None) };
            let file = signed.path.clone();
            match take(signed, vault, states.clone()).await {
                Ok(position) => {
                    info!(
                        seq = listing.seq,
                        position, %source, "the disputes start from a daily snapshot the vault vouches for"
                    );
                    if let Err(e) = keep_only(&self.dir, &listing) {
                        warn!("the disputes' other daily snapshots were not removed: {e:#}");
                    }
                    return Ok(Some(position));
                }
                Err(e) if e.is::<Unread>() => return Err(e),
                Err(e) => {
                    warn!(
                        alert = "snapshot_start_refused",
                        seq = listing.seq,
                        "the disputes do not start from daily snapshot {}: {e:#}",
                        file.display()
                    );
                    if let Err(e) = drop_listed(&self.dir, &listing) {
                        warn!(seq = listing.seq, "a rejected daily snapshot was not removed: {e:#}");
                    }
                    self.progress.offsets += 1;
                    self.progress.keep_from = Some(listing.seq);
                }
            }
        }
        Ok(None)
    }

    /// Returns the seq that no snapshot may pass, with the vault's signers through the settled checkpoint's epoch. The
    /// seq is the vault's latest settled checkpoint or the copy's last checkpoint, whichever is earlier. Returns none
    /// while the vault has settled no checkpoint, or while the copy has none.
    /// Error cases:
    /// - a read of the vault, or of the copy's last checkpoint, fails, marked `Unread`
    /// - the vault holds no record of its settled checkpoint
    /// - the read of the copy's last checkpoint does not finish
    async fn limit(
        &self,
        vault: &impl SettledVault,
        copy: &Path,
    ) -> anyhow::Result<Option<(u64, BTreeSet<AccountId>)>> {
        let read = vault.settled().await.map_err(|e| unread(e, "the vault's latest settled checkpoint"))?;
        let Some(settled) = read else {
            info!("the vault has settled no checkpoint: the disputes replay the whole copy");
            return Ok(None);
        };
        let record = vault.record(settled).await.map_err(|e| unread(e, "the vault's settled checkpoint"))?;
        let record = record.with_context(|| format!("the vault holds no record of its settled seq {settled}"))?;
        // Signer epochs never decrease, so every snapshot at or before the settled checkpoint is of one of these.
        let signers = vault.signers(record.epoch).await.map_err(|e| unread(e, "the vault's signers"))?;
        // The read scans the copy's newest segments, so it runs on a blocking thread. It may fail while the copy's
        // writer starts a segment, so a failure is retried.
        let scanned = {
            let copy = copy.to_owned();
            tokio::task::spawn_blocking(move || crate::log::last_checkpoint(&copy)).await
        };
        let copied = scanned.context("reading the copy's last checkpoint did not finish")?;
        let copied = copied.map_err(|e| unread(e, "the copy's last checkpoint"))?;
        let Some(copied) = copied else {
            info!("the copy holds no checkpoint: the disputes replay the whole copy");
            return Ok(None);
        };
        debug!(settled, copied = copied.seq, "the disputes' snapshot start is limited");
        Ok(Some((settled.min(copied.seq), signers)))
    }
}

/// Pins `signed`'s state in `states`, and returns the position pinned, which is the number of commands the snapshot
/// holds. It first checks the vault's record of the snapshot's checkpoint, and then the engine. The engine's checks
/// and its pinning run on a blocking thread.
/// Error cases:
/// - the vault's record cannot be read, marked `Unread`
/// - the vault holds no checkpoint at the snapshot's seq
/// - the vault's checkpoint there has another root, signer or command prefix
/// - the snapshot carries no replay state, or one that does not count the commands through its checkpoint
/// - the replay state is not consistent with the engine and the checkpoint (`Carried::check`)
/// - the engine's state root is not the checkpoint's root, or the engine does not encode
async fn take(signed: Signed, vault: &impl SettledVault, states: Arc<States>) -> anyhow::Result<u64> {
    let crate::daily_snapshots::DailySnapshot { offset, checkpoint, mut engine, carried, .. } = signed.snapshot;
    let seq = offset.seq;
    let record = vault.record(seq).await.map_err(|e| unread(e, "the vault's record of the snapshot's checkpoint"))?;
    let record = record.with_context(|| format!("the vault holds no checkpoint at seq {seq}"))?;
    let root: B256 = checkpoint.root.parse().context("the checkpoint's root")?;
    ensure!(record.root == root, "the vault holds root {} at seq {seq}, not {root}", record.root);
    let signer: AccountId = checkpoint.signer.parse().context("the checkpoint's signer")?;
    ensure!(
        record.signer == signer,
        "the vault's checkpoint at seq {seq} is signed by {}, not {signer}",
        record.signer
    );
    let carried = carried.context("the snapshot carries no replay state")?;
    ensure!(
        record.prefix == carried.command_prefix,
        "the vault holds command prefix {} at seq {seq}, not the carried {}",
        record.prefix,
        carried.command_prefix
    );
    ensure!(
        seq.checked_add(1) == Some(carried.commands),
        "the replay state counts {} commands, not those through seq {seq}",
        carried.commands
    );
    let checked = tokio::task::spawn_blocking(move || {
        carried.check(&engine, &checkpoint)?;
        let reached = B256::from(engine.state_root());
        ensure!(reached == root, "the snapshot's engine reaches root {reached}, not its checkpoint's");
        let prefix = carried.command_prefix.0;
        states.pin(carried.commands, &engine, (prefix, prefix))?;
        Ok(carried.commands)
    });
    checked.await.context("checking a daily snapshot's engine did not finish")?
}

/// Returns `e`, a failed read of `what`, marked `Unread`.
fn unread(e: anyhow::Error, what: &str) -> anyhow::Error {
    e.context(Unread).context(format!("reading {what}"))
}

#[cfg(test)]
mod tests;
