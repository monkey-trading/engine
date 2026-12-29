//! Pure recovery validation and restoration of authenticated durable checkpoint work.

use super::*;
use crate::log::ReplayWorkers;
use crate::sequencer::alerts::{BinaryVolAlert, Levels};
use crate::sequencer::replay::Replay;

mod validation;

impl Sequencer {
    /// Rebuilds state by replaying the existing log, if there is one, and opens it for appending.
    /// Signs, logs, and hands to custody any withdrawal the log ends before signing.
    /// The node checks the posted chain anchor before invoking recovery.
    /// Error cases:
    /// - the log cannot be read or replayed (see `read_log`)
    /// - the log records a client auth or an operator other than the config's, or a genesis it did
    ///   not apply in full, one no config loaded today can give, or one other than the config's
    /// - the log cannot be opened for appending, or written
    pub fn recover(
        cfg: SequencerConfig<'_>,
        key: Arc<EnclaveKey>,
        stream: broadcast::Sender<Arc<StreamMsg>>,
        withdrawals: mpsc::UnboundedSender<SignedWithdrawal>,
    ) -> anyhow::Result<Self> {
        let log = Self::read_log_for_recovery(
            cfg.log_dir,
            Some(crate::log::CheckpointDomain { chain_id: cfg.chain_id, vault: cfg.vault }),
            Some(AccountId(key.address())),
            cfg.checkpoints.as_ref().map(|_| cfg.checkpoint_parent),
            |_| {},
        )?;
        Self::recover_from(log, cfg, key, stream, withdrawals)
    }

    /// Reads the log in `dir` a segment at a time and replays it as it goes, handing each entry to
    /// `observe` as well, so that a check of the log before recovery sees exactly what it replays.
    /// Error cases:
    /// - the log cannot be read, or fails its manifest check (`SegmentedLog::open`) or replay (`Replay`)
    pub fn read_log(dir: &Path, mut observe: impl FnMut(&LogEntry)) -> anyhow::Result<ReplayedLog> {
        Self::read_log_in_domain(dir, None, &mut observe)
    }

    /// Reads one log in a known custody deployment; signatures and the observer see that read.
    /// Error cases:
    /// - log reading or strict signature/root replay fails
    pub fn read_log_in_domain(
        dir: &Path,
        domain: Option<crate::log::CheckpointDomain>,
        mut observe: impl FnMut(&LogEntry),
    ) -> anyhow::Result<ReplayedLog> {
        Self::read_log_with_trust(dir, domain, None, &mut observe)
    }

    /// Reads one authenticated stream with an independently trusted withdrawal authority.
    /// Error cases:
    /// - reading, replay, or release authorization fails
    pub fn read_log_with_trust(
        dir: &Path,
        domain: Option<crate::log::CheckpointDomain>,
        signer: Option<AccountId>,
        mut observe: impl FnMut(&LogEntry),
    ) -> anyhow::Result<ReplayedLog> {
        Self::read_log_for_recovery(dir, domain, signer, None, &mut observe)
    }

    /// Replays the exact signed outstanding chain relative to a trusted finalized anchor.
    /// Error cases:
    /// - reading, signature/root replay, or outstanding parent continuity fails
    pub(crate) fn read_log_for_recovery(
        dir: &Path,
        domain: Option<crate::log::CheckpointDomain>,
        signer: Option<AccountId>,
        parent: Option<crate::log::CheckpointParent>,
        observe: impl FnMut(&LogEntry),
    ) -> anyhow::Result<ReplayedLog> {
        let (authorities, workers) = (Default::default(), ReplayWorkers::available());
        Self::read_log_with_authorities(dir, domain, signer, parent, authorities, observe, None, None, None, workers)
    }

    /// Replays accepted history while requiring the current signer for the unanchored tail, its command
    /// seals checked ahead by `workers`. `capture`, when set, records the cumulative command-prefix digest
    /// at that seq from the replayed bytes for the posted-head check.
    /// Error cases:
    /// - trusted history is inconsistent, or ordinary replay/recovery validation fails
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn read_log_with_authorities(
        dir: &Path,
        domain: Option<crate::log::CheckpointDomain>,
        signer: Option<AccountId>,
        parent: Option<crate::log::CheckpointParent>,
        authorities: crate::checkpoints::SignerHistory,
        observe: impl FnMut(&LogEntry),
        marks: Option<crate::history::marks::MarkSink>,
        stats: Option<crate::stats::Stats>,
        capture: Option<u64>,
        workers: ReplayWorkers,
    ) -> anyhow::Result<ReplayedLog> {
        let mut replay = parent
            .map_or_else(|| Replay::with_trust(domain, signer), |parent| Replay::with_recovery(domain, signer, parent));
        replay.set_authorities(authorities)?;
        if let Some(seq) = capture {
            replay.capture_link_at(seq);
        }
        Self::replay_log(replay, dir, observe, marks, stats, workers, None)
    }

