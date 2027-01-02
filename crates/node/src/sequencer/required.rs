//! Commands the engine must accept before anything else: the client auth, the operator, protocol
//! activation, and genesis. Like any command, they wait for a stamp trusted time admits.

use anyhow::{Context, bail};
use engine_core::Engine;
use engine_core::auth::{ClientAuth, Operator};
use engine_core::carry::CarryPart;
use engine_core::command::{AdminCommand, Command};
use engine_core::deposits::LegacyDeposit;
use engine_core::params::NotionalWeighting;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Millis;
use tracing::{error, info, warn};

use crate::config::Genesis;
use crate::sequencer::Sequencer;
use crate::sequencer::genesis::{
    GENESIS_REF, carried_genesis_commands, check_carried_genesis_at, is_carry_part, listed_under,
};
use crate::trusted_time::Sample;

/// The version the node records the config's sub-account factory under: from it a sub-account's volume tier,
/// toxicity score and emissions are its owner's (`sub_accounts::standing`), so no log opens a sub-account that
/// earns a standing of its own.
pub(crate) const SUB_ACCOUNTS_FROM: ProtocolVersion = ProtocolVersion::V98;

mod hybrid;
use hybrid::BEFORE_HYBRID;
mod receipts;
mod rollback;
pub(crate) use hybrid::latest_for;
pub(in crate::sequencer) use rollback::refusal;
use rollback::resumption_due;
pub(super) use rollback::runs_alone;

impl Sequencer {
    /// Takes `sample` as the latest trusted time, and sequences any queued required commands it
    /// admits.
    /// Error cases:
    /// - the engine rejects a queued required command
    /// - the log cannot be written
    pub(super) fn take_sample(&mut self, sample: Sample) -> anyhow::Result<()> {
        if self.benchmark_sync_enabled {
            let (host_ms, now) = (self.clock.now_ms(), self.clock.instant());
            let ts = self.time.stamp(host_ms, self.last_ts, now);
            self.benchmark_time_refused |= !self.time.can_admit(host_ms, ts, now);
        }
        self.time.update(sample);
        if self.benchmark_sync_enabled {
            if let Some(ts) = self.admitted_ts(None) {
                self.sequence_queued(ts)?;
            }
            Ok(())
        } else {
            self.sequence_queued_if_admitted()
        }
    }

    /// `take_sample` outside `run`, flushing what it sequences: how a test gives a sequencer trusted
    /// time before it runs.
    /// Error cases:
    /// - as `take_sample`, or the log cannot be flushed
    #[cfg(test)]
    pub fn trust(&mut self, sample: Sample) -> anyhow::Result<()> {
        self.take_sample(sample)?;
        self.flush()
    }

    /// Requires a signed publisher snapshot applied since this start before any rollover is charged,
    /// holding ordinary sequencing only once one is due. A start resumes sequenced time as a
    /// trusted-time halt does: its first admitted stamp holds over an unpaid rollover (see
    /// `note_benchmark_time_admission`), and a log that has paid every rollover due by then, as after
    /// a turn's handover, sequences at once. A rollover that comes due before a snapshot applies holds
    /// then, as a changed schedule's does (see `admit_benchmark_schedule`): the log's last snapshot
    /// may predate a schedule change this start cannot see.
    /// Error cases:
    /// - a scheduled legacy log needs activation prerequisites that would charge rollovers first
    pub fn wait_for_benchmarks(&mut self) -> anyhow::Result<()> {
        let missing = if self.engine.client_auth().is_none() {
            Some("client auth")
        } else if self.engine.operator().is_none() {
            Some("operator")
        } else if self.engine.params().is_some_and(|params| params.toxicity.notional.is_none()) {
            Some("toxicity notional weighting")
        } else {
            None
        };
        if self.engine.next_rollover().is_some()
            && let Some(prerequisite) = missing
        {
            bail!(
                "benchmark synchronization requires recorded {prerequisite}; legacy logs need prerequisite migration before configuring publishers"
            );
        }
        self.benchmark_sync_enabled = true;
        self.benchmark_time_refused = true;
        self.benchmark_schedule_pending = true;
        Ok(())
    }

