//! The committed dev config, as tests read it.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use engine_core::auth::ClientAuth;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;
use tokio::sync::watch;

use super::{CHECKPOINT_EVERY, DEV_CONFIG, SEGMENT_COMMANDS, TestSequencer};
use crate::clock::{Clock, SystemClock};
use crate::config::{Genesis, NodeConfig};
use crate::log::Manifest;
use crate::metrics::Metrics;
use crate::sequencer::{SequencerConfig, genesis_commands};

/// The committed dev config without the margin discounts its tier table names as fixtures, and without the binary
/// options it names: a test of an earlier protocol version takes the table as it stood before them, and a node on
/// binaries with no worker setting a volatility level pages `binary_vol_stale`, which a test that reads a node's
/// alerts does not want. A test of binary options takes `dev_config_with_binaries`.
pub fn dev_config() -> NodeConfig {
    let mut cfg = dev_config_without_discounts();
    cfg.genesis.params.binaries = None.into();
    cfg
}

/// `dev_config` with the fixture binary options (`[genesis.params.binaries]`) kept, for a test of them.
pub fn dev_config_with_binaries() -> NodeConfig {
    dev_config_without_discounts()
}

fn dev_config_without_discounts() -> NodeConfig {
    let mut cfg = dev_config_with_fixtures();
    cfg.genesis.params.volume_tiers.iter_mut().for_each(|tier| tier.margin_discount_bps = 0);
    cfg
}

/// The committed dev config as it is, with the margin discounts of its tier table (`V106`).
pub fn dev_config_with_fixtures() -> NodeConfig {
    NodeConfig::load(Path::new(DEV_CONFIG)).expect("dev config loads")
}

/// `sequencer_config` starting the log with `genesis`, as a test of one that differs from the dev config's names it.
pub fn sequencer_config_on<'a>(
    dir: &'a Path,
    manifest: watch::Sender<Manifest>,
    genesis: &crate::config::Genesis,
) -> SequencerConfig<'a> {
    let genesis_commands = crate::sequencer::genesis::genesis_commands(genesis);
    let close_spread_ceilings = genesis.close_spread_ceilings.clone();
    SequencerConfig { genesis: genesis_commands, close_spread_ceilings, ..sequencer_config(dir, manifest) }
}

/// The sequencer settings the harness runs with, publishing the manifest on `manifest`.
pub fn sequencer_config(dir: &Path, manifest: watch::Sender<Manifest>) -> SequencerConfig<'_> {
    SequencerConfig {
        access_policy: None,
        log_dir: dir,
        segment_commands: SEGMENT_COMMANDS,
        manifest,
        checkpoint_every: CHECKPOINT_EVERY,
        checkpoint_registry: None,
        checkpoint_stalled_after: Duration::from_secs(30 * 60),
        approval_registry: None,
        times_registry: None,
        checkpoint_parent: Default::default(),
        checkpoint_max_interval: None,
        // A fresh vault's first signer epoch.
        signer_epoch: 1,
        checkpoints: None,
        history_sealing: None,
        daily_snapshots: None,
        checkpoint_signing: None,
        registry_operator: None,
        promoted_operator: None,
        log_heads: None,
        turn_release: None,
        turn_sealing: None,
        sealed_keys: None,
        log_check: None,
        governance: None,
        fault_proof: None,
        sub_account_factory: None,
        vault_custody: false,
        governance_record: None,
        inputs: Default::default(),
        chain_id: 31337,
        vault: AccountId([0; 20]),
        clock: Arc::new(SystemClock),
        max_drift: Duration::from_secs(10),
        client_auth: ClientAuth::Unsigned,
        operator: dev_config().operator().expect("the dev operator parses"),
        metrics: Arc::new(Metrics::new()),
        genesis: genesis_commands(&dev_config().genesis),
        close_spread_ceilings: dev_config().genesis.close_spread_ceilings.clone(),
    }
}

impl TestSequencer {
    /// As `start_at` on the latest protocol, on a log whose genesis is `genesis`, the dev config's with a listing
    /// changed.
    pub fn start_listing(dir: &Path, stream_capacity: usize, clock: Arc<dyn Clock>, genesis: Genesis) -> Self {
        let commands = (genesis_commands(&genesis), genesis.close_spread_ceilings.clone());
        Self::booting(dir, stream_capacity, clock, commands, ProtocolVersion::LATEST, (None, |_| {}, genesis))
    }
}
