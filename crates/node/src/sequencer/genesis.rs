//! Genesis: the `[genesis]` config as the commands that open a log, with a carried genesis's parts from its
//! carry file, the check that the engine accepts every one of them before any is written, and how far a
//! replayed log got through them.
//!
//! Genesis is all or nothing. Recovery refuses a log that started genesis without closing it. It also refuses a log
//! whose genesis no config loaded today can give, and one whose genesis is not the config's. Genesis closes at the
//! checkpoint after its house capital credit, or at the `pq` seal over the credit that the sequencer writes before any
//! other command.
//!
//! That seal is the genesis end. A promoted member goes on from it after a strike that left the vault no checkpoint
//! (`node::member::promoted`), once it has checked the commands up to it against its config
//! (`check_genesis_prefix`).

use anyhow::{Context, bail};
use engine_core::Engine;
use engine_core::auth::{ClientAuth, Operator};
use engine_core::carry::CarryPart;
use engine_core::close_spread::CloseSpreadCeiling;
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::event::Event;
use engine_core::market::MarketSpec;
use engine_core::params::NotionalWeighting;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Millis;
use serde::{Deserialize, Serialize};

use crate::config::Genesis;
use crate::sequencer::required::activation_commands;

/// The custody reference genesis credits house capital under, as its last command.
pub(crate) const GENESIS_REF: &str = "genesis";
/// What an operator does about a log whose genesis did not apply in full, when nothing follows it.
const FRESH_LOG: &str = "with the node stopped, remove node.log_dir and history.dir to start a fresh log";
/// What an operator does when commands follow such a genesis: they may hold client funds.
const KEEP_LOG: &str = "commands follow genesis in the log, so keep it for an operator to examine";
/// How an operator replaces a log no config can resume when commands follow its genesis.
const MOVE_LOG: &str = "commands follow genesis in the log, so with the node stopped, move node.log_dir and \
                        history.dir aside for an operator to examine, and start a fresh log";

/// How far a replayed log got through genesis. Genesis starts at the first command `genesis_commands`
/// gives and ends with its house capital credit. It closes at the next checkpoint, or at a `pq` seal over the credit
/// that comes before any later command (`sealed`). It applies in full when it closes as one run the engine accepted
/// throughout.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GenesisProgress {
    started: Option<u64>,
    credited: bool,
    closed: bool,
    /// The first command from the start of genesis to its credit that the engine rejected, with its
    /// reason.
    rejected: Option<(u64, String)>,
    /// The seq of a second `SetParams` before the credit: genesis run again before its first run
    /// finished.
    restarted: Option<u64>,
    /// Whether any command follows the credit.
    followed: bool,
    /// The commands from the start of genesis to its credit, in order.
    commands: Vec<Command>,
    /// The toxicity notional weighting the node carried, after genesis, into parameters set before
    /// `V11` without one (see `Sequencer::carry_toxicity_notional`).
    carried: Option<NotionalWeighting>,
    /// The seq of a carried genesis's `Begin`, while the carry it began has not ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    carrying: Option<u64>,
}

impl GenesisProgress {
    /// Takes the next replayed command and the events it produced.
    pub(super) fn command(&mut self, sequenced: &Sequenced, events: &[Event]) {
        let cmd = &sequenced.cmd;
        if self.credited {
            self.followed = true;
            if let Command::Admin(AdminCommand::SetToxicityNotional(weighting)) = cmd {
                self.carried.get_or_insert(*weighting);
            }
            return;
        }
        if self.started.is_none() && !is_genesis_command(cmd) {
            return;
        }
        if self.started.is_some() && matches!(cmd, Command::Admin(AdminCommand::SetParams(_))) {
            self.restarted.get_or_insert(sequenced.seq);
        }
        self.started.get_or_insert(sequenced.seq);
        self.commands.push(cmd.clone());
        match rejection(events) {
            Some(reason) => {
                self.rejected.get_or_insert_with(|| (sequenced.seq, reason.to_owned()));
            }
            None => self.credited = is_genesis_credit(cmd),
        }
        if matches!(cmd, Command::Admin(AdminCommand::CarryState(CarryPart::Begin { .. })))
            && rejection(events).is_none()
        {
            self.carrying = Some(sequenced.seq);
        }
        if events.iter().any(|event| matches!(event, Event::StateCarried(_))) {
            self.carrying = None;
        }
    }