    /// Requires another publisher attempt if refused time, or a start's, resumes over an unpaid
    /// rollover. Time that resumes with none unpaid holds nothing, and ends a `benchmark_sync_pending`
    /// episode an earlier start left open, which the alert outbox keeps: with no hold, this process
    /// has none open.
    pub(super) fn note_benchmark_time_admission(&mut self, admitted: bool, ts: Millis) {
        if !self.benchmark_sync_enabled {
            return;
        }
        if !admitted {
            self.benchmark_time_refused = true;
        } else if std::mem::take(&mut self.benchmark_time_refused) && !self.benchmark_sync {
            if self.engine.next_rollover().is_some_and(|next| next <= ts) {
                self.benchmark_sync = true;
                warn!(alert = "benchmark_sync_pending", "waiting for signed publisher history before catching up");
            } else {
                info!(
                    alert_resolved = "benchmark_sync_pending",
                    "no rollover is unpaid; sequencing without a snapshot"
                );
            }
        }
    }

    /// The seq of the last command in the log, if any.
    pub fn last_seq(&self) -> Option<u64> {
        self.engine.last_seq()
    }

    /// Whether genesis has yet to run: its last command, the house capital credit, is not in the
    /// log. Recovery refuses a log that started genesis without closing it, so such a log holds no
    /// more than protocol activation.
    pub fn needs_genesis(&self) -> bool {
        !self.engine.is_credited(GENESIS_REF)
    }

    /// The checkpoint the log's carried genesis took its state from, once it applied in full.
    pub(crate) fn carried_from(&self) -> Option<engine_core::carry::CarrySource> {
        self.engine.carried_from()
    }

    /// Records the config's client auth and operator and activates the latest protocol version,
    /// whichever the log lacks, from `V56` the config's vote contract, and the config's fault proof
    /// contract, recorded once `V70` is in force, then checkpoints. While votes govern at the stamp,
    /// activation and the access policy wait for a passed vote instead (see `sequence_queued`). All run
    /// at the log's next seq, so earlier commands keep the rules they ran under, once trusted time admits
    /// a stamp (see `sequence_required`).
    /// `recover` has already refused a log that records another client auth, operator, vote contract or
    /// fault proof contract.
    /// Error cases:
    /// - the schedule's governance record names another vote or fault proof contract than one it would
    ///   record (see `check_governance_record`)
    /// - the engine rejects any of them
    /// - the log cannot be written
    pub fn activate_protocol(&mut self) -> anyhow::Result<()> {
        let legacy = self.legacy_deposits.values().cloned().collect();
        let latest = self.latest_own();
        let mut cmds = activation_commands_for(&self.engine, &self.client_auth, self.operator, latest, legacy);
        if self.engine.access_policy().is_none()
            && let Some(policy) = &self.access_policy
        {
            cmds.push(Command::Admin(AdminCommand::SetAccessPolicy(policy.clone())));
        }
        // A log upgrading to `V40` with markets listed before ceilings existed takes the config's
        // ceilings first: the registry is genesis state, and activation refuses a listed market
        // without one. The carried entries are the config's, filtered to the markets this log
        // lists: a market the log holds that the config names no ceiling for refuses the install,
        // naming it, rather than activating an uncapped log.
        let activation_at = cmds.iter().position(|cmd| {
            matches!(
                cmd,
                Command::Admin(AdminCommand::ActivateProtocol { .. } | AdminCommand::ActivateCustodyFinality { .. })
            )
        });
        if let Some(at) = activation_at
            && matches!(
                cmds[at],
                Command::Admin(
                    AdminCommand::ActivateProtocol { version } | AdminCommand::ActivateCustodyFinality { version, .. }
                ) if version >= ProtocolVersion::V40
            )
            && self.engine.close_spread_ceilings().is_none()
            // A fresh log installs the registry at genesis, after its markets are listed; a
            // completed genesis that predates ceilings takes the carry even with no markets, so
            // no V40 log runs without a registry.
            && !self.needs_genesis()
        {
            let ceilings: Vec<_> = self
                .close_spread_ceilings
                .iter()
                .filter(|ceiling| self.engine.markets().contains_key(&ceiling.market))
                .cloned()
                .collect();
            if ceilings.len() == self.engine.markets().len() {
                cmds.insert(at, Command::Admin(AdminCommand::SetCloseSpreadCeilings { ceilings }));
            }
        }
        // The vote contract is protocol: the log records the config's once (`recover` has already
        // refused a log that records another).
        let governance = self.governance.filter(|_| self.engine.governance().config.is_none());
        // So is the fault proof contract, which waits at the stamp for `V70` (see `sequence_queued`).
        let fault_proof = self.fault_proof_record();
        if governance.is_some() || fault_proof.is_some() {
            self.check_governance_record()?;
        }
        cmds.extend(governance.map(|config| Command::Admin(AdminCommand::SetGovernance(config))));
        cmds.extend(fault_proof);
        // So is the sub-account factory, which waits at the stamp for `SUB_ACCOUNTS_FROM`.
        cmds.extend(self.sub_account_factory_record());
        // With nothing else to record, the operator's ML-DSA-65 key id and its version still follow at the start's
        // stamp (`activate_hybrid_operator`).
        if cmds.is_empty() && self.engine.protocol_version() >= latest {
            return Ok(());
        }
        info!(version = ?latest, seq = self.next_seq, "activating protocol");
        self.sequence_required("protocol activation", cmds)
    }