    /// `read_log_with_authorities`, going on from `start`, a daily snapshot whose checkpoint the log holds, and
    /// reading only the log after it (`Replay::replay_after`), recording into `stats` as it stands: the record the
    /// snapshot carries (`Stats::restore`), or one started over at the snapshot.
    /// Error cases:
    /// - as `read_log_with_authorities`, or the snapshot does not stand where the log holds its checkpoint
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn read_log_starting(
        start: crate::daily_snapshots::Signed,
        dir: &Path,
        (domain, signer, parent): (
            Option<crate::log::CheckpointDomain>,
            Option<AccountId>,
            Option<crate::log::CheckpointParent>,
        ),
        authorities: crate::checkpoints::SignerHistory,
        observe: impl FnMut(&LogEntry),
        marks: Option<crate::history::marks::MarkSink>,
        stats: Option<crate::stats::Stats>,
        capture: Option<u64>,
        workers: ReplayWorkers,
    ) -> anyhow::Result<ReplayedLog> {
        let mut replay = parent
            .map_or_else(|| Replay::with_trust(domain, signer), |parent| Replay::with_recovery(domain, signer, parent));
        replay.set_authorities(authorities)?;
        if let Some(seq) = capture {
            replay.capture_link_at(seq);
        }
        Self::replay_log(replay, dir, observe, marks, stats, workers, Some(start))
    }

    /// Reads the log in `dir` through `replay`, as recovery reads a whole log, or the log after `start`, a
    /// daily snapshot, from it: each mark handed to `marks`, each command recorded into `stats`, `observe`
    /// seeing each entry first, and the command seals checked ahead by `workers`.
    /// Error cases:
    /// - the log cannot be read, or fails its manifest check or replay
    /// - the snapshot does not stand where the log holds its checkpoint (`Replay::replay_after`)
    pub(super) fn replay_log(
        mut replay: Replay,
        dir: &Path,
        mut observe: impl FnMut(&LogEntry),
        marks: Option<crate::history::marks::MarkSink>,
        stats: Option<crate::stats::Stats>,
        workers: ReplayWorkers,
        start: Option<crate::daily_snapshots::Signed>,
    ) -> anyhow::Result<ReplayedLog> {
        if let Some(sink) = marks {
            replay.sample_marks_with(sink);
        }
        // From a daily snapshot, the caller has put the record at its checkpoint.
        match (stats, &start) {
            (Some(stats), Some(_)) => replay.record_stats_continuing(stats),
            (Some(stats), None) => replay.record_stats_with(stats),
            (None, _) => {}
        }
        let seals = crate::log::SealChecks::Every(workers);
        let (replay, log, snapshot_seq) = match start {
            Some(start) => {
                let seq = start.snapshot.offset.seq;
                let observing = |entry: &LogEntry| {
                    observe(entry);
                    Ok(())
                };
                let (replay, log) = replay.replay_after(start, dir, seals, observing)?;
                (replay, log, Some(seq))
            }
            None => {
                replay.check_ahead(dir, seals);
                let log = SegmentedLog::open_ahead(dir, |entry| {
                    observe(&entry);
                    replay.apply(&entry)
                });
                let log = replay.settled(log)?;
                (replay, log, None)
            }
        };
        replay.ensure_superseded_continued()?;
        Ok(ReplayedLog {
            log: log.into(),
            replayed: replay.finish(),
            snapshot_seq,
            legacy_authorizations: legacy::Authorizations::new(),
        })
    }

