//! `[replay_dispute]`: the node's defence of its own checkpoints in the replay dispute game, through the checkpoint
//! endpoint from a relayer of its own.

use std::path::PathBuf;
use std::time::Duration;

use alloy::primitives::Address;
use anyhow::{Context, ensure};
use serde::Deserialize;

use crate::config::{CloudCredentials, NodeConfig, ProverSection};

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
    /// The release's prover, which proves the last step of each game the node defends. A node with neither this prover
    /// nor the stand-in proves nothing. A game of such a node that reaches its proof is then decided by the
    /// challenger's proof. With no proof, the game ends inconclusive.
    #[serde(default)]
    pub prover: Option<ProverSection>,
    /// A file holding, in hex, the development key whose signature the stand-in step verifier accepts for a proof. Only
    /// a development build accepts it, and never beside `prover`.
    #[serde(default)]
    pub stand_in_prover_key_file: Option<PathBuf>,
}

/// Five seconds: a move has 30 minutes, and a proof's session an hour.
fn default_poll_interval() -> Duration {
    Duration::from_secs(5)
}

impl NodeConfig {
    /// Rejects a `[replay_dispute]` that lacks a section it reads or sends through. It also rejects a relayer that
    /// another sender uses. It rejects a stand-in prover in a production build, and a stand-in prover beside the
    /// release's prover. `[availability]` publishes the commands the node's defences open with when a challenger asks
    /// for one. A defence whose command nobody publishes loses its game.
    /// Error cases:
    /// - `[replay_dispute]` is set without `[checkpoints]`, `[log_heads]` or `[availability]`, names the zero contract or
    ///   relayer, reuses another sender's account, or sets a zero poll interval
    /// - it names a stand-in prover in a production build, or beside the release's prover
    /// - a production build is given a cloud prover whose key comes from a file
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
            "replay_dispute.stand_in_prover_key_file is for development: a production build proves with the release's \
             prover, [replay_dispute.prover]"
        );
        ensure!(
            cfg.prover.is_none() || cfg.stand_in_prover_key_file.is_none(),
            "replay_dispute sets both `prover` and `stand_in_prover_key_file`; a node proves with one"
        );
        check_prover_key(cfg.prover.as_ref(), cfg!(feature = "production"))
    }
}

/// Rejects, in a production build, a cloud prover whose key comes from a file. The host controls the trading server's
/// files, so a production build accepts the key only as a delivered secret.
/// Error cases:
/// - `production` is set, and `prover` is a cloud prover whose key comes from a file
fn check_prover_key(prover: Option<&ProverSection>, production: bool) -> anyhow::Result<()> {
    if let Some(ProverSection::Cloud(cloud)) = prover {
        ensure!(
            !production || matches!(cloud.credentials, CloudCredentials::Secret(_)),
            "replay_dispute.prover.credentials points to a file, which the host controls. A production build accepts \
             the cloud prover's key only as a delivered secret"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::check_prover_key;
    use crate::config::{NodeConfig, ProverSection};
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

    /// A production build rejects the stand-in prover and accepts the release's local prover; any build rejects both
    /// at once.
    #[test]
    fn a_production_build_refuses_the_stand_in_prover_and_takes_the_local_one() {
        let section = "[replay_dispute]\ncontract = '0x6666666666666666666666666666666666666666'\n\
                       relayer = '0x7777777777777777777777777777777777777777'\n";
        let stand_in = "stand_in_prover_key_file = '/tmp/prover.key'\n";
        let local = "[replay_dispute.prover]\nbackend = 'local'\nengine_guest = '/opt/engine-guest'\n\
                     guests = ['/opt/engine-guest.elf']\nwork_dir = '/var/lib/prover'\n";
        let cfg = with(&format!("{section}{local}")).unwrap();
        let prover = cfg.replay_dispute.unwrap().prover;
        assert!(matches!(prover, Some(ProverSection::Local(local)) if local.at_once.get() == 1), "the local prover");
        let refused = with(&format!("{section}{stand_in}"));
        assert_eq!(refused.is_err(), cfg!(feature = "production"), "the stand-in only in a development build");
        let both = with(&format!("{section}{stand_in}{local}")).unwrap_err();
        assert!(both.to_string().contains("stand_in_prover_key_file"), "{both:#}");
    }

    /// A cloud prover's section, whose key comes from `credentials`.
    fn cloud(credentials: &str) -> ProverSection {
        toml::from_str(&format!(
            "backend = 'cloud'\nproject = 'p'\nbucket = 'b'\ncredentials = {credentials}\nwork_dir = '/w'\n\
             instance_service_account = 'i@p.iam.gserviceaccount.com'\nname_prefix = 'trading-server'\n\
             [[images]]\nprogram = '0x9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a'\n\
             image = 'r/prover@sha256:aa'\n\
             [[placements]]\nzone = 'us-central1-a'\nmachine_type = 'c3-standard-88'\nhourly_usd = 4.6\n"
        ))
        .unwrap()
    }

    /// A production build rejects a cloud prover whose key comes from a file, and takes one whose key is a delivered
    /// secret. A development build takes both.
    #[test]
    fn a_production_build_takes_the_cloud_provers_key_only_as_a_delivered_secret() {
        let (file, secret) = (cloud("{ file = '/etc/prover.json' }"), cloud("{ secret = 'gcp_prover' }"));
        let refused = check_prover_key(Some(&file), true).unwrap_err();
        assert!(refused.to_string().contains("delivered secret"), "{refused:#}");
        check_prover_key(Some(&secret), true).unwrap();
        check_prover_key(Some(&file), false).unwrap();
        check_prover_key(None, true).unwrap();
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
