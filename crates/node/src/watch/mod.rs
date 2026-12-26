//! `engine watch`: a separate process, outside the enclave and holding no key of the node's, that follows the
//! operator in effect's signed stream and the public archive into a copy of the log, replays it, and checks every
//! checkpoint the vault accepts, and every head the LogHeads contract holds, against the replay. It pages when
//! something does not hold: Critical `watch_root_mismatch` for a posted root the replay does not reach,
//! Critical `watch_head_mismatch` for a head whose link the copy does not hold, Critical `watch_head_forged` for such a
//! head whose ML-DSA half does not verify, Critical `watch_checkpoint_mismatch` for a posted checkpoint whose fields the
//! vault's checkpoint store keeps differ from the copy's checkpoint entry at its seq, and Warning `watch_log_missing`
//! for commands a posting names that the copy cannot get. It keeps the signed heads it sees. With `[prove]`, it proves
//! on chain each conflict between two signed artefacts of one signer epoch it holds and collects the rewards its
//! proofs claim (`prove`).
//!
//! The chain is read through the custody providers as a strict-majority quorum (`custody::WatchReader`), and the
//! copy is the one a standby builds (`standby::Follower`): the host that carries a connection can delay or drop
//! bytes but forges no frame, seal or checkpoint, and an operator whose log no longer extends the copy is paged.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use clap::Args;
use engine_core::eip712::B256;
use engine_core::types::AccountId;
use tokio::signal::ctrl_c;
use tokio::signal::unix::{SignalKind, signal};
use tokio::time::sleep;
use tracing::{error, info, warn};

use crate::custody::{BlockRef, Observed, WatchReader};
use crate::watch::chain::HeadVerdict;

/// A posted head under its signer epoch: `(epoch, (seq, link))`.
type EpochHead = (u64, (u64, B256));
use crate::telemetry::{Telemetry, init_worker_telemetry};

pub(crate) mod availability;
mod bucket;
mod chain;
mod check;
mod config;
pub use self::config::WatchConfig;
mod evidence;
mod following;
mod held;
mod judge;
mod prove;
mod state;
#[cfg(test)]
mod tests;

use self::chain::{Scan, WatchChain};
use self::check::Checks;
use self::following::{Deployment, Following};
use self::state::StateFile;

/// How long the alerts already logged get to be delivered after a shutdown signal.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);
/// How long the watcher waits before it reads the chain again for its start.
const START_RETRY: Duration = Duration::from_secs(5);

#[derive(Args)]
pub struct WatchArgs {
    /// The watcher's config: the deployment, the operators to follow and where alerts go.
    #[arg(short, long)]
    config: PathBuf,
    /// Accept plain HTTP to loopback and a certificate check that is off, for development against a dev node.
    /// Refused in a production build.
    #[arg(long)]
    allow_mock: bool,
}

/// `run` on a multi-threaded runtime of its own, the replay's blocking opens included.
/// Error cases:
/// - the runtime cannot be built, or see `run`
pub fn run_blocking(args: WatchArgs) -> anyhow::Result<()> {
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(run(args))
}

/// Runs the watcher until a shutdown signal or until a task it depends on stops, then delivers the alerts
/// already logged.
/// Error cases:
/// - `--allow-mock` in a production build, or the config, a webhook variable, the data directory or the alert
///   outbox cannot be loaded or opened
/// - the copy cannot be opened or its progress cannot be written, or alert routing stops
pub async fn run(args: WatchArgs) -> anyhow::Result<()> {
    ensure!(!(args.allow_mock && cfg!(feature = "production")), "--allow-mock is refused in a production build");
    let cfg = WatchConfig::load(&args.config, args.allow_mock)?;
    let Telemetry { metrics, alerts, pages_critical } =
        init_worker_telemetry(&cfg.logging.level, &cfg.alerts.critical, &cfg.alerts.warning, |var| {
            std::env::var(var).ok()
        })?;
    if !pages_critical {
        ensure!(args.allow_mock, "no alerts.critical webhook: nobody would be paged for a false checkpoint");
        warn!("no alerts.critical webhook: Critical alerts are only logged");
    }
    let listener = crate::metrics::bind(cfg.metrics.listen).await?;
    let mut routing = alerts.spawn(cfg.alerts.episode_quiet, &cfg.alerts.outbox).await?;
    // Ends an episode a previous run's `watch_stopped` left open in the outbox.
    info!(alert_resolved = "watch_stopped", "the watcher started");
    let outcome = tokio::select! {
        result = crate::metrics::alongside(listener, metrics, watch(&cfg)) => result,
        stopped = routing.stopped() => Err(stopped),
        () = shutdown_signal() => Ok(()),
    };
    if let Err(e) = &outcome {
        error!(alert = "watch_stopped", "the watcher stopped and the vault is no longer watched: {e:#}");
    }
    routing.drain(SHUTDOWN_GRACE).await;
    outcome
}