    /// Takes the next checkpoint.
    pub(super) fn checkpoint(&mut self) {
        self.closed |= self.credited;
    }

    /// Takes a `pq` seal over the command at `seq`. A seal over the house capital credit closes genesis when no
    /// command has followed the credit yet. The sequencer writes such a seal as soon as genesis ends, because the
    /// checkpoint after the credit may wait for the input counters (`checkpoints::inputs`). A seal over an earlier
    /// command, or one that later commands separate from the credit, closes nothing.
    pub(super) fn sealed(&mut self, seq: u64) {
        self.closed |= !self.followed && self.credit_seq() == Some(seq);
    }

    /// Returns the seq of the house capital credit that ended genesis, or `None` before the credit. The commands from
    /// the start of genesis to the credit have consecutive seqs, so the credit's seq is the start's plus their count
    /// less one.
    pub(crate) fn credit_seq(&self) -> Option<u64> {
        let count = u64::try_from(self.commands.len()).ok()?;
        self.started.filter(|_| self.credited)?.checked_add(count)?.checked_sub(1)
    }

    /// Refuses a log whose genesis started but did not apply in full. The error says to start a fresh
    /// log only when no command follows genesis.
    /// Error cases:
    /// - the engine rejected a command from the start of genesis to its house capital credit
    /// - genesis ran again before its first run reached the credit
    /// - a carry genesis began had not ended at its credit
    /// - genesis started, but the log ends before the checkpoint after its house capital credit, and no seal over the
    ///   credit closed it
    pub fn ensure_closed(&self) -> anyhow::Result<()> {
        let flaw = if let Some((seq, reason)) = &self.rejected {
            format!("genesis did not apply in full: the engine rejected seq {seq} ({reason})")
        } else if let Some(seq) = self.restarted {
            format!("genesis did not apply in full: it ran again from seq {seq} before its first run finished")
        } else if let Some(seq) = self.carrying.filter(|_| self.credited) {
            format!("genesis did not apply in full: the carry it began at seq {seq} did not end")
        } else if let (Some(seq), false) = (self.started, self.closed) {
            format!(
                "genesis started at seq {seq} but reached neither the checkpoint after its house capital credit nor a \
                 seal over the credit"
            )
        } else {
            return Ok(());
        };
        bail!("{flaw}; {}", if self.followed { KEEP_LOG } else { FRESH_LOG })
    }

