//! `[price_vote]`: the node's watch on price challenges of its own checkpoints, which MONKEY stakers settle by a vote.

use std::time::Duration;

use alloy::primitives::Address;
use anyhow::{Context, ensure};
use serde::Deserialize;

use crate::config::NodeConfig;

/// The node's watch on price challenges: it reads the `PriceVote` contract's open challenges through the custody quorum
/// and raises Warning `price_challenged` while one holds a checkpoint.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceVoteSection {
    /// The `PriceVote` contract on the custody chain.
    pub contract: Address,
    /// How often the node reads the open challenges.
    #[serde(with = "humantime_serde", default = "default_poll_interval")]
    pub poll_interval: Duration,
}

/// Thirty seconds: a vote takes a day.
fn default_poll_interval() -> Duration {
    Duration::from_secs(30)
}

impl NodeConfig {
    /// Refuses `[price_vote]` without the sections it reads through.
    /// Error cases:
    /// - `[price_vote]` is set without `[checkpoints]` or `[log_heads]`, names the zero contract, or sets a zero poll
    ///   interval
    pub(super) fn validate_price_vote(&self) -> anyhow::Result<()> {
        let Some(cfg) = &self.price_vote else { return Ok(()) };
        self.checkpoints.as_ref().context("[price_vote] requires [checkpoints]")?;
        self.log_heads.as_ref().context("[price_vote] requires [log_heads], whose read agrees the block")?;
        ensure!(!cfg.contract.is_zero(), "price_vote.contract must be non-zero");
        ensure!(!cfg.poll_interval.is_zero(), "price_vote.poll_interval must be non-zero");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::config::NodeConfig;
    use crate::test_support::ANVIL_CONFIG;

    const CHECKPOINTS: &str = "[checkpoints]\nrpc_url = 'http://127.0.0.1:8547'\n\
         relayer = '0x1111111111111111111111111111111111111111'\nretry_interval = '5s'\nrpc_timeout = '5s'\n";
    const LOG_HEADS: &str = "[log_heads]\ncontract = '0x2222222222222222222222222222222222222222'\n\
         relayer = '0x3333333333333333333333333333333333333333'\n";

    /// The Anvil config with `sections` appended, validated.
    fn with(sections: &str) -> anyhow::Result<NodeConfig> {
        let base = std::fs::read_to_string(Path::new(ANVIL_CONFIG)).unwrap();
        let cfg: NodeConfig = toml::from_str(&format!("{base}\n{sections}"))?;
        cfg.validate_price_vote()?;
        Ok(cfg)
    }

    #[test]
    fn the_section_reads_through_checkpoints_and_log_heads_and_needs_a_contract_and_a_poll() {
        let section = "[price_vote]\ncontract = '0x4444444444444444444444444444444444444444'\n";
        let cfg = with(&format!("{CHECKPOINTS}{LOG_HEADS}{section}")).unwrap();
        assert_eq!(cfg.price_vote.unwrap().poll_interval, std::time::Duration::from_secs(30));
        for (sections, refusal) in [
            (format!("{LOG_HEADS}{section}"), "requires [checkpoints]"),
            (format!("{CHECKPOINTS}{section}"), "requires [log_heads]"),
            (
                format!(
                    "{CHECKPOINTS}{LOG_HEADS}[price_vote]\ncontract = '0x0000000000000000000000000000000000000000'\n"
                ),
                "contract must be non-zero",
            ),
            (format!("{CHECKPOINTS}{LOG_HEADS}{section}poll_interval = '0s'\n"), "poll_interval must be non-zero"),
        ] {
            let err = with(&sections).unwrap_err();
            assert!(err.to_string().contains(refusal), "{err:#}");
        }
    }
}
