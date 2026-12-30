//! The node's start: `serve_node`, in boxed parts so no poll frame holds the whole of it.

use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow};
use engine_core::types::AccountId;
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, broadcast, mpsc, watch};
use tokio::task::JoinSet;
use tracing::{error, info, warn};

use super::member::{Ended, Handed};
use super::preflight::{self, authorize};
use super::ready::Start;
use super::recovery::{self, Recovered};
use super::shutdown::{self, Supervised, TaskResult};
use super::ticker::{self, run_ticker};
use super::wind_down::{Running, wind_down};
use super::{
    CHANNEL_CAPACITY, KeyStart, handover, keys, liveness, log_check, marks, price_feeds, registration, secrets, staged,
    turn_keys, wiring,
};
use crate::alerts::Routing;
use crate::api::{ApiState, MAX_BACKFILLS, ServedSnapshots, Signing, router};
use crate::clock::Clock;
use crate::config::{AuthMode, CustodyProvider, NodeConfig};
use crate::limits::{ApiLimits, run_retain};
use crate::log::Manifest;
use crate::metrics::Metrics;
use crate::sequencer::{Request, Sequencer, SequencerConfig, genesis_commands, turns::TurnSealing};
use crate::tls::acme::{CertificateTask, Sealed};
use crate::{custody::Custody, monitor, tls::serve, trusted_time, verify::Relay};