    /// Recovers the log `read_log` already authenticated.
    /// Error cases:
    /// - the log records a client auth or an operator other than the config's, or a genesis it did
    ///   not apply in full (see `GenesisProgress::ensure_closed`), one no config loaded today can
    ///   give, or one other than the config's (see `GenesisProgress::ensure_matches`)
    /// - the log cannot be opened for appending, or written
    pub fn recover_from(
        mut log: ReplayedLog,
        cfg: SequencerConfig<'_>,
        key: Arc<EnclaveKey>,
        stream: broadcast::Sender<Arc<StreamMsg>>,
        withdrawals: mpsc::UnboundedSender<SignedWithdrawal>,
    ) -> anyhow::Result<Self> {
        log.validate_recovery(&cfg, AccountId(key.address()))?;
        let log_check = log_check::LogCheck::recovered(cfg.log_check, cfg.operator.address, &log.replayed);
        // A replay that went on from a daily snapshot verified only the log after its checkpoint. The commands before
        // it whose links the snapshot carries, which a follower that trails it resumes among, are checked on a thread
        // of their own after the start, against the descriptors the node serves those segments by, so nothing the log
        // sets runs before the first command.
        let verified_from = log.replayed.resumed_after.map(crate::log::Offset::next);
        let back = verified_from.filter(|_| log.log.manifest_view().catalog.is_none()).map(|_| {
            let domain = crate::log::CheckpointDomain { chain_id: cfg.chain_id, vault: cfg.vault };
            let replayed = &mut log.replayed;
            let links = std::mem::take(&mut replayed.carried_links);
            let (activations, roots) = (&replayed.activations, &replayed.checkpoint_roots);
            let trust = (domain, replayed.checkpoint_signers.clone());
            crate::sequencer::replay::Back::new(cfg.log_dir, links, activations, roots, log.log.manifest_view(), trust)
        });
        let ReplayedLog { log, replayed, snapshot_seq, legacy_authorizations } = log;
        let Replayed {
            origin,
            engine,
            commands,
            checkpoints,
            unsigned,
            deferred,
            accounting,
            last_checkpoint_ts,
            last_signed_checkpoint,
            last_checkpoint_offset,
            params_seq,
            recovery_work,
            recovery_anchor_work,
            recovery_base,
            checkpoint_signers,
            genesis,
            activations,
            command_prefix,
            prefix_ring,
            mut points,
            tip_seal,
            legacy_deposits,
            legacy_approvals,
            unreleased,
            payout_order,
            delivered,
            mut authorized,
            access_failed,
            last_marks,
            derived,
            fold,
            ..
        } = replayed;
        let replayed_last_marks = last_marks;
        // The tip is the end of the last seal signer's run, where a promotion's anchor may stand: its prefix is kept.
        if let Some(seq) = engine.last_seq() {
            points.keep(seq, engine_core::eip712::B256::from(command_prefix));
        }
        let mut legacy_authorizations = legacy_authorizations;
        if ProtocolVersion::LATEST.supports_deposit_finality() {
            for (key, seq) in
                legacy_approvals.authorize(&engine, &legacy_deposits, &legacy::FinalityProof::default())?
            {
                legacy_authorizations.entry(key).or_insert(seq);
            }
        }
        let checkpoint_unsigned = cfg.checkpoints.is_some()
            && (!unsigned.is_empty() || !deferred.is_empty() || engine.withdrawal_approvals().next().is_some());
        info!(commands, checkpoints, snapshot_seq, "recovered from log");
        if let Some(ts) = last_checkpoint_ts {
            cfg.metrics.last_checkpoint_seconds.set(ts as f64 / 1000.0);
        }
        cfg.metrics.access_pending_deposits.set(engine.pending_deposits().len() as i64);
        let access_alerts = AccessAlerts::recovered(access_failed);
        let benchmark_schedule = watch::channel(BenchmarkSchedule::from_engine(&engine)).0;
        // The last checkpoint the log actually holds, for `Sequencer::checkpoint`'s
        // one-checkpoint-per-seq dedup: the missing trailing one is written on demand.
        let dedup_checkpoint_seq = last_signed_checkpoint.as_ref().map(|checkpoint| checkpoint.seq);
        let close_spread_ceilings = cfg.close_spread_ceilings.clone();
        let (last_ts, start) = (engine.now(), past_held_quotes(&engine));
        let queued_redemptions = engine.notes().is_some_and(|notes| notes.next_ticket > 0);
        let (cover, own) = (origin.cover(), AccountId(key.address()));
        // This key's last seal, as the replay holds it, the snapshot it went on from carrying the seals before it; a
        // snapshot that carries none has it read from the log, taking only a seal the replay vouches for: at or before
        // its last command, over the cumulative prefix the replay holds at that seq.
        let previous = match cover.last_seal(&own) {
            Some(previous) => Some(previous),
            None => {
                let last = engine.last_seq();
                let vouched = |seal: &crate::log::PqSeal| {
                    last.is_some_and(|last| seal.seq <= last) && prefix_ring.prefix_at(seal.seq) == Some(seal.prefix)
                };
                crate::log::journal::last_seal(cfg.log_dir, own, key.pq_public_key(), vouched)?
            }
        };
        let journal =
            journal::Journal::recovered(&key, previous, cover.last_command(&own), (cover.head(), cover.after_head()))?;
        let mut sequencer = Self {
            #[cfg(test)]
            activates_up_to: crate::sequencer::withdrawal_scenario::held_version(),
            legacy_deposits,
            legacy_approvals,
            legacy_authorizations,
            next_seq: engine.last_seq().map_or(0, |s| s + 1),
            last_ts: engine.now(),
            last_checkpoint: engine.last_seq(),
            dedup_checkpoint_seq,
            engine,
            log: log.into_writer(cfg.segment_commands.max(1), cfg.manifest)?,
            key,
            command_link: origin.link,
            checkpoint_every: cfg.checkpoint_every.max(1),
            chain_id: cfg.chain_id,
            vault: cfg.vault,
            stream,
            withdrawals,
            outbox: Vec::new(),
            time: TimeGate::new(cfg.max_drift, cfg.clock.instant()).resuming(last_ts, start),
            clock: cfg.clock,
            required: Vec::new(),
            client_auth: cfg.client_auth,
            access_policy: cfg.access_policy,
            close_spread_ceilings,
            deficit: DeficitAlert::default(),
            loss: LossAlert::default(),
            notes_alert: NotesAlert::after_start(queued_redemptions),
            sources_alert: Default::default(),
            binary_vol_alert: BinaryVolAlert::default(),
            benchmark_alerts: BenchmarkAlerts::default(),
            access_alerts,
            operator: cfg.operator,
            registry_operator: cfg.registry_operator,
            turn_release: cfg.turn_release,
            turn_sealing: cfg.turn_sealing,
            sealed_keys: cfg.sealed_keys,
            log_check,
            governance: cfg.governance,
            fault_proof: cfg.fault_proof,
            sub_account_factory: cfg.sub_account_factory,
            governance_record: cfg.governance_record,
            inputs: cfg.inputs,
            roots: roots::Roots::start(cfg.metrics.state_root.reads_refused.clone())?,
            metrics: cfg.metrics,
            gate: cfg.checkpoints.map(|sink| {
                let mut gate = Gate::new(sink, cfg.checkpoint_parent);
                gate.registry = cfg.checkpoint_registry;
                gate.stalled_after = cfg.checkpoint_stalled_after;
                gate.approvals = cfg.approval_registry;
                gate.times.wanted = cfg.times_registry;
                gate.signing = cfg.checkpoint_signing;
                gate
            }),
            accounting,
            horizon_stalled: false,
            horizon_held_proposals: BTreeSet::new(),
            benchmark_sync: false,
            benchmark_sync_enabled: false,
            benchmark_sync_skipped: true,
            benchmark_time_refused: false,
            benchmark_schedule,
            benchmark_schedule_dirty: false,
            benchmark_schedule_pending: false,
            sealing: cfg.history_sealing,
            progress: Progress { genesis, activations, checkpoints, params_seq },
            command_prefix,
            prefixes: prefixes::retained(&prefix_ring),
            points,
            signer_epoch: cfg.signer_epoch,
            tip_seal_epoch: tip_seal.filter(|(sealer, _)| *sealer == own).and_then(|(_, epoch)| epoch),
            derived: watch::channel(derived).0,
            history: watch::channel(None).0,
            snapshot_base: recovery_base,
            snapshot_work: recovery_work.clone(),
            snapshot_anchor_work: recovery_anchor_work.clone(),
            snapshot_signers: checkpoint_signers,
            captures: snapshots::Captures::publishing(cfg.daily_snapshots.as_deref(), dedup_checkpoint_seq, fold),
            marks: Default::default(),
            pipeline: None,
            after_sync: Vec::new(),
            house: house::Latest::recovered(last_checkpoint_offset.zip(last_signed_checkpoint.clone())),
            log_heads: cfg.log_heads,
            checkpoint_waits: None,
            paced_waits: Default::default(),
            handover_waits: None,
            journal,
        };
        if let Some(first) = verified_from {
            sequencer.log.verified_from(first);
        }
        if let Some(back) = back {
            let lower = sequencer.log.lowers_verified_from();
            let checking = std::thread::Builder::new().name("verified-back".into());
            let check = move || {
                if let Some(seq) = back.check() {
                    lower(seq);
                }
            };
            checking.spawn(check).context("starting the check of the log before the daily snapshot")?;
        }
        // v2 answers name the recovered head from the start, as the posted log head's watch starts at it.
        let history = sequencer.released_head().map(|released| sequencer.history_at(released.head));
        sequencer.history.send_replace(history);
        sequencer.marks.take_recovered(replayed_last_marks);
        {
            let _span = info_span!("command", id = sequencer.engine.last_seq()).entered();
            sequencer.deficit.note(sequencer.engine.house_nav());
            sequencer.notes_alert.note(sequencer.engine.notes_redemption_held());
            let levels = Levels::read(&sequencer.engine);
            sequencer.binary_vol_alert = BinaryVolAlert::after_start(!levels.none_set());
            sequencer.binary_vol_alert.note(&levels);
            // A gated node pauses withdrawals until its first reconciliation proves the books.
            sequencer.metrics.withdrawals_paused.set(i64::from(sequencer.gate.is_some()));
        }
        for (account, amount, nonce) in unsigned {
            let _span = info_span!("command", id = sequencer.engine.last_seq()).entered();
            warn!(%account, nonce, "the log ends before this approved withdrawal was signed");
            if let Some(gate) = &mut sequencer.gate {
                gate.pending.push((sequencer.engine.last_seq().expect("approval has a seq"), account, amount, nonce));
            } else {
                sequencer.sign_withdrawal(account, amount, nonce)?;
            }
        }
        if sequencer.gate.is_none() {
            // A gated node re-signs durable approvals through the checkpoint worker; without a
            // gate, custody is the mock and takes the typed payout directly. The crash this
            // recovery serves can sit between the approval's checkpoint sync and its signature
            // sync, so that checkpoint may already be durable: write one only when the log lacks
            // it at this seq.
            let mut approval_checkpointed =
                last_signed_checkpoint.as_ref().is_some_and(|cp| Some(cp.seq) == sequencer.engine.last_seq());
            for approval in sequencer.owe_unsigned(unreleased, &payout_order) {
                let _span = info_span!("command", id = sequencer.engine.last_seq()).entered();
                warn!(account = %approval.account, nonce = approval.nonce, "the log ends before this approved withdrawal was signed");
                if !approval_checkpointed {
                    sequencer.checkpoint()?;
                    approval_checkpointed = true;
                }
                sequencer.sign_mock_authorization(approval)?;
            }
        }
        if let Some(gate) = &mut sequencer.gate {
            gate.pending.extend(deferred);
            anyhow::ensure!(
                payout_order.len() + delivered == sequencer.engine.withdrawal_approvals().count(),
                "immutable approval lacks its validated event order"
            );
            gate.backlog = payout_order.into_iter().map(|(key, index)| (key, index, authorized.remove(&key))).collect();
        }
        sequencer.recover_backlog()?;
        if let Some(gate) = &mut sequencer.gate {
            // Resume every durable signature before extending the chain. In particular an
            // unmined child remains a live commitment even while latest equals finalized.
            for work in &recovery_work {
                gate.parent = crate::log::CheckpointParent {
                    has_checkpoint: true,
                    seq: work.checkpoint.seq,
                    root: work.checkpoint.root.parse()?,
                };
            }
            if let Some(registry) = &gate.registry {
                let mut registry =
                    registry.lock().map_err(|_| anyhow::anyhow!("checkpoint work registry is poisoned"))?;
                registry.extend(
                    recovery_anchor_work.iter().chain(&recovery_work).map(|work| (work.checkpoint.seq, work.clone())),
                );
            }
            gate.recovery = recovery_anchor_work.into_iter().chain(recovery_work).collect();
        }
        if checkpoint_unsigned {
            if sequencer
                .gate
                .as_ref()
                .is_some_and(|gate| gate.parent.has_checkpoint && Some(gate.parent.seq) == sequencer.engine.last_seq())
            {
                let cp = last_signed_checkpoint.context("finalized recovery parent lacks its signed checkpoint")?;
                if sequencer.gate.as_ref().is_some_and(|gate| gate.recovery.is_empty()) {
                    sequencer.queue_checkpoint(cp)?;
                }
            } else {
                sequencer.paced_checkpoint()?;
            }
        }
        sequencer.prove_loaded()?;
        sequencer.flush()?;
        Ok(sequencer)
    }
}

/// One past the last sequenced time at which a quote the engine holds counts: a run's stamps hold
/// there, dropping venue quotes, until the pace from its last stamp reaches it. A restart takes as
/// long as the host likes and the clock then reads what it likes within the drift bound, so a quote
/// carried across one must not price the market from before it.
fn past_held_quotes(engine: &Engine) -> Millis {
    let held = engine.markets().values().flat_map(|market| {
        let next = market.futures.iter().flat_map(|futures| futures.next_quotes.values());
        let max_age_ms = market.spec.price_rules.max_age_ms;
        market.quotes.values().chain(next).map(move |quote| quote.ts.saturating_add(max_age_ms).saturating_add(1))
    });
    held.max().unwrap_or(Millis::MIN)
}