/// Resolves on ctrl-c or SIGTERM.
async fn shutdown_signal() {
    let mut term = signal(SignalKind::terminate()).expect("installing the SIGTERM handler");
    tokio::select! {
        _ = ctrl_c() => {}
        _ = term.recv() => {}
    }
    info!("shutdown signal received");
}

/// Opens the copy and watches the vault forever.
/// Error cases:
/// - the custody section does not build a reader, the copy cannot be opened, or the progress cannot be written
async fn watch(cfg: &WatchConfig) -> anyhow::Result<()> {
    let chain = WatchReader::connect(&cfg.custody, cfg.log_heads).context("the custody quorum")?;
    let mut watcher = Watcher::open(cfg, chain).await?;
    loop {
        watcher.step().await?;
        watcher.availability().await;
    }
}

/// What the watcher holds.
pub(crate) struct Watcher<'a, C> {
    cfg: &'a WatchConfig,
    chain: C,
    scan: Scan,
    checks: Checks,
    following: Following,
    heads: evidence::Heads,
    /// Every signed head the stream delivers, as it arrives.
    head_rx: tokio::sync::mpsc::UnboundedReceiver<crate::log_heads::SignedHead>,
    state: StateFile,
    /// The checkpoints judged to match that this pass or the open postings still hold, so a pass over the same
    /// events asks nothing of the copy again.
    matched: BTreeSet<(u64, B256)>,
    /// The postings that differed from the replay or named commands the copy could not get, with where each was seen:
    /// judged at every poll until they match, whatever the walk has passed.
    open_postings: BTreeMap<(u64, B256), judge::Seen>,
    /// The open postings the progress file holds.
    saved_open: Vec<(u64, B256)>,
    /// The seq of the head `LogHeads` held at the last poll, whose link the replica keeps while it is the newest.
    last_head: Option<u64>,
    /// The alerts open now, to resolve the ones a poll no longer finds.
    open: BTreeSet<judge::Open>,
    /// The signer of the vault at the last read, whose log is followed.
    signer: AccountId,
    /// Since when the chain has not read.
    unreadable: Option<Instant>,
    /// The last posted head whose ML-DSA half was checked, and what the check found.
    head_checked: Option<(EpochHead, HeadVerdict)>,
    /// The last posted head whose check could not be read, whose failure is logged once.
    head_unread: Option<EpochHead>,
    /// What the vault's checkpoint store keeps of each posting not yet matched, read before it is judged.
    stored: BTreeMap<(u64, B256), crate::checkpoints::store::StoredCheckpoint>,
    /// The proofs of a watcher that proves (`[prove]`).
    prover: Option<prove::Prover>,
    /// The availability challenges' published ranges and the watcher's own challenges, with `[availability]`.
    availability: Option<availability::Watch>,
    /// The agreed block the last poll read and its time.
    observed: Option<(BlockRef, u64)>,
}

/// The gas the prover keeps beyond an estimate for a strike's promotion, which the proof scenario holds to the deployed
/// `FaultProof.PROMOTION_GAS`.
#[cfg(test)]
pub(crate) const PROMOTION_GAS: u64 = prove::PROMOTION_GAS;

