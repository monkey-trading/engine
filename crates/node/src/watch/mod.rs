//! `engine watch`: a separate process, outside the enclave and holding no key of the node's, that follows the
//! operator in effect's signed stream and the public archive into a copy of the log, replays it, and checks every
//! checkpoint the vault accepts, and every head the LogHeads contract holds, against the replay. It pages when
//! something does not hold: Critical `watch_root_mismatch` for a posted root the replay does not reach, Critical
//! `watch_head_mismatch` for a head whose link the copy does not hold, Critical `watch_head_forged` for such a head
//! whose ML-DSA half does not verify, Critical `watch_checkpoint_mismatch` for a posted checkpoint whose fields the
//! vault's checkpoint store keeps differ from the copy's checkpoint entry at its seq, Warning
//! `watch_checkpoint_unauthenticated` for one whose entry a gap the copy took from chain lacks, and Warning
//! `watch_log_missing` for commands a posting names that the copy cannot get. It keeps the signed heads it sees. With
//! `input_proof`, it judges each checkpoint's input counters against the contracts that input proof resolves, and pages
//! Critical `watch_inputs_false` for each fault it could prove (`inputs`). With `[prove]`, it proves on chain each
//! conflict between two signed artefacts of one signer epoch it holds, and each input fault, and collects the rewards
//! its proofs claim (`prove`).
//!
//! The chain is read through the custody providers as a strict-majority quorum (`custody::WatchReader`), and the
//! copy is the one a standby builds (`standby::Follower`): the host that carries a connection can delay or drop
//! bytes but forges no frame, seal or checkpoint, and an operator whose log no longer extends the copy is paged.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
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
use crate::liveness::link::frames::KeptFrame;
use crate::watch::chain::HeadVerdict;

/// A posted head under its signer epoch: `(epoch, (seq, link))`.
type EpochHead = (u64, (u64, B256));
use crate::telemetry::{Telemetry, init_worker_telemetry};

pub(crate) mod availability;
mod bucket;
mod chain;
mod check;
mod client;
mod config;
pub(crate) mod dispute;
pub use self::config::{ListenSection, WatchConfig};
mod evidence;
mod following;
mod held;
pub(crate) mod inputs;
mod judge;
mod lines;
mod prove;
mod reads;
mod short;
mod state;
mod status;
mod submit;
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
/// The directory under the data directory the copy of the log is kept in.
pub(crate) const COPY_DIR: &str = "copy";