    /// Refuses a log whose genesis is not `genesis`, the commands the config's genesis sequences, so
    /// the config hash the node attests names the genesis its engine runs under. The log's genesis is
    /// compared in the form a config gives it under the latest protocol (see `restated`): parameters
    /// set before `V11` take the config's toxicity notional weighting, or, once the node has carried
    /// one into the log, that one, and a log from before `V40` takes `ceilings`, the config's
    /// close-spread ceilings, a listing made before `V122` takes the sources `genesis` names for its market, a carried
    /// genesis leaves out its parts, and a genesis that started no senior notes, as one before `V95` did not, matches
    /// a config that names their terms, which a vote then sets on the log. A
    /// genesis that form leaves one config load refuses, under rules newer than the log, is refused first: no config
    /// can name it, so the log needs replacing.
    /// Error cases:
    /// - genesis started, and config load under `client_auth` and `operator` would refuse it (see
    ///   `check_genesis`)
    /// - genesis started, and its commands differ from `genesis`
    pub fn ensure_matches(
        &self,
        genesis: &[Command],
        ceilings: &[CloseSpreadCeiling],
        client_auth: &ClientAuth,
        operator: Operator,
    ) -> anyhow::Result<()> {
        if self.started.is_none() {
            return Ok(());
        }
        let config_weighting = match genesis.first() {
            Some(Command::Admin(AdminCommand::SetParams(config))) => config.toxicity.notional,
            _ => None,
        };
        // A carried genesis's parts come from the carry file, not the config, under the rules the log ran them under,
        // which a later version may refuse (`V93` refuses stakes): the in-log checks prove them, and the node compares
        // their source with the config's (`carry::check_recovered`).
        let restated = self.restated(self.carried.or(config_weighting), ceilings, genesis);
        let ran: Vec<Command> = restated.into_iter().filter(|cmd| !is_carry_part(cmd)).collect();
        if let Err(refused) = check_genesis_commands(client_auth, operator, ran.clone()) {
            let replace = if self.followed { MOVE_LOG } else { FRESH_LOG };
            bail!(
                "no current config can name this log's genesis: config load under protocol {:?} refuses it \
                 ({refused:#}), so the node cannot attest the genesis it runs under; a fresh log is needed: \
                 {replace}",
                ProtocolVersion::LATEST
            );
        }
        // Configs sequence the ceiling install at genesis; a log that predates it ran the same
        // genesis without that command and takes its ceilings at the `V40` upgrade instead (see
        // `Sequencer::activate_protocol`).
        let without_install: Vec<_> = genesis
            .iter()
            .filter(|cmd| !matches!(cmd, Command::Admin(AdminCommand::SetCloseSpreadCeilings { .. })))
            .cloned()
            .collect();
        // A genesis that started no notes, as one before `V95` did not, leaves their terms to a passed vote.
        let without_notes: Vec<_> =
            genesis.iter().filter(|cmd| !matches!(cmd, Command::Admin(AdminCommand::InitNotes(_)))).cloned().collect();
        let without_either: Vec<_> = without_install
            .iter()
            .filter(|cmd| !matches!(cmd, Command::Admin(AdminCommand::InitNotes(_))))
            .cloned()
            .collect();
        let forms: [&[Command]; 4] = [genesis, &without_install, &without_notes, &without_either];
        // A genesis that listed no knock-out markets, as one before `V103` did not, leaves them to a passed vote.
        if forms.iter().any(|form| *form == ran.as_slice() || strip_knock_outs(form) == ran) {
            return Ok(());
        }
        let index = ran.iter().zip(genesis).take_while(|(got, want)| got == want).count();
        bail!(
            "the log's genesis differs from the config's [genesis] at command {index}; start the node under \
             the [genesis] the log was started with"
        )
    }

    /// The genesis the log ran, as the config of a node that resumes the log gives it (see
    /// `restated`), with `weighting` the one the node carries into the log and `ceilings` its
    /// close-spread ceilings; a listing made before `V122` names no sources.
    #[cfg(test)]
    pub(crate) fn as_config(
        &self,
        weighting: Option<NotionalWeighting>,
        ceilings: &[CloseSpreadCeiling],
    ) -> Vec<Command> {
        self.restated(weighting, ceilings, &[])
    }

    /// Whether the genesis window sequenced the ceiling install, or a log that predates ceilings
    /// took its registry at the `V40` upgrade instead (see `Sequencer::activate_protocol`).
    pub(crate) fn has_ceiling_install(&self) -> bool {
        self.commands.iter().any(|cmd| matches!(cmd, Command::Admin(AdminCommand::SetCloseSpreadCeilings { .. })))
    }