/// The copy of the log a test opens a watcher over, which nothing else can give.
#[cfg(test)]
type GivenCopy = crate::standby::Follower;
#[cfg(not(test))]
type GivenCopy = std::convert::Infallible;

impl<'a, C: WatchChain> Watcher<'a, C> {
    /// Reads the vault until the providers agree, opens the copy for the signers it records, and picks up the
    /// progress a previous run kept, the proofs' included.
    /// Error cases:
    /// - the data directory or the progress file cannot be read or written, or the copy cannot be opened
    /// - `[prove]`'s key file cannot be read, or holds a key of the deployment's (`prove::Prover::open`)
    /// - `[availability]`'s directory or its challenger's key file cannot be read, or the challenger shares `[prove]`'s
    ///   account (`availability::apart`)
    pub(super) async fn open(cfg: &'a WatchConfig, chain: C) -> anyhow::Result<Self> {
        Self::open_from(cfg, chain, None).await
    }

    /// `open`, over `copy`, a copy of the log already open rather than one fetched from an operator's archive.
    /// Error cases:
    /// - as `open`'s
    #[cfg(test)]
    pub(crate) async fn open_over(
        cfg: &'a WatchConfig,
        chain: C,
        copy: crate::standby::Follower,
    ) -> anyhow::Result<Self> {
        Self::open_from(cfg, chain, Some(copy)).await
    }

    /// `open`, over `copy` when a test gives one, else over the copy `Following::open` opens and follows.
    /// Error cases:
    /// - as `open`'s
    async fn open_from(cfg: &'a WatchConfig, chain: C, copy: Option<GivenCopy>) -> anyhow::Result<Self> {
        let dir = &cfg.data_dir;
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let state = StateFile::in_dir(dir);
        let vault: AccountId = cfg.custody.vault.parse().context("custody.vault")?;
        let evm = cfg.custody.evm.as_ref().context("custody.evm")?;
        let kept =
            state.load()?.filter(|kept| kept.chain_id == cfg.custody.chain_id && kept.vault == cfg.custody.vault);
        let settled = kept.as_ref().map_or(evm.start_block.saturating_sub(1), |kept| kept.settled_through);
        let carried: Vec<(u64, B256)> = kept.map(|kept| kept.open).unwrap_or_default();
        let range = evm.max_block_range;
        let mut scan = Scan::after(settled);
        let mut unreadable = None;
        let (observed, signers, refused) = loop {
            let read = async {
                let (observed, signers) = read_start(&chain, &mut scan, range).await?;
                let refused = match &cfg.prove {
                    Some(_) => prove::deployment_keys(&chain, observed.at, vault.0.into(), &signers).await?,
                    None => Vec::new(),
                };
                anyhow::Ok((observed, signers, refused))
            };
            match read.await {
                Ok(read) => break read,
                Err(e) => {
                    note_unreadable(&mut unreadable, cfg.log_grace, &e);
                    sleep(START_RETRY).await;
                }
            }
        };
        note_readable(&mut unreadable);
        let prover = cfg
            .prove
            .as_ref()
            .map(|prove| {
                let deployment = (cfg.custody.chain_id, vault.0.into(), cfg.log_heads);
                prove::Prover::open(prove, deployment, (range, evm.start_block), dir, &refused)
            })
            .transpose()?;
        let deployment = Deployment { chain_id: cfg.custody.chain_id, vault };
        // The replay of the copy keeps the checkpoint and link at each seq the vault has posted, and the link at the
        // posted head's, which it would drop once past its retention windows: a seq it has passed with no entry holds
        // no root, and a head whose link it dropped is never compared.
        let posted: Vec<(u64, B256)> = scan
            .events()
            .iter()
            .map(|event| (event.seq, event.root))
            .chain(observed.latest)
            .chain(carried.iter().copied())
            .collect();
        let (following, head_rx) = match copy {
            #[cfg(test)]
            Some(copy) => {
                let following = Following::over(copy, deployment, cfg.follow.clone());
                let heads = following.heads();
                (following, heads)
            }
            #[cfg(not(test))]
            Some(never) => match never {},
            None => {
                let at_start = (&posted[..], observed.head.map(|(seq, _)| seq));
                Following::open(&dir.join("copy"), deployment, &cfg.follow, (observed.signer, &signers), at_start)
                    .await?
            }
        };
        let ranges = crate::availability::published::Ranges::default();
        let availability = match &cfg.availability {
            Some(section) => Some(availability::Watch::open(section, dir, cfg.custody.chain_id, ranges.clone())?),
            None => None,
        };
        availability::apart(
            prover.as_ref().map(prove::Prover::address),
            availability.as_ref().and_then(availability::Watch::challenger),
        )?;
        let mut following = following;
        if availability.is_some()
            && let Some(follower) = following.follower()
        {
            follower.hold_to(ranges);
        }
        let mut watcher = Self {
            availability,
            observed: Some((observed.at, observed.time)),
            cfg,
            chain,
            scan,
            checks: Checks::new(cfg.log_grace),
            following,
            heads: evidence::Heads::open(&dir.join("evidence"))?,
            head_rx,
            state,
            matched: BTreeSet::new(),
            open_postings: carried.iter().map(|posting| (*posting, judge::Seen::Carried)).collect(),
            saved_open: carried,
            last_head: None,
            open: BTreeSet::new(),
            signer: observed.signer,
            unreadable: None,
            head_checked: None,
            head_unread: None,
            stored: BTreeMap::new(),
            prover,
        };
        // What the start read is judged at once, so a restart pages for a posting it finds already there and the
        // first poll does not walk the history again.
        watcher.check_head(&observed).await;
        watcher.read_stored(&observed).await;
        watcher.judge(&observed)?;
        watcher.prove(&observed).await?;
        Ok(watcher)
    }

