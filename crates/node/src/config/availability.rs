//! This module holds `[availability]`, the node's answers to availability challenges. The node publishes a challenged
//! range through the checkpoint endpoint from a relayer of its own. It answers at once while it serves, and from its
//! copy of the log once a third of the deadline has passed while it follows.

use std::time::Duration;

use alloy::primitives::Address;
use anyhow::{Context, ensure};
use serde::Deserialize;

use crate::config::NodeConfig;

/// The node's availability answers. The node reads the `Availability` contract's open challenges through the custody
/// quorum. It publishes the range of each one against a checkpoint that its log, or its copy of the log, holds.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AvailabilitySection {
    /// The `Availability` contract on the custody chain.
    pub contract: Address,
    /// The relayer account the checkpoint endpoint signs publications for. It must differ from the checkpoint,
    /// log-head and seed relayers and from the liveness caller.
    pub relayer: Address,
    /// How often the node reads the open challenges.
    #[serde(with = "humantime_serde", default = "default_poll_interval")]
    pub poll_interval: Duration,
}

/// Five seconds: a range's publication takes about a minute, against a deadline of hours.
fn default_poll_interval() -> Duration {
    Duration::from_secs(5)
}

impl NodeConfig {
    /// Refuses `[availability]` without the sections it reads and sends through, or with a relayer another sender uses.
    /// Error cases:
    /// - `[availability]` is set without `[checkpoints]` or `[log_heads]`, names the zero contract or relayer, reuses
    ///   another sender's account, or sets a zero poll interval
    pub(super) fn validate_availability(&self) -> anyhow::Result<()> {
        let Some(cfg) = &self.availability else { return Ok(()) };
        let checkpoints = self.checkpoints.as_ref().context("[availability] requires [checkpoints]")?;
        let log_heads =
            self.log_heads.as_ref().context("[availability] requires [log_heads], whose read agrees the block")?;
        ensure!(!cfg.contract.is_zero(), "availability.contract must be non-zero");
        ensure!(!cfg.relayer.is_zero(), "availability.relayer must be non-zero");
        let others = [
            Some(checkpoints.relayer),
            Some(log_heads.relayer),
            self.seed_relay.as_ref().map(|seed| seed.relayer),
            self.liveness.as_ref().map(|liveness| liveness.caller),
        ];
        ensure!(
            !others.contains(&Some(cfg.relayer)),
            "availability.relayer must differ from the checkpoint, log-head and seed relayers and the liveness caller"
        );
        ensure!(!cfg.poll_interval.is_zero(), "availability.poll_interval must be non-zero");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::config::NodeConfig;
    use crate::test_support::ANVIL_CONFIG;

    /// The Anvil config with `[checkpoints]`, `[log_heads]` and `[availability]` sections appended.
    fn with(availability: &str) -> anyhow::Result<NodeConfig> {
        let base = std::fs::read_to_string(Path::new(ANVIL_CONFIG)).unwrap();
        let text = format!(
            "{base}\n[checkpoints]\nrpc_url = 'http://127.0.0.1:8547'\n\
             relayer = '0x1111111111111111111111111111111111111111'\nretry_interval = '5s'\nrpc_timeout = '5s'\n\
             [log_heads]\ncontract = '0x2222222222222222222222222222222222222222'\n\
             relayer = '0x3333333333333333333333333333333333333333'\n{availability}"
        );
        let cfg: NodeConfig = toml::from_str(&text)?;
        cfg.validate_availability()?;
        Ok(cfg)
    }

    #[test]
    fn the_section_needs_its_own_relayer_and_a_poll() {
        let cfg = with(
            "[availability]\ncontract = '0x4444444444444444444444444444444444444444'\n\
             relayer = '0x5555555555555555555555555555555555555555'",
        )
        .unwrap();
        assert_eq!(cfg.availability.unwrap().poll_interval, std::time::Duration::from_secs(5));
        for relayer in ["0x1111111111111111111111111111111111111111", "0x3333333333333333333333333333333333333333"] {
            let err = with(&format!(
                "[availability]\ncontract = '0x4444444444444444444444444444444444444444'\nrelayer = '{relayer}'"
            ))
            .unwrap_err();
            assert!(err.to_string().contains("must differ"), "{err:#}");
        }
        let err = with(
            "[availability]\ncontract = '0x4444444444444444444444444444444444444444'\n\
             relayer = '0x5555555555555555555555555555555555555555'\npoll_interval = '0s'",
        )
        .unwrap_err();
        assert!(err.to_string().contains("poll_interval"), "{err:#}");
    }
}