    /// The genesis the log ran, in the form a config gives it under the latest protocol: parameters
    /// set before `V11` without a toxicity notional weighting take `weighting`, absolute
    /// divergence triggers set before `V13`, which a config can no longer give, become shares of the
    /// widest divergence bound among the genesis markets, spread bands and size multipliers set
    /// before `V52` take the tenths of a bp, class floors and 1x floor `V52` converts them to, and
    /// parameters and listings set before `V54` take the form its activation gives them
    /// (`ProtocolParams::convert_to_score` and `MarketSpec::convert_to_floored`), parameters set
    /// before `V59` the launch volume tier table (`ProtocolParams::convert_to_tiered`), and listings
    /// made before `V79` the minimum level distance its activation gives them, their close-spread
    /// ceiling: the genesis's own, or for a log from before `V40`, which installs none, the one in
    /// `ceilings` that the `V40` upgrade carries, and listings made before `V122`, which name no sources, those
    /// `config`, the config's genesis, names for their markets.
    fn restated(
        &self,
        weighting: Option<NotionalWeighting>,
        ceilings: &[CloseSpreadCeiling],
        config: &[Command],
    ) -> Vec<Command> {
        let mut genesis = self.commands.clone();
        let installed = genesis.iter().find_map(|cmd| match cmd {
            Command::Admin(AdminCommand::SetCloseSpreadCeilings { ceilings }) => Some(ceilings.clone()),
            _ => None,
        });
        let ceilings = installed.unwrap_or_else(|| ceilings.to_vec());
        let ceiling_of = |market| ceilings.iter().find(|c| c.market == market).map(|c| c.max_close_spread_bps);
        let sources_of = |market| {
            config.iter().find_map(|cmd| match cmd {
                Command::Admin(AdminCommand::UpsertMarket(spec)) if spec.id == market => Some(spec.sources.clone()),
                _ => None,
            })
        };
        let mut widest = None;
        for cmd in &mut genesis {
            match cmd {
                Command::Admin(AdminCommand::UpsertMarket(spec)) => {
                    widest = widest.max(Some(spec.price_rules.max_divergence_bps));
                    spec.convert_spread_tiers();
                    spec.convert_to_floored();
                    spec.min_level_distance_bps = spec.min_level_distance_bps.or_else(|| ceiling_of(spec.id));
                    if spec.sources.is_empty() {
                        spec.sources = sources_of(spec.id).unwrap_or_default();
                    }
                }
                Command::Admin(AdminCommand::SetParams(params)) => params.raise_size_multipliers(),
                _ => {}
            }
        }
        if let Some(Command::Admin(AdminCommand::SetParams(params))) = genesis.first_mut() {
            params.toxicity.notional = params.toxicity.notional.or(weighting);
            params.share_divergence_triggers(widest.unwrap_or(0));
            params.convert_to_score();
            params.convert_to_tiered();
        }
        genesis
    }
}

/// The commands that sequence `genesis` into a log, in order. The last is the house capital credit
/// under `GENESIS_REF`, a zero one included, which marks genesis done.
pub fn genesis_commands(genesis: &Genesis) -> Vec<Command> {
    carried_genesis_commands(genesis, &[])
}

/// `genesis_commands` carrying `carry`'s parts right after staking is initialised (`[genesis.carry]`).
pub fn carried_genesis_commands(genesis: &Genesis, carry: &[CarryPart]) -> Vec<Command> {
    let mut cmds = vec![Command::Admin(AdminCommand::SetParams(genesis.params.clone()))];
    cmds.extend(genesis.benchmarks.iter().map(|b| {
        Command::Admin(AdminCommand::SetBenchmarkRate { benchmark: b.name.clone(), annual_bps: b.annual_bps })
    }));
    cmds.extend(genesis.markets.iter().map(|m| Command::Admin(AdminCommand::UpsertMarket(m.clone()))));
    if let Some(staking) = &genesis.staking {
        cmds.push(Command::Admin(AdminCommand::InitStaking(*staking)));
    }
    cmds.extend(carry.iter().map(|part| Command::Admin(AdminCommand::CarryState(part.clone()))));
    if let Some(terms) = &genesis.notes {
        cmds.push(Command::Admin(AdminCommand::InitNotes(terms.clone())));
    }
    // Always, so a log with no markets still installs the registry: from `V40` a listing needs an
    // adopted ceiling, and a log that never installs one would list uncapped markets.
    cmds.push(Command::Admin(AdminCommand::SetCloseSpreadCeilings { ceilings: genesis.close_spread_ceilings.clone() }));
    cmds.push(Command::HouseCapital { amount: genesis.house_capital, chain_ref: GENESIS_REF.into() });
    cmds
}

