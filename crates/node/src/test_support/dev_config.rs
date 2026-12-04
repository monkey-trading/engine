//! The committed dev config, as tests read it.

use std::path::Path;

use super::DEV_CONFIG;
use crate::config::NodeConfig;

/// The committed dev config without the margin discounts its tier table names as fixtures: a test of an earlier
/// protocol version takes the table as it stood before them.
pub fn dev_config() -> NodeConfig {
    let mut cfg = dev_config_with_fixtures();
    cfg.genesis.params.volume_tiers.iter_mut().for_each(|tier| tier.margin_discount_bps = 0);
    cfg
}

/// The committed dev config as it is, with the margin discounts of its tier table (`V106`).
pub fn dev_config_with_fixtures() -> NodeConfig {
    NodeConfig::load(Path::new(DEV_CONFIG)).expect("dev config loads")
}