#[derive(Args)]
pub struct WatchArgs {
    /// The watcher's config, which gives the deployment, the operators to follow and where alerts go. With `--release`,
    /// it is the short form, which gives the RPC providers, the alert routes and any account's key file.
    #[arg(short, long)]
    config: PathBuf,
    /// The directory of a release's node configurations, `config/release/` at its tag. The deployment that the short
    /// config names is read from them.
    #[arg(long, value_name = "DIR")]
    release: Option<PathBuf>,
    /// Check the config, print what it watches and exit. Nothing is read from the network. The check makes the status
    /// key in the data directory when the directory holds none.
    #[arg(long)]
    check: bool,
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
/// already logged. With `--release`, the config is the short form (`short::resolve`). With `--check`, it prints what
/// the config watches and returns at once (`short::check`). The check makes the status key when the data directory
/// holds none.
/// Error cases:
/// - `--allow-mock` in a production build, or the config, a webhook variable, the data directory or the alert
///   outbox cannot be loaded or opened
/// - the copy cannot be opened or its progress cannot be written, or alert routing stops
pub async fn run(args: WatchArgs) -> anyhow::Result<()> {
    ensure!(!(args.allow_mock && cfg!(feature = "production")), "--allow-mock is refused in a production build");
    let cfg = match &args.release {
        Some(release) => short::resolve(&args.config, release, args.allow_mock)?,
        None => WatchConfig::load(&args.config, args.allow_mock)?,
    };
    if args.check {
        println!("{}", short::check(&cfg, args.allow_mock, |var| std::env::var(var).ok())?);
        return Ok(());
    }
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
pub(crate) async fn shutdown_signal() {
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
    let mut signing = watcher.signing.take().context("the status's signing task")?;
    let (responder, feed) = availability::respond::for_config(cfg)?.unzip();
    // Each step hands the responder the copy that the step leaves open.
    watcher.answering = feed;
    // The responder runs as a task of its own, so neither it nor the loop holds the other's work. It ends with the
    // watcher.
    match responder {
        Some(responder) => {
            let mut answering = tokio::spawn(responder.run());
            let outcome = tokio::select! {
                outcome = watch_loop(&mut watcher, &mut signing) => outcome,
                joined = &mut answering => match joined {
                    Ok(outcome) => outcome.and_then(|()| anyhow::bail!("the availability responder stopped")),
                    Err(e) => Err(anyhow::anyhow!("the availability responder failed: {e}")),
                },
            };
            answering.abort();
            outcome
        }
        None => watch_loop(&mut watcher, &mut signing).await,
    }
}

/// Polls the watcher forever. The loop sends the watcher's state to the task that signs the status twice each poll. It
/// sends the state once after the step, and again after `Watcher::dispute`.
/// Error cases:
/// - a poll's step fails, as `Watcher::step` does
/// - the disputes' task has stopped (`Watcher::dispute`)
/// - the task that signs the status, `signing`, has ended
async fn watch_loop(
    watcher: &mut Watcher<'_, WatchReader>,
    signing: &mut tokio::task::JoinHandle<()>,
) -> anyhow::Result<()> {
    loop {
        let stages = async {
            watcher.step().await?;
            watcher.report();
            watcher.availability().await;
            watcher.dispute()?;
            watcher.report();
            anyhow::Ok(())
        };
        tokio::select! {
            done = stages => done?,
            ended = &mut *signing => anyhow::bail!("the task that signs the watcher's status ended: {ended:?}"),
        }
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
    /// The v2 answers and frames a client handed the watcher, kept.
    answers: evidence::Answers,
    /// The v2 frames the stream carried that a chain point signs, held in memory.
    frames: evidence::Frames,
    /// Every v2 frame a chain point signs that the stream delivers, as it arrives, for a watcher that proves.
    frame_rx: Option<tokio::sync::mpsc::UnboundedReceiver<KeptFrame>>,
    /// The client's file of v2 answers and frames, for a watcher that proves (`[prove.client]`).
    client: Option<client::ClientFile>,
    /// The watcher's listener (`[listen]`), with the answers and frames clients submitted that wait to be
    /// checked.
    route: Option<submit::Route>,
    /// The agreed block the last proving read, which a submission is checked at.
    latest: Option<Observed>,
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
    /// The signer epoch whose ML-DSA-65 key id the follower holds the operators' frames to.
    key_epoch: u64,
    /// Since when the chain has not read.
    unreadable: Option<Instant>,
    /// The last posted head whose ML-DSA half was checked, and what the check found.
    head_checked: Option<(EpochHead, HeadVerdict)>,
    /// The last posted head whose check could not be read, whose failure is logged once.
    head_unread: Option<EpochHead>,
    /// What the vault's checkpoint store keeps of each posting not yet matched, read before it is judged.
    stored: BTreeMap<(u64, B256), crate::checkpoints::store::StoredCheckpoint>,
    /// The finalized block of the poll each record in `stored` was read at, none for a poll with no finalized block.
    stored_final: BTreeMap<(u64, B256), u64>,
    /// The postings whose stored record a poll reads again, first asked first. A poll reads a posting that waits here
    /// only at its turn (`reads::rereads`). The postings that wait here are of four kinds:
    ///
    /// - a posting that a gap leaves unauthenticated, which a strike or a replacement at the same seq and root may
    ///   change;
    /// - a posting whose match stays provisional while its block is not final;
    /// - a posting whose input counters are held on a record that was not read once its block was final;
    /// - a posting whose last read failed.
    reread: VecDeque<(u64, B256)>,
    /// The proofs of a watcher that proves (`[prove]`).
    prover: Option<prove::Prover>,
    /// The availability challenges' published ranges and the watcher's own challenges, with `[availability]`.
    availability: Option<availability::Watch>,
    /// The watcher's replay disputes on a task of their own, with `[dispute]`.
    disputes: Option<dispute::DisputeTask>,
    /// The feed through which each step hands the availability responder the copy it leaves open, with
    /// `[availability.responder]`.
    answering: Option<availability::Feed>,
    /// The agreed block the last poll read, its time and the final block then; none once a poll's read fails, so
    /// nothing acts on an older block until a poll reads again.
    observed: Option<(BlockRef, u64, Option<BlockRef>)>,
    /// The judgment of the input counters, with `input_proof` (`inputs`).
    inputs: Option<inputs::Inputs>,
    /// The snapshot of the watcher's state that the signing task signs as its status (`status`), and the task, which
    /// `watch` supervises. A watcher that a test builds runs no task.
    status: status::Snapshot,
    signing: Option<tokio::task::JoinHandle<()>>,
    /// The parts of each status that do not change while the watcher runs.
    status_frame: engine_wire::watcher::WatcherStatus,
    /// The newest checkpoint that matched the replay, for the status.
    judged: Option<engine_wire::watcher::Judged>,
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
    /// progress a previous run kept, the proofs' and the open input faults' included.
    /// Error cases:
    /// - the data directory or the progress file cannot be read or written, or the copy cannot be opened
    /// - `[prove]`'s key file cannot be read, or holds a key of the deployment's (`prove::Prover::open`)
    /// - `[listen]`'s certificate and key cannot be read, or its address cannot be bound
    /// - `[availability]`'s directory or a key file of its own cannot be read, or two of `[prove]`,
    ///   `[availability.challenger]`, `[availability.responder]` and `[dispute]` share an account
    ///   (`availability::apart`)
    /// - `input_proof` has no code, serves another vault, or is not one of the vault's dispute contracts
    ///   (`inputs::Refused`)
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
        availability::apart(cfg)?;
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
        // The watcher signs and serves its status from the moment it starts, since a start can take hours. Until the
        // start is over, it signs a starting status that says what the start waits for (`Snapshot::put_starting`).
        let client = cfg.prove.as_ref().and_then(|prove| prove.client.as_ref());
        let signer = status::Signer::open(dir)?;
        let board = signer.board();
        let status_frame = status::status_frame(signer.signer(), cfg.custody.chain_id, &cfg.custody.vault);
        let (status, snapshots) = status::snapshot();
        let total = evm.providers.len() as u32;
        let providers = |majority| engine_wire::watcher::Providers { total, majority };
        status.put_starting(&status_frame, providers(false), "reads the chain");
        let limits = status::Limits::for_poll(cfg.poll_interval);
        let signing = Some(tokio::spawn(status::sign_from(signer, snapshots, limits)));
        let route = match &cfg.listen {
            Some(listen) => {
                let answers = client.map(|client| client.answers.clone());
                Some(submit::Route::bind(listen, answers, board, cfg.poll_interval).await?)
            }
            None => None,
        };
        let mut scan = Scan::after(settled);
        let mut unreadable = None;
        let (observed, signers, key_id, refused, lag) = loop {
            let read = async {
                let (observed, signers) = read_start(&chain, &mut scan, range).await?;
                let key_id = following::operator_key_id(&chain, &cfg.follow, vault.0.into(), &observed).await?;
                let refused = match &cfg.prove {
                    Some(_) => prove::deployment_keys(&chain, observed.at, vault.0.into(), &signers).await?,
                    None => Vec::new(),
                };
                let lag = match cfg.input_proof {
                    Some(contract) => Some(inputs::check(&chain, observed.at, vault.0.into(), contract).await?),
                    None => None,
                };
                anyhow::Ok((observed, signers, key_id, refused, lag))
            };
            match read.await {
                Ok(read) => break read,
                // An input proof that is not this vault's, or a vault that stores no key ids, is refused for good, not
                // read again.
                Err(e) if e.is::<inputs::Refused>() || e.is::<following::KeyUnrecorded>() => return Err(e),
                Err(e) => {
                    note_unreadable(&mut unreadable, cfg.log_grace, &e);
                    let waiting = "waits for a majority of its chain providers to agree";
                    status.put_starting(&status_frame, providers(false), waiting);
                    sleep(START_RETRY).await;
                }
            }
        };
        note_readable(&mut unreadable);
        status.put_starting(&status_frame, providers(true), "replays its copy of the log");
        let prover = cfg
            .prove
            .as_ref()
            .map(|prove| {
                let deployment = (cfg.custody.chain_id, vault.0.into(), cfg.log_heads);
                prove::Prover::open(prove, deployment, (range, evm.start_block), dir, &refused)
                    .map(|prover| prover.with_inputs(cfg.input_proof))
            })
            .transpose()?;
        let inputs = match (cfg.input_proof, lag) {
            (Some(contract), Some(lag)) => {
                Some(inputs::Inputs::open(dir, (cfg.custody.chain_id, vault.0.into()), contract, lag)?)
            }
            _ => None,
        };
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
                let enclave = (observed.signer, key_id, &signers);
                Following::open(&dir.join(COPY_DIR), deployment, &cfg.follow, enclave, at_start).await?
            }
        };
        status.put_starting(&status_frame, providers(true), "checks what it read from the chain at its start");
        let ranges = crate::availability::published::Ranges::default();
        let availability = match &cfg.availability {
            Some(section) => Some(availability::Watch::open(section, dir, cfg.custody.chain_id, ranges.clone())?),
            None => None,
        };
        let mut following = following;
        if availability.is_some()
            && let Some(follower) = following.follower()
        {
            follower.hold_to(ranges);
        }
        // Only a watcher that proves asks for v2 frames, which it proves with.
        let frame_rx = cfg.prove.as_ref().map(|_| following.frames());
        let client = client.map(|client| client::ClientFile::open(client.answers.clone(), dir));
        let copy = dispute::opening_copy(following.follower().map(|follower| follower.log_source().0), dir);
        let disputes = match &cfg.dispute {
            Some(section) => {
                let disputes = dispute::Disputes::open(section, cfg.custody.chain_id, copy)?;
                // The disputes read through a reader of their own, so their reads wait on none of the main loop's. Its
                // quorum has a name of its own, so its alerts' episodes are its own.
                let reader = WatchReader::connect_as(&cfg.custody, cfg.log_heads, "watch_dispute")
                    .context("the disputes' custody quorum")?;
                Some(dispute::DisputeTask::spawn(disputes, reader))
            }
            None => None,
        };
        let mut watcher = Self {
            availability,
            disputes,
            observed: Some((observed.at, observed.time, observed.finalized)),
            cfg,
            chain,
            scan,
            checks: Checks::new(cfg.log_grace),
            following,
            heads: evidence::Heads::open(&dir.join("evidence"))?,
            head_rx,
            answers: evidence::Answers::open(&dir.join("evidence"))?,
            frames: evidence::Frames::shared(),
            frame_rx,
            client,
            route,
            latest: None,
            state,
            matched: BTreeSet::new(),
            open_postings: carried.iter().map(|posting| (*posting, judge::Seen::Carried)).collect(),
            saved_open: carried,
            last_head: None,
            open: BTreeSet::new(),
            signer: observed.signer,
            key_epoch: observed.epoch,
            unreadable: None,
            head_checked: None,
            head_unread: None,
            stored: BTreeMap::new(),
            stored_final: BTreeMap::new(),
            reread: VecDeque::new(),
            prover,
            inputs,
            answering: None,
            status,
            signing,
            status_frame,
            judged: None,
        };
        // What the start read is judged at once, so a restart pages for a posting it finds already there and the
        // first poll does not walk the history again.
        watcher.check_head(&observed).await;
        watcher.read_stored(&observed).await;
        watcher.judge_inputs(&observed).await?;
        watcher.judge(&observed)?;
        watcher.prove(&observed).await?;
        watcher.prove_inputs(&observed).await?;
        // The start is over. The watcher's own state replaces the starting status, and the route passes submissions on.
        watcher.report();
        if let Some(route) = &watcher.route {
            route.started();
        }
        Ok(watcher)
    }