    /// One poll: reads the chain while the copy follows the operator, then judges what the chain shows and proves
    /// what it can.
    /// Error cases:
    /// - the progress, a head or the proofs' progress cannot be written
    pub(crate) async fn step(&mut self) -> anyhow::Result<()> {
        let started = Instant::now();
        let (poll, enclave) = (self.cfg.poll_interval, self.signer);
        let range = self.cfg.custody.evm.as_ref().map_or(1, |evm| evm.max_block_range);
        let read = {
            let Self { following, chain, scan, heads, head_rx, .. } = self;
            following
                .step(enclave, poll, async {
                    let reading = async {
                        let read = read_chain(&*chain, scan, range).await;
                        sleep(poll.saturating_sub(started.elapsed())).await;
                        read
                    };
                    // Each signed head is kept as the stream delivers it, not as the newest of the poll.
                    let keeping = async {
                        while let Some(head) = head_rx.recv().await {
                            heads.keep(head);
                        }
                    };
                    tokio::select! {
                        read = reading => read,
                        () = keeping => unreachable!("the link outlives the watcher's steps"),
                    }
                })
                .await
        };
        match read {
            Ok(observed) => {
                note_readable(&mut self.unreadable);
                self.signer = observed.signer;
                self.observed = Some((observed.at, observed.time));
                // With no operator serving, a copy that trails what the vault accepted catches up from the bucket.
                let posted: Vec<(u64, B256)> = self
                    .scan
                    .events()
                    .iter()
                    .map(|event| (event.seq, event.root))
                    .chain(observed.latest)
                    .chain(self.open_postings.keys().copied())
                    .collect();
                self.following.catch_up_from_bucket(&posted).await;
                self.check_head(&observed).await;
                self.read_stored(&observed).await;
                self.judge(&observed)?;
                self.prove(&observed).await
            }
            Err(e) => {
                note_unreadable(&mut self.unreadable, self.cfg.log_grace, &e);
                Ok(())
            }
        }
    }
}

