//! The sequencer's construction config.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use engine_core::auth::{ClientAuth, Operator};
use engine_core::command::Command;
use engine_core::types::AccountId;
use tokio::sync::{mpsc, watch};

use crate::clock::Clock;
use crate::log::Manifest;
use crate::metrics::Metrics;

pub struct SequencerConfig<'a> {
    pub log_dir: &'a Path,
    pub segment_commands: u64,
    /// Where the log writer publishes its manifest.
    pub manifest: watch::Sender<Manifest>,
    pub checkpoint_every: u64,
    pub chain_id: u64,
    pub vault: AccountId,
    /// The clocks commands are stamped and checked with.
    pub clock: Arc<dyn Clock>,
    /// The most a stamp may differ from trusted time.
    pub max_drift: Duration,
    /// The client auth the config gives, which a log that records one must match.
    pub client_auth: ClientAuth,
    pub access_policy: Option<engine_core::access::AccessPolicy>,
    /// The operator the config gives, which a log that records one must match.
    pub operator: Operator,
    /// Where the sequencer records its metrics.
    pub metrics: Arc<Metrics>,
    pub(crate) checkpoint_registry: Option<crate::checkpoints::Registry>,
    /// How long a checkpoint may stay held back, with none becoming final, before `checkpoint_backlog`.
    pub(crate) checkpoint_stalled_after: Duration,
    pub(crate) approval_registry: Option<crate::checkpoints::ApprovalRegistry>,
    /// The checkpoints whose times the sequencer asks the checkpoint worker to read.
    pub(crate) times_registry: Option<crate::checkpoints::TimesRegistry>,
    pub(crate) checkpoint_parent: crate::log::CheckpointParent,
    /// The most commands a checkpoint covers after its parent's that the vault's checkpoint store takes; `None` with no
    /// store, or one deployed before the cap.
    pub(crate) checkpoint_max_interval: Option<u64>,
    /// The vault signer epoch this key holds, as the checkpoint setup read it; zero with no vault.
    pub(crate) signer_epoch: u64,
    pub(crate) checkpoints: Option<mpsc::Sender<crate::checkpoints::Work>>,
    /// The commands the config's genesis sequences, which the genesis the log ran must match (see
    /// `GenesisProgress::ensure_matches`).
    pub genesis: Vec<Command>,
    /// The close-spread ceilings the config's genesis adopts, which an upgrade to `V40` carries
    /// into a legacy log before its activation (see `Sequencer::activate_protocol`).
    pub close_spread_ceilings: Vec<engine_core::close_spread::CloseSpreadCeiling>,
    pub(crate) history_sealing: Option<crate::snapshot::sealing::Endpoint>,
    /// Where the node publishes a daily snapshot at the first checkpoint of each UTC day
    /// (`[daily_snapshots]`); `None` publishes none.
    pub(crate) daily_snapshots: Option<std::path::PathBuf>,
    /// Told whether each checkpoint attempt signed (see `Gate::signing`).
    pub(crate) checkpoint_signing: Option<watch::Sender<bool>>,
    /// The registry's operator in effect, while rotation is off, at the finalized block the
    /// checkpoint setup read: recovery admits a config naming its key before the log has mirrored
    /// its installation, and no benchmark hold waits on the key it replaced.
    pub(crate) registry_operator: Option<crate::checkpoints::RegistryOperator>,
    /// The admin key of the candidate a promotion named, when it named this node's (#595): recovery
    /// admits a config naming it before the log has mirrored the promotion.
    pub(crate) promoted_operator: Option<engine_core::types::AccountId>,
    /// The on-chain head poster's publish end, when `[log_heads]` runs: the released-head watch
    /// and the rollback freeze latch the poster shares with the sequencer.
    pub(crate) log_heads: Option<crate::log_heads::Publisher>,
    /// This enclave's release, which takes each daily turn the log assigns the config's operator key
    /// with a `TurnTaken` before anything else in it; `None` where this node takes no turn.
    pub(crate) turn_release: Option<engine_core::eip712::B256>,
    /// With sealed keys, the generation each `TurnTaken` waits for them to be sealed in; `None` takes
    /// each turn as it applies.
    pub(crate) turn_sealing: Option<crate::sequencer::turns::TurnSealing>,
    /// The sealed keys' store, whose release and generation a v3 checkpoint binds while no turn names this node's
    /// assignment (`log::Assignment`), so every checkpoint names the release it was made under; `None` with no
    /// sealed keys, binding none.
    pub(crate) sealed_keys: Option<std::sync::Arc<crate::tee::sealing::KeyStore>>,
    /// With sealed keys under rotation, the log check's release, sealing and due checks; `None` keeps
    /// no verified head across a restart and asks for no check.
    pub(crate) log_check: Option<crate::sequencer::LogCheckSetup>,
    /// The vote contract and restriction lifetime the config names, which the node records once `V56`
    /// applies (see `Sequencer::activate_protocol`); a log that records others is refused.
    pub(crate) governance: Option<engine_core::governance::GovernanceConfig>,
    /// The fault proof contract and penalty the config names, which the node records once `V70` is in
    /// force (see `Sequencer::activate_protocol`); a log that records others is refused.
    pub(crate) fault_proof: Option<engine_core::operator_faults::FaultProofConfig>,
    /// The sub-account factory the config names, which the node records once `SUB_ACCOUNTS_FROM` is in force
    /// (see `Sequencer::activate_protocol`); a log that records another is refused.
    pub(crate) sub_account_factory: Option<engine_core::sub_accounts::SubAccountFactory>,
    /// Whether custody is the vault's. The node then records `RequireDepositReceipts` right before the activation that
    /// reads it (see `Sequencer::record_receipts_before`). A start rejects a log whose record does not match.
    pub(crate) vault_custody: bool,
    /// The schedule's governance record as last read through the custody quorum, at the start and by the
    /// custody watcher: the node records `governance` and `fault_proof` only while it names no others. `None`
    /// records them unchecked.
    pub(crate) governance_record: Option<tokio::sync::watch::Receiver<crate::custody::GovernanceRecord>>,
    /// What holds a checkpoint near the allowed lag of `[checkpoints] input_proof` (`checkpoints::inputs`).
    pub(crate) inputs: InputHold,
}

/// What the input hold reads beside the engine (`checkpoints::inputs`).
#[derive(Clone, Debug, Default)]
pub(crate) struct InputHold {
    /// Whether a checkpoint waits for the log's input counters, as every trading server's does, its custody watcher
    /// recording them; a sequencer with no watcher, as a test's, signs without them.
    pub(crate) awaited: bool,
    /// The allowed lag `[checkpoints] input_proof` names, past which a proof strikes a checkpoint that leaves an
    /// event out: a checkpoint near it is held. `None` holds none for it.
    pub(crate) lag: Option<Duration>,
    /// The block time the deposit watcher's scan has read through, which bounds the vault's unconsumed deposits.
    pub(crate) scanned: crate::custody::ScanTime,
    /// The contracts the input proof resolves each source to, which the deposit watcher reads with a lag.
    pub(crate) provable: crate::custody::ProvableSources,
}

impl InputHold {
    /// A trading server's hold, which awaits the counters, for `lag`, read beside the block time the deposit watcher
    /// publishes.
    pub(crate) fn new(lag: Option<Duration>) -> Self {
        InputHold { awaited: true, lag, ..Default::default() }
    }
}
