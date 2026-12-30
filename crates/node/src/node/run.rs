//! Running the node for the process: its delivered secrets, its alert routing, and, for a
//! rotation-set member, the wait for each holding between runs (`member`).
//!
//! Beside them run the process's own tasks, one each for its life. They run while a member follows as well as while it
//! holds a turn. Any of them stopping ends the process. They are:
//!
//! - the metrics listener, bound once, and the disk watcher;
//! - with `[seed_relay]`, the seed relayer;
//! - with `[archive]`, the log archive's uploader, and with `local_window`, the log's local window beside it;
//! - with `[daily_snapshots]`, the daily snapshots' uploader;
//! - with `[availability]`, the availability responder, which answers as the poster while a run serves and from the
//!   member's copy while it follows;
//! - with `[replay_dispute]`, the defence of its checkpoints, which plays a defence a member opened after it hands
//!   over.

use std::sync::Arc;

use anyhow::anyhow;
use tokio::task::JoinSet;
use tracing::{error, warn};

use crate::clock::{Clock, SystemClock};
use crate::config::{NodeConfig, TeeProvider};
use crate::node::member::{Member, is_member, run_turns};
use crate::node::{FAILED_START_HOLD, KeyStart, SHUTDOWN_GRACE, secrets, serve_node};
use crate::telemetry::Telemetry;
use crate::trusted_time::{DisciplinedClock, set_guest_wall};

/// Runs the node until a shutdown signal, or until the first supervised task stops, then delivers
/// the alerts already logged, for up to `SHUTDOWN_GRACE`.
/// Error cases:
/// - see `serve_node`
pub async fn run(cfg: NodeConfig, telemetry: Telemetry) -> anyhow::Result<()> {
    Box::pin(run_with_cpu(cfg, telemetry, None, KeyStart::default())).await
}