impl<C: WatchChain> Watcher<'_, C> {
    /// Checks the ML-DSA half of the head `LogHeads` holds, once per head, when the copy does not hold its link, under
    /// the key the copy's seals by the vault's signer verified under: a half that does not verify was signed by the
    /// ECDSA key alone. A head whose half cannot be checked is judged as posted, its page saying so, and checked again
    /// at the next poll.
    pub(super) async fn check_head(&mut self, observed: &Observed) {
        let Some((seq, link)) = observed.head else { return };
        let head = (observed.epoch, (seq, link));
        if self.head_checked.as_ref().is_some_and(|(checked, _)| *checked == head) {
            return;
        }
        let Some(follower) = self.following.follower() else { return };
        if follower.replica().link_at(seq).is_some_and(|held| held.link == link) {
            return;
        }
        let key = follower.replica().signer_pq_key(&observed.signer).cloned();
        match self.chain.head_verdict(observed.at, head, key.as_ref()).await {
            Ok(verdict) => (self.head_checked, self.head_unread) = (Some((head, verdict)), None),
            Err(e) if self.head_unread != Some(head) => {
                warn!(seq, "the posted head's ML-DSA half could not be checked, so it is judged as posted: {e:#}");
                self.head_unread = Some(head);
            }
            Err(_) => {}
        }
    }
}

impl<C: WatchChain> Watcher<'_, C> {
    /// Reads what the checkpoint store keeps of each posting not yet matched or read, at most
    /// `chain::MAX_WINDOWS_PER_POLL` a poll, at the agreed block of `observed`; a read that fails is tried at the next
    /// poll, its posting judged only then. What a posting no longer judged had is let go.
    pub(super) async fn read_stored(&mut self, observed: &Observed) {
        let mut postings: BTreeSet<(u64, B256)> =
            self.scan.events().iter().map(|event| (event.seq, event.root)).chain(observed.latest).collect();
        postings.extend(self.open_postings.keys().copied());
        self.stored.retain(|posting, _| postings.contains(posting));
        let unread =
            postings.iter().filter(|posting| !self.matched.contains(*posting) && !self.stored.contains_key(*posting));
        for posting in unread.copied().take(chain::MAX_WINDOWS_PER_POLL).collect::<Vec<_>>() {
            match self.chain.stored(observed.at, posting.0).await {
                Ok(stored) => _ = self.stored.insert(posting, stored),
                Err(e) => warn!(seq = posting.0, "what the checkpoint store keeps could not be read: {e:#}"),
            }
        }
    }
}

/// Notes that the chain did not read, since when, and pages Critical `watch_chain_unreadable` once it has not for
/// `grace`, at startup and at every poll alike.
fn note_unreadable(since: &mut Option<Instant>, grace: Duration, error: &anyhow::Error) {
    let since = *since.get_or_insert_with(Instant::now);
    if since.elapsed() >= grace {
        error!(alert = "watch_chain_unreadable", "the vault cannot be read, so nothing is checked: {error:#}");
    } else {
        warn!("the chain cannot be read: {error:#}");
    }
}

/// Ends the `watch_chain_unreadable` episode, if one began.
fn note_readable(since: &mut Option<Instant>) {
    if let Some(since) = since.take() {
        info!(alert_resolved = "watch_chain_unreadable", "the chain reads again after {:?}", since.elapsed());
    }
}

/// The chain at the start: the vault's signer and every signer of its epochs, and every checkpoint the vault has
/// posted since the progress kept, which `scan` holds.
/// Error cases:
/// - the providers have no quorum on a read
async fn read_start(
    chain: &impl WatchChain,
    scan: &mut Scan,
    range: u64,
) -> anyhow::Result<(Observed, BTreeSet<AccountId>)> {
    let observed = chain.observe().await?;
    loop {
        scan.read(chain, observed.at, range).await?;
        if scan.pass_done() {
            break;
        }
    }
    let mut signers = chain.signers(observed.at, observed.epoch).await?;
    signers.insert(observed.signer);
    Ok((observed, signers))
}

/// Reads the latest agreed block and walks the vault's events up to it.
/// Error cases:
/// - the providers have no quorum, or a window cannot be read
async fn read_chain(chain: &impl WatchChain, scan: &mut Scan, range: u64) -> anyhow::Result<Observed> {
    let observed = chain.observe().await?;
    scan.read(chain, observed.at, range).await?;
    Ok(observed)
}