/// Whether `cmd` is one of the kinds `genesis_commands` gives.
fn is_genesis_command(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::Admin(
            AdminCommand::SetParams(_)
                | AdminCommand::SetBenchmarkRate { .. }
                | AdminCommand::UpsertMarket(_)
                | AdminCommand::InitStaking(_)
                | AdminCommand::SetCloseSpreadCeilings { .. }
                | AdminCommand::CarryState(_)
                | AdminCommand::InitNotes(_)
        )
    ) || is_genesis_credit(cmd)
}

/// Returns whether `cmd` is a command that a node's start sequences on a fresh log up to the end of its genesis. These
/// are the node's own unsigned activation and records, and the genesis's own commands. An activation that carries
/// legacy deposits is not one, because a fresh log has none to carry.
///
/// Recovery holds the recorded client auth, access policy and contracts to the config. A promoted member's recovery
/// holds the recorded operator only to the config's chain and vault, because the member's config names its own admin
/// key, not the launch operator's.
pub(crate) fn is_setup_command(cmd: &Command) -> bool {
    match cmd {
        Command::Admin(AdminCommand::ActivateCustodyFinality { legacy_deposits, .. }) => legacy_deposits.is_empty(),
        Command::Admin(
            AdminCommand::SetClientAuth(_)
            | AdminCommand::SetOperator(_)
            | AdminCommand::ActivateProtocol { .. }
            | AdminCommand::SetAccessPolicy(_)
            | AdminCommand::SetToxicityNotional(_)
            | AdminCommand::RequireDepositReceipts
            | AdminCommand::SetGovernance(_)
            | AdminCommand::SetFaultProof(_)
            | AdminCommand::SetSubAccountFactory(_),
        ) => true,
        cmd => is_genesis_command(cmd),
    }
}

/// Checks a log's commands up to the end of its genesis against a fresh log's. The commands come as `commands`, each
/// with its seq and without the carried parts. The fresh log is the one that a node's start sequences under a config
/// with `genesis` and `operator`. A promoted member checks a copy this way before it goes on from the copy's genesis end
/// (`node::member::promoted`).
///
/// Recovery accepts older forms of a genesis, which a log written under earlier rules holds. A copy that goes on from
/// its genesis end must hold this release's form, at the version that `operator` activates (`latest_for`).
/// Error cases:
/// - a command is not one a start sequences before its genesis ends (`is_setup_command`)
/// - the highest version any activation reaches is not the one `operator` activates
/// - the genesis's commands differ from `genesis`'s, in the form a fresh log sequences them at that version
pub(crate) fn check_genesis_prefix(
    commands: &[(u64, Command)],
    genesis: &Genesis,
    operator: Operator,
) -> anyhow::Result<()> {
    if let Some((seq, _)) = commands.iter().find(|(_, cmd)| !is_setup_command(cmd)) {
        bail!("the command at seq {seq} is not one a start sequences before its genesis ends");
    }
    let cmds: Vec<Command> = commands.iter().map(|(_, cmd)| cmd.clone()).collect();
    let version = activated_version(&cmds);
    let latest = crate::sequencer::required::latest_for(operator);
    if version != latest {
        bail!("the copy's genesis runs protocol {version:?}, but this release activates {latest:?} on a fresh log");
    }
    let expected = listed_under(version, genesis_commands(genesis));
    let ran: Vec<&(u64, Command)> = commands.iter().skip_while(|(_, cmd)| !is_genesis_command(cmd)).collect();
    if let Some((seq, _)) = ran.iter().zip(&expected).find(|((_, got), want)| got != *want).map(|(ran, _)| ran) {
        bail!("the copy's genesis differs from the config's [genesis] at seq {seq}");
    }
    if ran.len() != expected.len() {
        let count = ran.len();
        bail!("the copy's genesis holds {count} commands, but the config's [genesis] sequences {}", expected.len());
    }
    Ok(())
}