    /// Returns the address that the watcher's listener listens on, once it is bound (`[listen]`).
    #[cfg(test)]
    pub(crate) fn submission_address(&self) -> Option<std::net::SocketAddr> {
        self.route.as_ref().and_then(submit::Route::address)
    }

    /// One poll: reads the chain while the copy follows the operator, then judges what the chain shows and proves
    /// what it can.
    /// Error cases:
    /// - the progress, a head or the proofs' progress cannot be written
    /// - the task that accepts connections on the HTTPS listener has ended
    pub(crate) async fn step(&mut self) -> anyhow::Result<()> {
        let started = Instant::now();
        let (poll, enclave) = (self.cfg.poll_interval, self.signer);
        let range = self.cfg.custody.evm.as_ref().map_or(1, |evm| evm.max_block_range);
        let read = {
            let Self { following, chain, scan, heads, head_rx, frames, frame_rx, .. } = self;
            following
                .step(enclave, poll, async {
                    let reading = async {
                        let read = read_chain(&*chain, scan, range).await;
                        sleep(poll.saturating_sub(started.elapsed())).await;
                        read
                    };
                    // Each signed head and v2 frame is kept as the stream delivers it, not as the newest of the poll.
                    let keeping = async {
                        loop {
                            tokio::select! {
                                Some(head) = head_rx.recv() => heads.keep(head),
                                Some(frame) = next_frame(frame_rx) => {
                                    if let Some(signed) = prove::artefact::Signed::stream_frame(&frame) {
                                        frames.hold(signed);
                                    }
                                }
                                else => break,
                            }
                        }
                    };
                    tokio::select! {
                        read = reading => read,
                        () = keeping => unreachable!("the link outlives the watcher's steps"),
                    }
                })
                .await
        };
        // The submissions that waited during the poll are answered whole, not inside the read, which ends when the poll
        // does and would cut a check short.
        if let Some(route) = self.route.as_mut() {
            anyhow::ensure!(
                !route.ended(),
                "the watcher's HTTPS listener stopped, so it serves no status and takes no answers"
            );
            route.check_certificate(std::time::SystemTime::now());
            if let Some(prover) = self.prover.as_mut() {
                let attested = self.following.attested_key();
                route.serve((prover, &self.chain, self.latest.as_ref()), &self.answers, attested).await;
            }
        }
        // The responder answers from the copy that the following leaves open, until the follower closes and takes it
        // back. A follower hands its copy once, so the responder keeps what it read of the copy between polls.
        if let (Some(feed), Some(follower)) = (&self.answering, self.following.follower()) {
            follower.answer_availability(feed);
        }
        // What could not be written is written at every poll, whatever the stream and the chain do.
        self.heads.retry();
        self.answers.retry();
        self.take_read(read).await?;
        self.report();
        Ok(())
    }
}

/// The next v2 frame `frames` delivers; never, with none.
async fn next_frame(frames: &mut Option<tokio::sync::mpsc::UnboundedReceiver<KeptFrame>>) -> Option<KeptFrame> {
    match frames {
        Some(frames) => frames.recv().await,
        None => std::future::pending().await,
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