    /// `SetFaultProof` with the config's fault proof contract and penalty, while the log records none.
    pub(super) fn fault_proof_record(&self) -> Option<Command> {
        let config = self.fault_proof.filter(|_| self.engine.operator_faults().config.is_none())?;
        Some(Command::Admin(AdminCommand::SetFaultProof(config)))
    }

    /// `SetSubAccountFactory` with the config's factory, while the log records none.
    pub(super) fn sub_account_factory_record(&self) -> Option<Command> {
        let factory = self.sub_account_factory.filter(|_| self.engine.sub_account_factory().is_none())?;
        Some(Command::Admin(AdminCommand::SetSubAccountFactory(factory)))
    }

    /// As `activate_protocol`, activating `version` instead of the latest, for tests of earlier rules,
    /// and recording the config's access policy as it does.
    /// Error cases:
    /// - the engine rejects any of them
    /// - the log cannot be written
    #[cfg(test)]
    pub(crate) fn activate_protocol_at(&mut self, version: ProtocolVersion) -> anyhow::Result<()> {
        let current = self.engine.protocol_version();
        let legacy = self.legacy_deposits.values().cloned().collect();
        let mut cmds = activation_commands(&self.engine, &self.client_auth, self.operator, legacy);
        if let (None, Some(policy)) = (self.engine.access_policy(), &self.access_policy) {
            cmds.push(Command::Admin(AdminCommand::SetAccessPolicy(policy.clone())));
        }
        let activates = |cmd: &Command| {
            matches!(
                cmd,
                Command::Admin(AdminCommand::ActivateProtocol { .. } | AdminCommand::ActivateCustodyFinality { .. })
            )
        };
        cmds.retain(|cmd| !activates(cmd) || current < version);
        for cmd in &mut cmds {
            if let Command::Admin(admin) = cmd
                && activates(&Command::Admin(admin.clone()))
            {
                let legacy_deposits = match admin {
                    AdminCommand::ActivateCustodyFinality { legacy_deposits, .. } => std::mem::take(legacy_deposits),
                    _ => Vec::new(),
                };
                *admin = if version.supports_deposit_finality() && !self.engine.deposit_finality_enabled() {
                    AdminCommand::ActivateCustodyFinality { version, legacy_deposits }
                } else {
                    AdminCommand::ActivateProtocol { version }
                };
            }
        }
        if cmds.is_empty() {
            return Ok(());
        }
        self.sequence_required("protocol activation", cmds)
    }

    /// Gives parameters the log set before `V11`, which do not weigh toxicity markouts by notional,
    /// the config's `weighting`, ahead of `activate_protocol`: `V11` refuses to activate over
    /// parameters without it. The command is the node's own, so the engine takes it unsigned however
    /// much is credited. It waits for a stamp trusted time admits, like activation.
    /// Error cases:
    /// - the engine rejects the weighting
    /// - the log cannot be written
    pub fn carry_toxicity_notional(&mut self, weighting: NotionalWeighting) -> anyhow::Result<()> {
        if self.engine.params().is_none_or(|params| params.toxicity.notional.is_some()) {
            return Ok(());
        }
        info!(prior = %weighting.prior, memory = %weighting.memory, "carrying the config's toxicity notional weighting");
        self.sequence_required("toxicity notional", vec![Command::Admin(AdminCommand::SetToxicityNotional(weighting))])
    }