/// Whether `cmd` is a part of a carried genesis.
pub(crate) fn is_carry_part(cmd: &Command) -> bool {
    matches!(cmd, Command::Admin(AdminCommand::CarryState(_)))
}

/// Whether `cmd` is the house capital credit that ends genesis.
pub(crate) fn is_genesis_credit(cmd: &Command) -> bool {
    matches!(cmd, Command::HouseCapital { chain_ref, .. } if chain_ref == GENESIS_REF)
}

/// Applies protocol activation under `client_auth`, then `genesis`, to an empty engine, as a fresh
/// log sequences them. Genesis runs only on a log that holds no more than protocol activation, so
/// this engine accepts exactly the commands the log's engine would.
/// Error cases:
/// - the engine rejects a command; the error names the genesis entry it comes from
pub(crate) fn check_genesis(client_auth: &ClientAuth, operator: Operator, genesis: &Genesis) -> anyhow::Result<()> {
    check_genesis_commands(client_auth, operator, genesis_commands(genesis)).map(drop)
}

/// As `check_genesis`, for the commands a genesis sequences, returning the engine they leave.
/// Error cases:
/// - the engine rejects a command; the error names the genesis entry it comes from
pub(crate) fn check_genesis_commands(
    client_auth: &ClientAuth,
    operator: Operator,
    genesis: Vec<Command>,
) -> anyhow::Result<Engine> {
    check_genesis_commands_at(client_auth, operator, genesis, 0)
}

/// `check_genesis_commands_at` for a genesis that may carry another log's state: when `genesis` holds carry parts,
/// they must also finish the carry, as every part applying is not enough.
/// Error cases:
/// - see `check_genesis_commands`
/// - carry parts that apply but leave the carry unfinished
pub(crate) fn check_carried_genesis_at(
    client_auth: &ClientAuth,
    operator: Operator,
    genesis: Vec<Command>,
    ts: Millis,
) -> anyhow::Result<Engine> {
    let carries = genesis.iter().any(is_carry_part);
    let engine = check_genesis_commands_at(client_auth, operator, genesis, ts)?;
    if carries && (engine.carry_progress().is_some() || engine.carried_from().is_none()) {
        bail!("genesis.carry: its parts begin carrying another log's state and do not finish");
    }
    Ok(engine)
}

/// `check_genesis_commands`, each command stamped `ts`, as a genesis sequenced then would be.
/// Error cases:
/// - see `check_genesis_commands`
pub(crate) fn check_genesis_commands_at(
    client_auth: &ClientAuth,
    operator: Operator,
    genesis: Vec<Command>,
    ts: Millis,
) -> anyhow::Result<Engine> {
    let mut engine = Engine::new();
    let activation = activation_commands(&engine, client_auth, operator, Vec::new());
    let version = activated_version(&activation);
    let cmds = activation.into_iter().chain(listed_under(version, genesis));
    for (seq, cmd) in (0..).zip(cmds) {
        let sequenced = Sequenced { seq, ts, cmd };
        let events = engine.apply(&sequenced).context("checking genesis")?;
        if let Some(reason) = rejection(&events) {
            bail!("{}: the engine rejects it: {reason}", config_entry(&sequenced.cmd));
        }
    }
    Ok(engine)
}

/// The commands a fresh node sequences for `genesis`, each stamped `ts`: the activations, then `genesis`.
#[cfg(test)]
pub(crate) fn sequenced_genesis(
    client_auth: &ClientAuth,
    operator: Operator,
    genesis: Vec<Command>,
    ts: Millis,
) -> Vec<Sequenced> {
    let cmds = activation_commands(&Engine::new(), client_auth, operator, Vec::new()).into_iter().chain(genesis);
    (0..).zip(cmds).map(|(seq, cmd)| Sequenced { seq, ts, cmd }).collect()
}

