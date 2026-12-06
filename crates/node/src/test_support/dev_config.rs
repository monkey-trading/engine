//! The committed dev config, as tests read it.

use std::path::Path;

use tokio::sync::watch;

use super::DEV_CONFIG;
use crate::config::NodeConfig;
use crate::log::Manifest;
use crate::sequencer::SequencerConfig;

/// The committed dev config without the margin discounts its tier table names as fixtures, and without the binary
/// options it names: a test of an earlier protocol version takes the table as it stood before them, and a node on
/// binaries with no worker setting a volatility level pages `binary_vol_stale`, which a test that reads a node's
/// alerts does not want. A test of binary options takes `dev_config_with_binaries`.
pub fn dev_config() -> NodeConfig {
    let mut cfg = dev_config_without_discounts();
    cfg.genesis.params.binaries = None;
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
    SequencerConfig { genesis: genesis_commands, close_spread_ceilings, ..super::sequencer_config(dir, manifest) }
}