    /// Checks that the engine accepts every genesis command, then sequences them as ordinary admin
    /// commands and checkpoints, once trusted time admits a stamp (see `sequence_required`). The
    /// check at load stamps at zero, so a value the engine refuses only at the admission stamp —
    /// like a staking start that has already passed — is stamped and refused, stops the
    /// sequencer, and recovery refuses the log. The check runs under the latest rules, so callers
    /// activate the protocol first, as `run` does.
    /// Error cases:
    /// - the engine would reject a genesis command (see `check_genesis`)
    /// - the engine rejects one when it is sequenced
    /// - the log cannot be written
    pub fn genesis(&mut self, genesis: &Genesis) -> anyhow::Result<()> {
        self.carried_genesis(genesis, &[])
    }

    /// `genesis`, carrying `carry`'s parts right after staking is initialised (`[genesis.carry]`).
    /// Error cases:
    /// - see `genesis`
    /// - parts that apply but leave the carry unfinished; at the stamp it takes, a carried genesis the engine
    ///   would refuse there, before any of it is written
    pub fn carried_genesis(&mut self, genesis: &Genesis, carry: &[CarryPart]) -> anyhow::Result<()> {
        let mut cmds = carried_genesis_commands(genesis, carry);
        // A log activated below `V95`, as a historical fixture is, starts no notes, which `ensure_matches` takes as
        // the config's genesis; a passed vote sets their terms once the log has the version.
        if self.queued_version() < ProtocolVersion::V95 {
            cmds.retain(|cmd| !matches!(cmd, Command::Admin(AdminCommand::InitNotes(_))));
        }
        check_carried_genesis_at(&self.client_auth, self.operator, cmds.clone(), 0)?;
        self.sequence_required("genesis", listed_under(self.queued_version(), cmds))
    }

    /// The protocol version in force once the required commands queued so far have applied.
    fn queued_version(&self) -> ProtocolVersion {
        let queued = self.required.iter().flat_map(|(_, cmds)| cmds).filter_map(|cmd| match cmd {
            Command::Admin(
                AdminCommand::ActivateProtocol { version } | AdminCommand::ActivateCustodyFinality { version, .. },
            ) => Some(*version),
            _ => None,
        });
        queued.fold(self.engine.protocol_version(), Ord::max)
    }

    /// Queues commands the engine must accept, `what` they are for, and sequences everything queued
    /// if trusted time admits a stamp now. Otherwise they wait, like any command, and run ahead of
    /// the first stamp it admits: nothing, at start, runs on the host clock alone.
    /// Error cases:
    /// - the engine rejects any queued command
    /// - the log cannot be written
    pub(super) fn sequence_required(&mut self, what: &'static str, cmds: Vec<Command>) -> anyhow::Result<()> {
        self.required.push((what, cmds));
        self.sequence_queued_if_admitted()?;
        self.flush()
    }

    /// Sequences the queued required commands if trusted time admits a stamp now.
    /// Error cases:
    /// - the engine rejects any of them
    /// - the log cannot be written
    pub(super) fn sequence_queued_if_admitted(&mut self) -> anyhow::Result<()> {
        if self.required.is_empty() {
            return Ok(());
        }
        match self.admitted_ts(None) {
            Some(ts) => self.sequence_queued(ts),
            None => Ok(()),
        }
    }