/// Runs the node with the CPU reserved before its runtime was created, and the operator's choice of
/// keys for a release that has none sealed.
/// Error cases:
/// - see `run`
pub(crate) async fn run_with_cpu(
    mut cfg: NodeConfig,
    mut telemetry: Telemetry,
    cpu: Option<usize>,
    start: KeyStart,
) -> anyhow::Result<()> {
    cfg.refuse_environment_secrets_on_a_node()?;
    cfg.validate_secrets_on_a_node()?;
    // Alert lines queue until routing starts, once this has set any delivered webhook.
    let mut delivered =
        secrets::startup(&mut cfg, &mut telemetry, &start).await.inspect_err(|e| error!("refusing to serve: {e:#}"))?;
    // Takes deliveries through everything below, however long the vault takes to name this key.
    let mut listening = JoinSet::new();
    if let Some(listener) = delivered.listener.take() {
        listening.spawn(listener.run());
    }
    let Telemetry { metrics, alerts, pages_critical } = telemetry;
    if !pages_critical {
        warn!("no alerts.critical webhook: Critical alerts are only logged");
    }
    cfg.alerts.outbox.check_disk_location(&cfg.node.log_dir)?;
    let mut routing = alerts.spawn(cfg.alerts.episode_quiet, &cfg.alerts.outbox).await?;
    crate::feeds::resolve_dropped(&cfg.feeds, routing.restored());
    // Bound once, it answers while a member follows as well as across each of its runs.
    let metrics_listener = crate::metrics::bind(cfg.metrics.listen).await?;
    // The process's own tasks, one each for its life, while it follows as well as while it holds a
    // turn: the seed relayer and the fallback fixer, which every rotation-set member's node runs.
    let mut process = ProcessTasks::new();
    if let Some(seed_relay) = crate::seed_relay::task(&cfg, &metrics)? {
        process.spawn(async move { ("seed relayer", seed_relay.await) });
    }
    // The disks fill while a member follows too, so one watcher keeps its samples across the member's turns.
    let storage = crate::storage::run(crate::storage::Layout::of(&cfg), cfg.alerts.storage.clone(), metrics.clone());
    process.spawn(async move { ("disk watcher", storage.await) });
    if let Some((uploader, sources)) = crate::archive::Uploader::for_config(&cfg, &delivered.values, &metrics)? {
        // The window removes only what this process's uploader counts in the bucket, so it runs only beside it.
        if let Some(window) = crate::archive::Window::for_config(&cfg, &uploader, &sources, &metrics)? {
            process.spawn(async move { ("log local window", window.run().await) });
        }
        delivered.archive = Some(sources);
        process.spawn(async move { ("log archive uploader", uploader.run().await) });
    }
    // One availability responder runs for the process's life. Each writer hands it its log. It answers as the poster
    // while a run serves, and from the member's copy while the member follows.
    let (feed, fed) = tokio::sync::watch::channel(None);
    crate::availability::spawn(&cfg, fed, &mut process)?;
    delivered.availability = Some(feed);
    if let Some(uploader) = crate::daily_snapshots::SnapshotUploader::for_config(&cfg, &delivered.values, &metrics)? {
        process.spawn(async move { ("daily snapshot uploader", uploader.run().await) });
    }
    // Each run that serves holds its key here, under which the defender opens reserved defences.
    let held = crate::dispute::defend::KeyHeld::default();
    let prover_env = crate::dispute::prove::ProverEnv {
        secrets: Some(&delivered.values),
        instances: metrics.prover_instances.clone(),
    };
    crate::dispute::spawn(&cfg, &held, &mut process, prover_env)?;
    let sends = Arc::new(crate::liveness::fallback::Sends::default());
    if let Some(fixer) = crate::liveness::fallback::Fixer::for_config(&cfg, sends.clone())? {
        process.spawn(async move { ("fallback fixer", fixer.run().await) });
    }
    let mut chain_read = false;
    // One clock for the process's life, so trusted time disciplines it while a member follows as well as
    // while it holds a turn.
    let disciplined = DisciplinedClock::new(Arc::new(SystemClock), cfg.time.max_drift);
    let clock: Arc<dyn Clock> = match cfg.tee.provider {
        // Inside the enclave the guest's wall clock follows it too, at each sample and between them, for
        // the readers that still read that.
        TeeProvider::ConfigfsTsm => {
            let keeping = Arc::new(disciplined.keeping_wall(Box::new(set_guest_wall)));
            process.spawn(crate::trusted_time::keep_guest_wall(keeping.clone()));
            keeping
        }
        TeeProvider::Mock => Arc::new(disciplined),
    };
    // A rotation-set member follows between its holdings, and goes back to following once it hands over.
    let member = is_member(&cfg, &start);
    // The standby keys the liveness rule verifies, kept across the process's turns.
    let kept = Arc::new(crate::liveness::operator::Kept::default());
    // On the heap, with everything it awaits: tests pin the node's future on a libtest thread's stack.
    let turns = Box::pin(async {
        // A member checks the registry's rotation switch before it follows, as any node does before
        // its keys; a registered candidate running the rule's standby side prepares its standby key
        // while the switch is off, and any other refuses before it opens its sealing.
        let mut waiting = None;
        if member {
            if crate::node::member::standby::prepares(&cfg).await {
                let member =
                    Member::new(&cfg, &start, metrics.clone(), sends.clone(), clock.clone())?.with_feeds(&delivered);
                let prepared = waiting.insert(member);
                // On the heap, as the member's turns below: a test awaits `run` on its own stack.
                Box::pin(prepared.prepare_standby(&mut chain_read)).await;
            }
            crate::node::handover::check_rotation_switch(&cfg, &mut chain_read).await?;
            if waiting.is_none() {
                waiting = Some(
                    Member::new(&cfg, &start, metrics.clone(), sends.clone(), clock.clone())?.with_feeds(&delivered),
                );
            }
        }
        let operator = cfg.operator()?;
        run_turns(
            member,
            async |handed| {
                let waiting = waiting.as_mut().expect("a member waits for its turns");
                if let Some(handed) = handed {
                    waiting.handed_over(handed);
                    delivered.following(operator);
                }
                Box::pin(waiting.wait()).await
            },
            async |replica, handed| {
                let chain_read = &mut chain_read;
                let (metrics, clock) = (metrics.clone(), clock.clone());
                let start = (&start, &kept, &held);
                // On the heap, as the node's own future: no frame of the start holds the future of its callee.
                Box::pin(serve_node(
                    &cfg,
                    metrics,
                    clock,
                    &mut routing,
                    cpu,
                    start,
                    &delivered,
                    chain_read,
                    replica,
                    handed,
                ))
                .await
            },
        )
        .await
    });
    let outcome = tokio::select! {
        outcome = crate::metrics::alongside(metrics_listener, metrics.clone(), supervised(&mut process, turns)) => outcome,
        Some(stopped) = listening.join_next() => Err(anyhow!("the delivery listener stopped: {stopped:?}")),
    };
    // A provider refusing a delivered key stops a start at its first read of the chain, which only a
    // delivery repairs, so this stays up to take one before it exits to be started again.
    if let Err(e) = &outcome
        && !chain_read
        && delivered.chain_read_keyed
    {
        error!(
            alert = "secrets_start_failed",
            "the node cannot read the chain, perhaps on its delivered key, so its delivery listener takes a working \
             key for {FAILED_START_HOLD:?} before it exits, and the restart runs that key: {e:#}"
        );
        secrets::wait_for_a_new_bundle(&delivered, &mut listening, FAILED_START_HOLD).await;
    }
    routing.drain(SHUTDOWN_GRACE).await;
    outcome
}

/// The process's supervised tasks, each named, which `supervised` ends the process with.
pub(super) type ProcessTasks = JoinSet<(&'static str, anyhow::Result<()>)>;

/// Runs `run` beside `tasks`, the process's own, spawned off `run`'s future, and ends with it.
/// Error cases:
/// - `run` fails, or one of `tasks` stops or panics before it ends
pub(super) async fn supervised<T>(
    tasks: &mut ProcessTasks,
    run: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    tokio::select! {
        outcome = run => outcome,
        Some(stopped) = tasks.join_next() => Err(match stopped {
            Ok((name, Ok(()))) => anyhow!("the {name} stopped"),
            Ok((name, Err(e))) => e.context(format!("the {name} stopped")),
            Err(e) => anyhow!("a process task panicked: {e}"),
        }),
    }
}