/// `genesis`, a genesis's commands, as a log at `version` takes them: before `V122`, which a node whose operator names
/// no ML-DSA-65 key stays below, a listing names no sources, so its market takes a quote from any source.
pub(crate) fn listed_under(version: ProtocolVersion, genesis: Vec<Command>) -> Vec<Command> {
    if version >= ProtocolVersion::V122 {
        return genesis;
    }
    let unsourced = |cmd| match cmd {
        Command::Admin(AdminCommand::UpsertMarket(spec)) => {
            Command::Admin(AdminCommand::UpsertMarket(MarketSpec { sources: Vec::new(), ..spec }))
        }
        cmd => cmd,
    };
    genesis.into_iter().map(unsourced).collect()
}

/// The version `activation` takes a new log to.
fn activated_version(activation: &[Command]) -> ProtocolVersion {
    let activates = |cmd: &Command| match cmd {
        Command::Admin(
            AdminCommand::ActivateProtocol { version } | AdminCommand::ActivateCustodyFinality { version, .. },
        ) => Some(*version),
        _ => None,
    };
    activation.iter().filter_map(activates).max().unwrap_or_default()
}

/// The reason the engine gave for rejecting an admin or house capital command, if it did, a refusal at the dispute's
/// horizon included.
pub(crate) fn rejection(events: &[Event]) -> Option<&str> {
    events.iter().find_map(|e| match e {
        Event::AdminRejected { reason } => Some(reason.as_str()),
        Event::TraceHorizonRefused { .. } => Some(HORIZON_REFUSAL),
        _ => None,
    })
}

/// The reason a command refused at the dispute's horizon gives (`Event::TraceHorizonRefused`).
pub(crate) const HORIZON_REFUSAL: &str = "refused at the dispute's horizon: its trace passes the units it may take";

/// The config entry a genesis command comes from, for an error that names it.
fn config_entry(cmd: &Command) -> String {
    match cmd {
        Command::Admin(AdminCommand::SetParams(_)) => "genesis.params".into(),
        Command::Admin(AdminCommand::SetBenchmarkRate { benchmark, .. }) => format!("genesis benchmark {benchmark}"),
        Command::Admin(AdminCommand::UpsertMarket(spec)) => format!("genesis market {}", spec.symbol),
        Command::Admin(AdminCommand::InitStaking(_)) => "genesis.staking".into(),
        Command::Admin(AdminCommand::SetCloseSpreadCeilings { .. }) => "genesis.close_spread_ceilings".into(),
        Command::Admin(AdminCommand::CarryState(_)) => "genesis.carry".into(),
        Command::Admin(AdminCommand::InitNotes(_)) => "genesis.notes".into(),
        Command::HouseCapital { .. } => "genesis.house_capital".into(),
        _ => "protocol activation".into(),
    }
}

/// `commands` without the knock-out markets they list and the close-spread ceilings of those markets.
fn strip_knock_outs(commands: &[Command]) -> Vec<Command> {
    let listed: Vec<_> = commands
        .iter()
        .filter_map(|cmd| match cmd {
            Command::Admin(AdminCommand::UpsertMarket(spec)) if spec.knock_out.is_some() => Some(spec.id),
            _ => None,
        })
        .collect();
    commands
        .iter()
        .filter(|cmd| !matches!(cmd, Command::Admin(AdminCommand::UpsertMarket(spec)) if listed.contains(&spec.id)))
        .map(|cmd| match cmd {
            Command::Admin(AdminCommand::SetCloseSpreadCeilings { ceilings }) => {
                let kept = ceilings.iter().filter(|ceiling| !listed.contains(&ceiling.market)).cloned().collect();
                Command::Admin(AdminCommand::SetCloseSpreadCeilings { ceilings: kept })
            }
            other => other.clone(),
        })
        .collect()
}