    /// Sequences the queued required commands at `ts`, checkpointing after each group that stamped one,
    /// once any benchmark hold no snapshot can end has ended (see `lift_unsigned_hold`). A group that ends the
    /// genesis is also sealed at its credit, whether or not its checkpoint is signed. A command only
    /// a passed vote may apply at `ts`, under the rules the commands before it leave in force, waits for
    /// the vote instead: an activation, then the access policy under the version it activates.
    /// Error cases:
    /// - the engine rejects any of them
    /// - the log cannot be written
    pub(super) fn sequence_queued(&mut self, ts: Millis) -> anyhow::Result<()> {
        self.lift_unsigned_hold(ts);
        let mut queued = std::mem::take(&mut self.required).into_iter();
        while let Some((what, cmds)) = queued.next() {
            info!(what, commands = cmds.len(), "sequencing required commands");
            // A carried genesis runs again at the stamp it takes, before any of it is written: a hold may have run
            // past a value the stamp refuses, such as the staking start.
            if cmds.iter().any(is_carry_part) {
                check_carried_genesis_at(&self.client_auth, self.operator, cmds.clone(), ts)
                    .context("the carried genesis at its stamp")
                    .inspect_err(|e| error!(alert = "carry_refused", "refusing to sequence genesis: {e:#}"))?;
            }
            let mut stamped = false;
            let mut cmds = cmds.into_iter();
            while let Some(cmd) = cmds.next() {
                // An activation passes the hold, as it runs no catch-up. An activation that follows the record of
                // custody receipts waits behind the hold, because the record runs a catch-up that would pay the due
                // rollover.
                let activation =
                    (cmd.is_dated_rate_activation() && !self.sends_receipts_record(&cmd)) || runs_alone(&cmd);
                if self.benchmark_sync && self.engine.next_rollover().is_some_and(|next| next <= ts) && !activation {
                    self.required.push((what, std::iter::once(cmd).chain(cmds).collect()));
                    self.required.extend(queued);
                    return Ok(());
                }
                if !resumption_due(&self.engine, &cmd) {
                    continue;
                }
                if matches!(&cmd, Command::Admin(admin) if self.engine.governed_at(admin, ts)) {
                    info!(seq = self.next_seq, ?cmd, "votes govern, so this waits for a passed vote");
                    continue;
                }
                // The fault proof contract is recorded under `V70`, which a passed vote may activate
                // later (see `apply_due_changes`).
                let fault_proof = matches!(&cmd, Command::Admin(AdminCommand::SetFaultProof(_)));
                if fault_proof && self.engine.protocol_version() < ProtocolVersion::V70 {
                    info!(seq = self.next_seq, "the fault proof contract waits for V70");
                    continue;
                }
                // The sub-account factory is recorded under `SUB_ACCOUNTS_FROM`, which a passed vote may activate
                // later.
                let factory = matches!(&cmd, Command::Admin(AdminCommand::SetSubAccountFactory(_)));
                if factory && self.engine.protocol_version() < SUB_ACCOUNTS_FROM {
                    let version = SUB_ACCOUNTS_FROM;
                    info!(seq = self.next_seq, ?version, "the sub-account factory waits for its version");
                    continue;
                }
                // Under vault custody an activation of `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` or later goes right
                // after the record it reads.
                if let Command::Admin(admin) = &cmd
                    && !self.record_receipts_before(ts, admin)?
                {
                    self.required.push((what, std::iter::once(cmd).chain(cmds).collect()));
                    self.required.extend(queued);
                    return Ok(());
                }
                let Some(events) = self.stamp(ts, cmd.clone())? else {
                    // Frozen or fenced mid-request: this command and the rest wait, like stamps the
                    // clock refuses, for the fence to open or a restart.
                    self.required.push((what, std::iter::once(cmd).chain(cmds).collect()));
                    self.required.extend(queued);
                    return Ok(());
                };
                stamped = true;
                if let Some(reason) = refusal(&events) {
                    bail!("{what}: rejected: {reason}");
                }
            }
            if stamped {
                self.checkpoint()?;
            }
            // A group that ends the genesis is sealed at its credit before any later command. The seal is the genesis
            // end, which a promoted member goes on from after a strike that left the vault no checkpoint
            // (`GenesisProgress::sealed`). The checkpoint above may have been withheld until the input counters are
            // recorded.
            if stamped && self.progress.genesis.credit_seq().is_some_and(|seq| self.engine.last_seq() == Some(seq)) {
                self.seal_log_end()?;
            }
        }
        self.activate_hybrid_operator(ts)
    }
}

