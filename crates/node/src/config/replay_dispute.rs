//! `[replay_dispute]`: the node's defence of its own checkpoints in the replay dispute game, through the checkpoint
//! endpoint from a relayer of its own.

use std::path::PathBuf;
use std::time::Duration;

use alloy::primitives::Address;
use anyhow::{Context, ensure};
use serde::Deserialize;

use crate::config::NodeConfig;

/// The node's replay dispute defence: it reads the `ReplayDispute` game's challenges through the custody quorum, opens
/// the reserved defence of each challenge of a checkpoint its key signed, and plays it from its log.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayDisputeSection {
    /// The `ReplayDispute` game on the custody chain.
    pub contract: Address,
    /// The relayer account the checkpoint endpoint signs moves for, which pays their gas: the reserved defence posts no
    /// bond. It must differ from every other sender's.
    pub relayer: Address,
    /// How often the node reads the game.
    #[serde(with = "humantime_serde", default = "default_poll_interval")]
    pub poll_interval: Duration,
    /// A file holding, in hex, the development key whose signature the stand-in step verifier takes for a proof. Only a
    /// development build takes it: until the zkVM guest and its verifier are deployed, a node proves nothing.
    #[serde(default)]
    pub stand_in_prover_key_file: Option<PathBuf>,
}

/// Five seconds: a move has 30 minutes, and a proof's session an hour.
fn default_poll_interval() -> Duration {
    Duration::from_secs(5)
}

impl NodeConfig {
    /// Refuses `[replay_dispute]` without the sections it reads and sends through, or with a relayer another sender
    /// uses, and a stand-in prover in a production build. `[availability]` publishes the commands the node's defences
    /// open with when a challenger asks for one; a defence whose command nobody publishes loses its game.
    /// Error cases:
    /// - `[replay_dispute]` is set without `[checkpoints]`, `[log_heads]` or `[availability]`, names the zero contract or
    ///   relayer, reuses another sender's account, sets a zero poll interval, or names a stand-in prover in a
    ///   production build
    pub(super) fn validate_replay_dispute(&self) -> anyhow::Result<()> {
        let Some(cfg) = &self.replay_dispute else { return Ok(()) };
        let checkpoints = self.checkpoints.as_ref().context("[replay_dispute] requires [checkpoints]")?;
        let log_heads =
            self.log_heads.as_ref().context("[replay_dispute] requires [log_heads], whose read agrees the block")?;
        let availability = self
            .availability
            .as_ref()
            .context("[replay_dispute] requires [availability], which publishes the commands its defences open with")?;
        ensure!(!cfg.contract.is_zero(), "replay_dispute.contract must be non-zero");
        ensure!(!cfg.relayer.is_zero(), "replay_dispute.relayer must be non-zero");
        let others = [
            Some(checkpoints.relayer),
            Some(log_heads.relayer),
            self.seed_relay.as_ref().map(|seed| seed.relayer),
            self.liveness.as_ref().map(|liveness| liveness.caller),
            Some(availability.relayer),
        ];
        ensure!(
            !others.contains(&Some(cfg.relayer)),
            "replay_dispute.relayer must differ from the checkpoint, log-head, seed and availability relayers and the \
             liveness caller"
        );
        ensure!(!cfg.poll_interval.is_zero(), "replay_dispute.poll_interval must be non-zero");
        ensure!(
            cfg!(not(feature = "production")) || cfg.stand_in_prover_key_file.is_none(),
            "replay_dispute.stand_in_prover_key_file is for development: a production build proves no step until the \
             release's prover runs"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::config::NodeConfig;
    use crate::test_support::ANVIL_CONFIG;

    /// The availability section the tests append.
    const AVAILABILITY: &str = "[availability]\ncontract = '0x4444444444444444444444444444444444444444'\n\
                                relayer = '0x5555555555555555555555555555555555555555'\n";

    /// The Anvil config with `[checkpoints]`, `[log_heads]`, `[availability]` and `[replay_dispute]` sections appended.
    fn with(dispute: &str) -> anyhow::Result<NodeConfig> {
        with_availability(AVAILABILITY, dispute)
    }

    fn with_availability(availability: &str, dispute: &str) -> anyhow::Result<NodeConfig> {
        let base = std::fs::read_to_string(Path::new(ANVIL_CONFIG)).unwrap();
        let text = format!(
            "{base}\n[checkpoints]\nrpc_url = 'http://127.0.0.1:8547'\n\
             relayer = '0x1111111111111111111111111111111111111111'\nretry_interval = '5s'\nrpc_timeout = '5s'\n\
             [log_heads]\ncontract = '0x2222222222222222222222222222222222222222'\n\
             relayer = '0x3333333333333333333333333333333333333333'\n{availability}{dispute}"
        );
        let cfg: NodeConfig = toml::from_str(&text)?;
        cfg.validate_replay_dispute()?;
        Ok(cfg)
    }

    #[test]
    fn the_section_needs_its_own_relayer_and_a_poll() {
        let cfg = with(
            "[replay_dispute]\ncontract = '0x6666666666666666666666666666666666666666'\n\
             relayer = '0x7777777777777777777777777777777777777777'",
        )
        .unwrap();
        assert_eq!(cfg.replay_dispute.unwrap().poll_interval, std::time::Duration::from_secs(5));
        for relayer in [
            "0x1111111111111111111111111111111111111111",
            "0x3333333333333333333333333333333333333333",
            "0x5555555555555555555555555555555555555555",
        ] {
            let err = with(&format!(
                "[replay_dispute]\ncontract = '0x6666666666666666666666666666666666666666'\nrelayer = '{relayer}'"
            ))
            .unwrap_err();
            assert!(err.to_string().contains("must differ"), "{err:#}");
        }
        let err = with(
            "[replay_dispute]\ncontract = '0x6666666666666666666666666666666666666666'\n\
             relayer = '0x7777777777777777777777777777777777777777'\npoll_interval = '0s'",
        )
        .unwrap_err();
        assert!(err.to_string().contains("poll_interval"), "{err:#}");
    }

    #[test]
    fn the_section_needs_availability_to_publish_its_commands() {
        let section = "[replay_dispute]\ncontract = '0x6666666666666666666666666666666666666666'\n\
                       relayer = '0x7777777777777777777777777777777777777777'";
        let err = with_availability("", section).unwrap_err();
        assert!(err.to_string().contains("requires [availability]"), "{err:#}");
        with_availability(AVAILABILITY, section).unwrap();
    }
}
