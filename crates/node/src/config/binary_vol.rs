//! `[binary_vol]`: the source the separate operator worker (`engine admin sync-binary-vol`) reads binary options'
//! volatility levels from.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context, ensure};
use engine_core::types::MarketId;
use reqwest::Url;
use serde::Deserialize;

use crate::config::{NodeConfig, TeeProvider};

/// The source's one HTTPS host and path: its 30-day volatility index, a plain GET with no key.
const HOST: &str = "www.deribit.com";
const PATH: &str = "/api/v2/public/get_volatility_index_data";

/// One underlying's source currency.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BinaryVolUnderlying {
    /// The underlying's market id, which the genesis lists.
    pub market: MarketId,
    /// The source's currency for it, such as `BTC`.
    pub currency: String,
}

/// `[binary_vol]`: how the worker reads and keeps each underlying's volatility level.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BinaryVolSection {
    /// The source's volatility index endpoint: the HTTPS host and path the validation names, read against compiled-in
    /// roots with no proxy or redirect; loopback HTTP only under the mock TEE.
    pub source: String,
    /// How often a watching worker reads the source and sets each level, at most three minutes; it sets sooner when a
    /// listed level's staleness is under three times it, and retries a failure with a backoff up to this.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// The source request's deadline.
    #[serde(with = "humantime_serde")]
    pub timeout: Duration,
    /// How old the source's newest reading may be before the worker takes it as no reading.
    #[serde(with = "humantime_serde", default = "default_max_age")]
    pub max_age: Duration,
    /// How far outside the underlying's bounds a reading may be before the worker refuses to sign it, in bps. A reading
    /// inside the margin is clamped to the bounds.
    #[serde(default = "default_sanity_margin_bps")]
    pub sanity_margin_bps: i64,
    /// How far a reading may be from a level that still prices before the worker refuses to sign it, in bps.
    #[serde(default = "default_max_jump_bps")]
    pub max_jump_bps: i64,
    /// The underlyings it keeps, each with the source's currency for it.
    pub underlyings: Vec<BinaryVolUnderlying>,
}

fn default_max_age() -> Duration {
    Duration::from_secs(600)
}

fn default_sanity_margin_bps() -> i64 {
    2000
}

fn default_max_jump_bps() -> i64 {
    3000
}

impl BinaryVolSection {
    /// Checks cadence, the source's trust and the underlyings.
    /// Error cases:
    /// - a cadence, deadline or age out of range, a negative or zero margin
    /// - a source that is not the official HTTPS endpoint (loopback HTTP is mock-only), or carries credentials
    /// - no underlying, one twice, one the genesis does not list, or a currency that is not 2 to 12 capital letters
    pub(super) fn validate(&self, cfg: &NodeConfig) -> anyhow::Result<()> {
        ensure!(
            !self.interval.is_zero() && self.interval <= Duration::from_secs(180),
            "binary_vol.interval must be within (0, 3m]"
        );
        ensure!(
            !self.timeout.is_zero() && self.timeout <= Duration::from_secs(60),
            "binary_vol.timeout must be within (0, 1m]"
        );
        ensure!(
            !self.max_age.is_zero() && self.max_age <= Duration::from_secs(3600),
            "binary_vol.max_age must be within (0, 1h]"
        );
        ensure!(
            (1..=10_000).contains(&self.sanity_margin_bps) && (1..=10_000).contains(&self.max_jump_bps),
            "binary_vol margins must be within 1 to 10000 bps"
        );
        let url = Url::parse(&self.source).context("binary_vol.source is not a URL")?;
        ensure!(
            url.username().is_empty() && url.password().is_none() && url.fragment().is_none() && url.query().is_none(),
            "binary_vol.source cannot carry credentials, a query or a fragment"
        );
        let official = url.scheme() == "https"
            && url.host_str() == Some(HOST)
            && url.port_or_known_default() == Some(443)
            && url.path() == PATH;
        let fixture =
            cfg.tee.provider == TeeProvider::Mock && url.scheme() == "http" && url.host_str() == Some("127.0.0.1");
        ensure!(
            official || fixture,
            "binary_vol.source must be its official HTTPS endpoint (loopback HTTP is mock-only)"
        );
        ensure!(!self.underlyings.is_empty(), "binary_vol names no underlying");
        let mut seen = BTreeSet::new();
        for underlying in &self.underlyings {
            ensure!(seen.insert(underlying.market), "binary_vol names market {} twice", underlying.market);
            ensure!(
                cfg.genesis.markets.iter().any(|market| market.id == underlying.market),
                "binary_vol names market {}, which the genesis does not list",
                underlying.market
            );
            let currency = &underlying.currency;
            ensure!(
                (2..=12).contains(&currency.len()) && currency.bytes().all(|b| b.is_ascii_uppercase()),
                "binary_vol currency {currency:?} must be 2 to 12 capital letters"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::dev_config_with_binaries as dev_config;

    fn section() -> BinaryVolSection {
        BinaryVolSection {
            source: format!("https://{HOST}{PATH}"),
            interval: Duration::from_secs(60),
            timeout: Duration::from_secs(10),
            max_age: default_max_age(),
            sanity_margin_bps: default_sanity_margin_bps(),
            max_jump_bps: default_max_jump_bps(),
            underlyings: vec![BinaryVolUnderlying { market: 1, currency: "BTC".into() }],
        }
    }

    #[test]
    fn the_official_endpoint_validates_and_other_sources_cadences_and_underlyings_are_refused() {
        let cfg = dev_config();
        section().validate(&cfg).unwrap();
        let refuse = |edit: &dyn Fn(&mut BinaryVolSection)| {
            let mut s = section();
            edit(&mut s);
            assert!(s.validate(&cfg).is_err());
        };
        refuse(&|s| s.source = format!("http://{HOST}{PATH}"));
        refuse(&|s| s.source = format!("https://{HOST}.evil.example{PATH}"));
        refuse(&|s| s.source = format!("https://user:pw@{HOST}{PATH}"));
        refuse(&|s| s.source = format!("https://{HOST}{PATH}?currency=ETH"));
        refuse(&|s| s.source = format!("https://{HOST}/other"));
        refuse(&|s| s.interval = Duration::ZERO);
        refuse(&|s| s.interval = Duration::from_secs(181));
        refuse(&|s| s.timeout = Duration::ZERO);
        refuse(&|s| s.max_jump_bps = 0);
        refuse(&|s| s.underlyings.clear());
        refuse(&|s| s.underlyings.push(s.underlyings[0].clone()));
        refuse(&|s| s.underlyings[0].market = 9999);
        refuse(&|s| s.underlyings[0].currency = "btc".into());
    }

    #[test]
    fn a_loopback_source_is_only_accepted_for_mock_tees() {
        let mut cfg = dev_config();
        let mut s = section();
        s.source = "http://127.0.0.1:8000/vol".into();
        s.validate(&cfg).unwrap();
        cfg.tee.provider = TeeProvider::ConfigfsTsm;
        assert!(s.validate(&cfg).is_err());
    }
}