/// Rejects a log that records another vote contract, fault proof contract or sub-account factory than `cfg`
/// specifies, before anything is written under it. Also rejects a log whose record of custody receipts does not match
/// the config's custody.
/// Error cases:
/// - the log records a vote contract, a fault proof contract and penalty, or a sub-account factory other than
///   the config's
/// - the log requires custody receipts for deposits, but the config's custody is the mock
/// - the log runs `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` or a later version without that record, but the config's
///   custody is the vault's, because such a log may have deposits that no custody receipt backs
pub(super) fn refuse_other_contracts(
    engine: &Engine,
    cfg: &crate::sequencer::SequencerConfig<'_>,
) -> anyhow::Result<()> {
    if let Some(recorded) = engine.governance().config.filter(|recorded| cfg.governance != Some(*recorded)) {
        bail!("the log records vote contract {recorded:?}, but the config names {:?}", cfg.governance);
    }
    if let Some(recorded) = engine.operator_faults().config.filter(|recorded| cfg.fault_proof != Some(*recorded)) {
        bail!("the log records fault proof contract {recorded:?}, but the config names {:?}", cfg.fault_proof);
    }
    if let Some(recorded) = engine.sub_account_factory().filter(|recorded| cfg.sub_account_factory != Some(*recorded)) {
        bail!("the log records sub-account factory {recorded:?}, but the config names {:?}", cfg.sub_account_factory);
    }
    let recorded = engine.records_deposit_receipts_required();
    if recorded && !cfg.vault_custody {
        bail!("the log requires custody receipts for deposits, but the config's custody is the mock");
    }
    if !recorded && cfg.vault_custody && engine.protocol_version().checks_deposit_receipts() {
        bail!(
            "the log runs protocol {:?} without requiring custody receipts for deposits, but the config's custody is \
             the vault's",
            engine.protocol_version()
        );
    }
    Ok(())
}

/// The commands that record `client_auth` and `operator` and activate the latest protocol version,
/// whichever `engine` lacks: the last before `HYBRID_OPERATOR_FROM` for an operator naming no ML-DSA-65 key id, or for a
/// log recording its operator with none.
pub(super) fn activation_commands(
    engine: &Engine,
    client_auth: &ClientAuth,
    operator: Operator,
    legacy_deposits: Vec<LegacyDeposit>,
) -> Vec<Command> {
    activation_commands_for(engine, client_auth, operator, latest_for(operator), legacy_deposits)
}

/// Builds activation for an explicit ruleset; production selects `latest_for` the config's operator.
fn activation_commands_for(
    engine: &Engine,
    client_auth: &ClientAuth,
    operator: Operator,
    version: ProtocolVersion,
    legacy_deposits: Vec<LegacyDeposit>,
) -> Vec<Command> {
    let mut cmds = Vec::new();
    if engine.client_auth().is_none() {
        cmds.push(Command::Admin(AdminCommand::SetClientAuth(client_auth.clone())));
    }
    if engine.operator().is_none() {
        cmds.push(Command::Admin(AdminCommand::SetOperator(operator)));
    }
    // A log that recorded the operator without its ML-DSA-65 key's id stays before the version that needs it, which
    // follows the id's record at a stamp the log can take it at (`activate_hybrid_operator`); a new log records the id
    // with the operator.
    let unrecorded = engine.operator().is_some_and(|recorded| recorded.pq_key_id.is_none());
    let version = if unrecorded { version.min(BEFORE_HYBRID) } else { version };
    if engine.protocol_version() < version {
        let command = if version.supports_deposit_finality() && !engine.deposit_finality_enabled() {
            AdminCommand::ActivateCustodyFinality { version, legacy_deposits }
        } else {
            AdminCommand::ActivateProtocol { version }
        };
        cmds.push(Command::Admin(command));
    }
    cmds
}

#[cfg(test)]
impl Sequencer {
    /// Builds historical unsigned/auth/storage fixtures under the V23 rules, the last before access screening.
    /// Error cases:
    /// - required historical commands cannot be sequenced or written
    pub(crate) fn activate_legacy_protocol(&mut self) -> anyhow::Result<()> {
        let legacy = self.legacy_deposits.values().cloned().collect();
        let cmds =
            activation_commands_for(&self.engine, &self.client_auth, self.operator, ProtocolVersion::V23, legacy);
        if cmds.is_empty() {
            return Ok(());
        }
        self.sequence_required("V23 historical fixture", cmds)
    }
}