/// Runs every task but alert routing, which it supervises, from a member's `replica` when given, until a shutdown
/// signal or a successor's confirmed handover ends it, which it reports with what the handover gave away. A member that
/// `handed` keys over before opens none of them again. Its liveness rule keeps the standby keys it verifies in `kept`,
/// the process's, across its turns, and its key is in `held` while it serves, for the replay dispute defender.
/// Error cases:
/// - `operator.rotation_enabled = true` while the vault's registry has rotation off, or without
///   `[checkpoints]` EVM custody to read it
/// - `feeds.provider = "venues"` without `[feeds.venues]`, an API key variable a venue connection
///   names is unset, or the TLS config or the ACME client cannot be built
/// - opening the sealed certificate (see `keys::certificates`), obtaining the keys (see `keys::attested`), opening the
///   history index (or a fresh one in place of an index the log does not match), recovering the log (including a log
///   that records another client auth or operator, or whose genesis did not apply in full, is not the config's, or is
///   one no current config can give), connecting custody, or binding a listener fails
/// - the engine would reject a genesis command
/// - with checkpoints configured, the minter's emission schedule cannot be read, or the log records another
///   period budget or start
/// - with a staking contract configured, it cannot be read, the configured registry did not deploy it, or the log
///   or genesis records another epoch or cooldown than it holds (see `preflight::staking_preflight`)
/// - with a vote or fault proof contract configured, the schedule's governance record cannot be read or names
///   another (see `preflight::governance_preflight`)
/// - any supervised task stops or panics, or the sequencer cannot drain in time, none of them, once
///   the first read of the chain has set `chain_read`, a delivered key's doing
#[allow(clippy::too_many_arguments)]
pub(super) async fn serve_node(
    cfg: &NodeConfig,
    metrics: Arc<Metrics>,
    clock: Arc<dyn Clock>,
    routing: &mut Routing,
    cpu: Option<usize>,
    (start, kept, held): (&KeyStart, &Arc<crate::liveness::operator::Kept>, &crate::dispute::defend::KeyHeld),
    delivered: &secrets::Delivered,
    chain_read: &mut bool,
    member_start: Option<Box<Start>>,
    handed: Option<Handed>,
) -> anyhow::Result<Ended> {
    let (metrics, clock) = (&metrics, &clock);
    // So that no frame holds every part of the start, `staged` builds and boxes each part in a frame of its own. The parts
    // are the opening, sequencing, serving and winding down, and the opening's registration and recovery.
    let opened = staged(move || async move {
        // A member's start read the chain and sampled trusted time before it connected for the tail:
        // from the confirmation to its first command it reads neither (`ready`).
        let (mut replica, taken, mut ready, warm) = match member_start.map(|start| *start) {
            Some(Start { replica, store, ready, moved, feeds }) => {
                info!(after = moved.after, entries = moved.entries, bytes = moved.bytes, "starting from the replica");
                (Some(replica), Some(store), Some(ready), feeds)
            }
            None => (None, None, None, None),
        };
        match ready {
            Some(_) => *chain_read = true,
            None => handover::check_rotation(cfg, chain_read).await?,
        }
        if cfg.node.auth == AuthMode::None {
            warn!(
                "node.auth = \"none\" records unsigned client auth in the log; account requests still need signatures"
            );
        }
        // Before the keys, so a store that does not open refuses before a handover takes them.
        let certificates = match ready.as_mut() {
            Some(ready) => ready.certificates.take(),
            None => keys::certificates(cfg, start)?,
        };
        let keys = match taken {
            Some(store) => super::ready::keys(cfg, store)?,
            None => keys::attested(cfg, start, metrics, handed.as_ref().and_then(|handed| handed.reached)).await?,
        };
        let keys::Keys { enclave: key, tls, store, attestor, attestation } = keys;
        // A takeover's first start under the new signer cuts the log to the vault's finalized anchor: checkpoints the
        // outgoing key signed but the vault never accepted are published history the standby kept, but once this key is
        // the vault's signer those signatures are unpostable, and writable recovery admits only what the vault
        // accepted. A replica ends at the checkpoint its predecessor signed with this key, and its start reads no log.
        // A cut that drops commands is a rollback, which the start records before any other command.
        let mut rollback = None;
        if replica.is_none() {
            rollback = keys::cut_to_finalized_anchor(cfg, &key).await?;
        } else if let Some(replica) = replica.as_mut().filter(|_| ready.as_ref().is_some_and(|r| r.promoted.is_some()))
        {
            rollback = super::required::promoted_rollback(cfg, replica)?;
        }

        // The relay fetches in the background, so the API serves the attestation while it is pending.
        let relay = Relay::new(&cfg.tee, &attestation)
            .inspect_err(|e| error!(alert = "collateral_relay_failed", "refusing to serve: {e:#}"))?;
        let served = relay.as_ref().map(Relay::served);
        if relay.is_none() {
            info!(provider = %attestation.provider, "no attestation collateral to relay for this provider");
        }
        let checkpoint_setup = match ready.as_mut() {
            Some(ready) => ready.setup.take(),
            None => match staged(|| registration::registered(cfg, &key, &tls.acceptors, &attestation, metrics))
                .await
                .inspect_err(|e| error!(alert = "checkpoint_startup_failed", "refusing to serve: {e:#}"))?
            {
                registration::Registered::Named(setup) => *setup,
                registration::Registered::Superseded => {
                    return Ok(ControlFlow::Break(Ended::Replaced(Handed::sealed(store.as_deref()))));
                }
            },
        };
        // The takeover cut runs once the vault names this key: a promoted node's first start began
        // while the outgoing signer was still installed, and only now is the unposted tail cut.
        if replica.is_none() {
            rollback = keys::cut_to_finalized_anchor(cfg, &key).await?.or(rollback);
        }
        // The marks cache opens before recovery, which seeds it through the sink as it verifies the log.
        let marks_failed = |e: &anyhow::Error| error!(alert = "marks_cache_failed", "refusing to serve: {e:#}");
        // A member's start from its replica leaves the cache's earlier history to the marks task.
        let marks = marks::startup(cfg, key.marks_key(), replica.is_some(), delivered).inspect_err(marks_failed)?;
        // The marks a member's replica folded while it followed, which the marks task merges first.
        let folded = replica.as_ref().map(|replica| replica.marks.take());
        let (setup, replica) = (checkpoint_setup.as_ref(), replica.zip(ready.as_ref()));
        let recover = || recovery::recover(cfg, (&key, store.as_deref()), setup, &marks, replica, metrics);
        let Recovered { mut log, history: history_plan, pending: log_heads_pending, anchor, stats } =
            staged(recover).await?;
        let (promoted, started) =
            (ready.as_ref().and_then(|r| r.promoted), ready.as_ref().and_then(|r| r.reassigned.as_ref()));
        log_check::start(cfg, store.as_deref(), &log, (promoted.map(|p| p.checkpoint_seq), started))
            .await
            .inspect_err(|e| error!(alert = "log_recovery_failed", "refusing to serve: {e:#}"))?;
        // Refuses a log the on-chain posted head does not hold (Critical `log_rollback` names the range).
        let mut log_heads_setup = crate::log_heads::setup::startup(log_heads_pending, &log)?;
        let liveness = liveness::prepare(cfg, log_heads_setup.as_mut(), store.as_ref());
        log.prove_legacy_withdrawals(&cfg.custody)
            .await
            .inspect_err(|e| error!(alert = "legacy_withdrawal_unproven", "refusing writable recovery: {e:#}"))?;
        let (minter_schedule, staking_terms, governance_record) =
            preflight::chain_terms(cfg, ready.as_ref(), checkpoint_setup.as_ref(), &log).await?;
        anyhow::Ok(ControlFlow::Continue(Box::new((
            (key, tls, store, attestor, attestation),
            (relay, served, certificates, checkpoint_setup),
            (marks, folded, log, history_plan, log_heads_setup, liveness, anchor, stats),
            (ready, warm, minter_schedule, staking_terms, governance_record, rollback),
        ))))
    })
    .await?;
    let opened = match opened {
        ControlFlow::Continue(opened) => opened,
        ControlFlow::Break(ended) => return Ok(ended),
    };

    let sequenced = staged(move || async move {
        let (
            (key, tls, store, attestor, attestation),
            (relay, served, certificates, checkpoint_setup),
            (marks, folded, log, history_plan, log_heads_setup, liveness, anchor, stats),
            (ready, warm, minter_schedule, staking_terms, governance_record, rollback),
        ) = *opened;
        let vault: AccountId = cfg.custody.vault.parse().context("custody.vault")?;
        let (client_auth, operator) = (cfg.client_auth()?, cfg.operator()?);
        let registry_operator = checkpoint_setup.as_ref().and_then(|setup| setup.registry_operator);
        let access = cfg.access.as_ref().map(crate::access::AccessClient::new).transpose()?.map(Arc::new);
        let (stream_tx, _) = broadcast::channel(CHANNEL_CAPACITY);
        let (withdrawals_tx, withdrawals_rx) = mpsc::unbounded_channel();
        let (manifest_tx, manifest_rx) = watch::channel(Manifest::default());
        if let Some(archive) = &delivered.archive {
            archive.send_replace(Some(manifest_rx.clone()));
        }
        let (signing_tx, signing_rx) = watch::channel(true);
        let (turn_store, turn_vault) = turn_keys::turn_parts(cfg, store.as_ref())?;
        let (turn_generations, generations) = watch::channel(Default::default());
        let (log_check_setup, log_check_due) = log_check::setup(turn_store.as_ref());
        let mut seq_cfg = SequencerConfig {
            access_policy: cfg.access.as_ref().map(crate::config::AccessSection::policy),
            log_dir: &cfg.node.log_dir,
            segment_commands: cfg.node.segment_commands,
            manifest: manifest_tx,
            checkpoint_every: cfg.node.checkpoint_every,
            checkpoint_registry: checkpoint_setup.as_ref().and_then(|setup| setup.poster.registry.clone()),
            checkpoint_stalled_after: cfg.custody.evm.as_ref().map_or(Duration::MAX, |evm| evm.finality_stalled_after),
            approval_registry: checkpoint_setup.as_ref().map(|setup| setup.approvals.clone()),
            times_registry: checkpoint_setup.as_ref().map(|setup| setup.times.clone()),
            checkpoint_parent: checkpoint_setup.as_ref().map(|setup| setup.parent).unwrap_or_default(),
            checkpoint_max_interval: checkpoint_setup.as_ref().and_then(|setup| setup.max_interval),
            signer_epoch: checkpoint_setup.as_ref().map_or(0, crate::checkpoints::setup::Setup::signer_epoch),
            checkpoints: checkpoint_setup.as_ref().map(|setup| setup.tx.clone()),
            chain_id: cfg.custody.chain_id,
            vault,
            clock: clock.clone(),
            max_drift: cfg.time.max_drift,
            client_auth: client_auth.clone(),
            operator,
            metrics: metrics.clone(),
            genesis: genesis_commands(&cfg.genesis),
            close_spread_ceilings: cfg.genesis.close_spread_ceilings.clone(),
            history_sealing: None,
            daily_snapshots: cfg.daily_snapshots.as_ref().map(|daily| daily.dir.clone()),
            checkpoint_signing: Some(signing_tx),
            registry_operator,
            // A promoted start runs only for a promotion naming the candidate of the config's admin key.
            promoted_operator: ready.as_ref().and_then(|r| r.promoted).map(|_| operator.address),
            log_heads: None,
            turn_release: turn_store.as_ref().map(|store| engine_core::eip712::B256::from(store.release().id())),
            sealed_keys: store.clone(),
            turn_sealing: turn_store
                .clone()
                .filter(|_| turn_vault.is_some())
                .map(|store| TurnSealing::new(store, generations)),
            log_check: log_check_setup,
            governance: cfg.governance()?,
            fault_proof: cfg.fault_proof()?,
            sub_account_factory: cfg.sub_account_factory(),
            vault_custody: cfg.custody.provider == crate::config::CustodyProvider::Evm,
            governance_record: governance_record.as_ref().map(watch::Sender::subscribe),
            inputs: crate::sequencer::InputHold::new(checkpoint_setup.as_ref().and_then(|setup| setup.input_lag)),
        };
        crate::custody::cursor::forget_cut(&cfg.custody, &cfg.node.log_dir, log.last_seq())?;
        let custody = Custody::connect(&cfg.custody, log.last_seq())
            .inspect_err(|e| error!(alert = "custody_connect_failed", "refusing to serve: {e:#}"))?
            .with_access(access.clone())
            .publishing(governance_record, &seq_cfg.inputs);
        authorize(
            checkpoint_setup.as_ref().map(|setup| (&setup.poster, anchor.as_ref())),
            Some((&log, &seq_cfg, AccountId(key.address()))),
            ready.is_some(),
        )
        .await?;
        let (log, mut history) = history_plan
            .finish_with_log(log, key.clone())
            .inspect_err(|e| error!(alert = "history_recovery_failed", "refusing to serve: {e:#}"))?;
        seq_cfg.history_sealing = history.sealing();
        seq_cfg.log_heads = log_heads_setup.as_ref().map(|setup| setup.publisher());
        let published = crate::handover::Published::new(stream_tx.subscribe(), log.last_seq(), log.last_checkpoint());
        let status = crate::status::Status::watching(seq_cfg.log_heads.as_ref(), metrics);
        let mut seq = Sequencer::recover_from(log, seq_cfg, key.clone(), stream_tx.clone(), withdrawals_tx)
            .inspect_err(|e| error!(alert = "log_recovery_failed", "refusing to serve: {e:#}"))?;
        // Before activation and genesis sequence, so the record sees every command the log will hold.
        seq.track_stats(stats.clone());
        let derived = seq.derived_rows();
        seq.pipeline_log_syncs().context("starting the log sync thread")?;
        if cfg.benchmarks.is_some() {
            seq.wait_for_benchmarks()
                .inspect_err(|e| error!(alert = "benchmark_sync_prerequisites_missing", "refusing to serve: {e:#}"))?;
        }
        crate::node::required::queue(cfg, &mut seq, minter_schedule, clock.as_ref(), rollback).await?;
        history.catch_up_to(seq.last_seq());
        anyhow::Ok(Box::new((
            (key, tls, store, attestor, attestation),
            (relay, served, certificates, checkpoint_setup),
            (marks, folded, log_heads_setup, liveness, stats),
            (ready, warm, minter_schedule, staking_terms),
            (vault, client_auth, operator, registry_operator, access),
            (stream_tx, withdrawals_rx, manifest_rx, signing_rx),
            (turn_store, turn_vault, turn_generations, log_check_due),
            (custody, history, published, status, seq, derived),
        )))
    })
    .await?;

    let restored = routing.restored().to_vec();
    let running = staged(move || async move {
        let (
            (key, tls, store, attestor, attestation),
            (relay, served, certificates, checkpoint_setup),
            (marks, folded, log_heads_setup, liveness, stats),
            (ready, warm, minter_schedule, staking_terms),
            (vault, client_auth, operator, registry_operator, access),
            (stream_tx, withdrawals_rx, manifest_rx, signing_rx),
            (turn_store, turn_vault, turn_generations, log_check_due),
            (custody, history, published, mut status, mut seq, derived),
        ) = *sequenced;
        // The process's availability responder answers as the poster while this run serves, until it winds down.
        let answering = delivered.availability.as_ref().map(|feed| {
            let log = crate::availability::LogSource::poster(cfg.node.log_dir.clone(), manifest_rx.clone());
            crate::availability::HandedLog::new(feed, log)
        });
        let promoted = ready.as_ref().and_then(|r| r.promoted);
        // Startup has committed through recovery: move the seeded marks cache into place, attach the
        // sequencer's live mark reports, and start the supervised task that writes them and backfills.
        let (marks_store, marks_reader, marks_backfill, marks_sources, prior) =
            marks.activate().inspect_err(|e| error!(alert = "marks_cache_failed", "refusing to serve: {e:#}"))?;
        let marks_rx = marks::track(&mut seq);

        // Before anything is sequenced, so a turn whose keys are sealed in its generation is taken first.
        match (&ready, &turn_store, &turn_vault) {
            (Some(ready), ..) => drop(turn_generations.send_replace(ready.generations.clone())),
            (None, Some(store), Some(vault)) => {
                match turn_keys::read_generations(vault, &store.release(), &seq.untaken_turns()).await {
                    Ok(read) => drop(turn_generations.send_replace(read)),
                    Err(e) => warn!("reading the schedule's generations of this node's turns failed at start: {e:#}"),
                }
            }
            _ => {}
        }
        let ((tx, rx), warm) = price_feeds::channel(warm, &mut status.feeds);
        // A member's first stamps are admitted under the sample it took before connecting.
        let sample = ready.as_ref().map(|ready| ready.sample);
        if let Some(sample) = sample {
            tx.send(Request::TimeSample(sample)).await.map_err(|_| anyhow!("the sequencer's queue is closed"))?;
        }
        let marks_live = marks::live(marks_rx);
        let catch_up = crate::history::marks::run::CatchUp { prior, folded };
        let marks_task = marks::task(marks_store, tx.downgrade(), marks_backfill, marks_sources, marks_live, catch_up);
        let (recovery, history_rx, listings) = (seq.take_recovery_checkpoints(), seq.history(), seq.listings());
        let from_seq = seq.last_seq().map_or(1, |seq| seq.saturating_add(1));
        let sequencer = crate::sequencer_thread::Worker::start(seq.run(rx), cpu)?;
        let mut tasks: JoinSet<TaskResult> = JoinSet::new();
        tasks.spawn(marks_task);
        let (samples, samples_rx) = watch::channel(sample);
        let trusted = || trusted_time::TrustedClock::new(clock.clone(), samples_rx.clone(), cfg.time.max_drift);
        let final_signer = promoted.map(|_| AccountId(key.address()));
        let struck = liveness::spawn_checkpoints(&mut tasks, checkpoint_setup, &tx, recovery, final_signer);
        super::release_program::spawn(cfg, store.as_deref(), &mut tasks)?;
        crate::price_challenges::spawn(cfg, &mut tasks)?;
        crate::dispute::spawn_key_hold(cfg, (held, &key), &mut tasks);
        let released = log_heads_setup.as_ref().map(|setup| setup.released.subscribe());
        if let Some(setup) = log_heads_setup {
            tasks.spawn(setup.spawn(tx.clone(), trusted()));
        }
        log_check::spawn(cfg, &mut tasks, (log_check_due, turn_store.as_ref()), &key, &tx, trusted())?;
        let started = liveness::Started { promoted, from_seq, key: &key, store: store.as_deref(), keys: start, kept };
        let serving = liveness::start(cfg, (liveness, released.clone()), started, &tx, trusted(), &mut tasks)?;
        let replacement = serving.replacement();

        // A successor's request stops sequencing through `drain_rx`, once the vault approves it; the
        // stop itself goes to the sequencer as a final-checkpoint request, which refuses while the
        // checkpoint gate would withhold the checkpoint.
        let (drain_tx, drain_rx) = mpsc::channel(1);
        let handover_stop_tx = tx.clone();
        let mut handover = JoinSet::new();
        if let Some(store) = &store
            && let Some(predecessor) =
                crate::handover::Predecessor::bind(cfg, store, attestor, &key, trusted(), drain_tx, signing_rx).await?
        {
            handover.spawn(predecessor.with_secrets(delivered.store.clone()).with_engine(&tx).run());
        }
        if let Some(store) = &store
            && let Some((vault, read)) = crate::handover::assigned::release_readers(cfg)?
        {
            let (store, every, trusted) = ((store.clone(), final_signer), keys::RELEASE_CHECK_EVERY, trusted());
            tasks.spawn(async move { ("release", liveness::watch_release(vault, store, every, trusted, read).await) });
        }
        if let (Some(store), Some(vault)) = (turn_store, turn_vault) {
            let (release, every) = (store.release(), keys::RELEASE_CHECK_EVERY);
            // What a member's start published from the latest agreed block stands until finality reaches it.
            let started = (release, ready.as_ref().map(|ready| ready.generations.clone()).unwrap_or_default());
            let watch = turn_keys::watch_turn_generations(
                vault,
                started,
                operator.address,
                tx.clone(),
                turn_generations,
                every,
            );
            tasks.spawn(async move { ("turn generations", watch.await) });
        }
        if store.is_some() && cfg.operator.rotation_enabled {
            // The incumbent pages when an election names another operator and, past the effective
            // time, when no successor has taken the keys.
            handover::spawn_watch(
                &mut tasks,
                tx.clone(),
                cfg.operator()?.address,
                clock.clone(),
                samples_rx.clone(),
                cfg.time.max_drift,
            );
        }

        if let Some(authority) = &delivered.authority {
            authority.send_replace(crate::secrets::Authority::Log {
                tx: tx.downgrade(),
                configured: operator,
                installed: registry_operator,
                trusted: Arc::new(trusted()),
            });
        }
        let tick = cfg.node.tick;
        let ticks = tx.clone();
        tasks.spawn(async move { ("ticker", run_ticker(ticks, tick).await) });
        if let Some(relay) = relay {
            tasks.spawn(async move { ("collateral", relay.run().await) });
        }

        let operator_hostname = ticker::start_operator_hostname(cfg, &mut tasks, trusted())?;
        // The monitor exports quote times only for the sources this config still feeds, and holds them to the listings.
        let fed = monitor::Fed::of(cfg, cfg!(feature = "production")).restoring(&restored);
        let (time_cfg, time_tx, time_clock) = (cfg.time.clone(), tx.clone(), clock.clone());
        tasks.spawn(async move { ("trusted_time", trusted_time::run(time_cfg, time_clock, time_tx, samples).await) });
        let reading = (clock, &samples_rx);
        price_feeds::start(&mut tasks, warm, (cfg.feeds.clone(), delivered, listings), &tx, &status.feeds, reading)?;

        let sealed = certificates.map(|certificates| Sealed { store: store.clone(), certificates, trusted: trusted() });
        let trusted_clock = trusted();
        // What trusted time had reached once a successor confirms, which the member never falls below.
        let handover_clock = trusted();

        let mock_custody = cfg.custody.provider == CustodyProvider::Mock;
        let custody_tx = tx.clone();
        tasks.spawn(async move { ("custody", custody.run(withdrawals_rx, custody_tx).await) });

        let backfills = Arc::new(Semaphore::new(MAX_BACKFILLS));
        let wired = wiring::Wiring { cfg, key: &key, derived: &derived, stream: &stream_tx, manifest: &manifest_rx };
        let (history_reader, history_feed, deriver) =
            wired.history(&history, &backfills, metrics.full_replays.clone())?;
        let (history_task, history_stopper) = shutdown::spawn_history(history, history_feed, deriver);
        let (history_finished, handing_over) = (false, None);

        let (no_price_after, latest) = (cfg.alerts.no_price_after, samples_rx.clone());
        let monitoring = monitor::run(tx.clone(), metrics.clone(), no_price_after, fed, latest, clock.clone());
        tasks.spawn(async move { ("monitor", monitoring.await) });

        let certificates = CertificateTask::configured(&cfg.api, tls.key, metrics, sealed)?;
        let listener =
            TcpListener::bind(cfg.node.listen).await.with_context(|| format!("binding {}", cfg.node.listen))?;
        let limits =
            Arc::new(ApiLimits::new(&cfg.api).with_timing(&metrics.latency).frozen(start.frozen).struck(struck));
        ticker::start_screening_refresh(access.as_ref(), &client_auth, &operator, clock, &mut tasks);
        let signing = Signing::new(key, cfg.custody.chain_id, vault, cfg.api.heartbeat_interval, trusted_clock);
        let app = router(ApiState {
            protocol: engine_core::protocol::ProtocolVersion::LATEST,
            tx,
            stream: stream_tx,
            attestation,
            auth: client_auth,
            access,
            operator,
            mock_custody,
            payouts_enabled: mock_custody || cfg.checkpoints.is_some(),
            clock: clock.clone(),
            log_dir: cfg.node.log_dir.clone(),
            daily_snapshots: ServedSnapshots::for_config(cfg)?,
            manifest: manifest_rx,
            backfills,
            limits: limits.clone(),
            history: history_reader,
            marks: marks_reader,
            stats,
            minter_schedule,
            staking_terms,
            status,
            collateral: served,
            listing: Default::default(),
            archive_objects: crate::archive::Bucket::for_config(cfg)?,
            operators: ticker::start_operators(&cfg.custody, &cfg.api, &mut tasks)?,
            operator_hostname,
            watchers: crate::watchers::spawn(
                crate::watchers::Feed::new(
                    &cfg.watchers,
                    (cfg.custody.chain_id, cfg.custody.vault.parse::<AccountId>().context("custody.vault")?.0),
                    clock.clone(),
                    released.clone(),
                ),
                metrics.clone(),
                &mut tasks,
            )?,
            signing: Arc::new(serving.signing(signing).with_history(history_rx)),
        });
        info!(listen = %listener.local_addr()?, "api up over TLS");
        // After the bind, so the CA's validation connections find the listener.
        if let Some(certificates) = certificates {
            tasks.spawn(async move { ("certificate", certificates.run().await) });
        }
        let (api, retained) = (cfg.api.clone(), limits.clone());
        tasks.spawn(async move { ("api", serve(listener, tls.acceptors, app, limits, api).await) });
        tasks.spawn(async move { ("rate limits", run_retain(retained).await) });

        let supervised = Supervised {
            tasks,
            history_task,
            history_finished,
            sequencer,
            handover,
            handing_over,
            replaced: false,
            outcome: Ok(()),
        };
        anyhow::Ok(Box::new(Running {
            supervised,
            drain_rx,
            handover_stop_tx,
            replacement,
            history_stopper,
            handover_clock,
            released,
            store,
            published,
            answering,
        }))
    })
    .await?;

    staged(move || wind_down(cfg, start, routing, *running)).await
}
