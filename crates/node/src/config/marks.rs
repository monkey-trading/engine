//! The `[history.marks]` section: the derived marks cache's retention policy and its optional
//! provider backfill, with the validation that keeps either from failing silently.

use std::net::IpAddr;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use engine_core::types::Millis;
use serde::Deserialize;

use super::Venue;

/// The derived marks cache a node keeps and serves: per-resolution retention for the buckets it
/// prunes, and the optional provider backfill that seeds history a fresh log cannot have. A
/// rotation-set member following another holder folds its marks in memory to the same retentions
/// until its turn (`history::marks::fold`): about 100 bytes per market and second kept at 1s, some
/// 17 MB per market at the default 48 h, and as much per bucket at each coarser resolution.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarksSection {
    /// How long 1s marks stay: the series that fills sub-minute timeframes. 48 hours by default.
    #[serde(default = "default_marks_retention_1s", with = "humantime_serde")]
    pub retention_1s: Duration,
    /// How long 1m marks stay. 60 days by default.
    #[serde(default = "default_marks_retention_1m", with = "humantime_serde")]
    pub retention_1m: Duration,
    /// How long 1h marks stay. 2 years by default.
    #[serde(default = "default_marks_retention_1h", with = "humantime_serde")]
    pub retention_1h: Duration,
    /// How long 1d marks stay; absent keeps them unbounded.
    #[serde(default, with = "humantime_serde::option")]
    pub retention_1d: Option<Duration>,
    /// Fetching historical bars from the market-data providers to seed the cache before a log has depth
    /// of its own: Coinbase's public candles for crypto, and Massive's and Alpaca's bars with the keys
    /// their feed connections use.
    pub backfill: Option<BackfillSection>,
}

/// Provider backfill of the marks cache: Coinbase's public candles endpoint here, and the vendors' bar
/// endpoints in `massive` and `alpaca`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackfillSection {
    /// Whether to fetch and seed from every provider; without it the cache serves log-derived history only.
    pub enabled: bool,
    /// Coinbase's candles endpoint's base URL. A production build accepts only `https` on the venue's own
    /// domain; other builds also accept an `http` loopback URL for a stand-in server.
    pub base_url: String,
    /// How far back Coinbase's 1m series is seeded.
    #[serde(with = "humantime_serde")]
    pub depth_1m: Duration,
    /// How far back Coinbase's 1h series is seeded.
    #[serde(with = "humantime_serde")]
    pub depth_1h: Duration,
    /// How far back Coinbase's 1d series is seeded.
    #[serde(with = "humantime_serde")]
    pub depth_1d: Duration,
    /// Massive's aggregates for the markets its forex, futures and stocks connections quote, and
    /// for a share market no Alpaca key serves. Absent, those markets serve log-derived history.
    #[serde(default)]
    pub massive: Option<VendorBackfill>,
    /// Alpaca's historical stock bars for the markets its connection quotes. Absent, shares fall
    /// back to Massive's stock bars where there are any.
    #[serde(default)]
    pub alpaca: Option<VendorBackfill>,
}

/// A market-data vendor's historical bars endpoint, which authenticates with the key its feed
/// connection uses.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VendorBackfill {
    /// The REST base URL: `https` on the vendor's own domain, or a loopback `http` stand-in outside
    /// a production build.
    pub base_url: String,
    /// The most requests a minute the plan's REST limit allows; the backfill paces under it.
    pub requests_per_minute: u32,
    /// How far back the 1m series is seeded.
    #[serde(with = "humantime_serde")]
    pub depth_1m: Duration,
    /// How far back the 1h series is seeded.
    #[serde(with = "humantime_serde")]
    pub depth_1h: Duration,
    /// How far back the 1d series is seeded.
    #[serde(with = "humantime_serde")]
    pub depth_1d: Duration,
}

impl MarksSection {
    /// The 1d retention: unbounded when the config sets none.
    /// Error cases:
    /// - it is set and too long to count in milliseconds
    pub fn retention_1d_ms(&self) -> anyhow::Result<Option<Millis>> {
        self.retention_1d.map(|d| Millis::try_from(d.as_millis()).context("too long")).transpose()
    }

    /// Checks the retentions are positive and countable in milliseconds, and the backfill section
    /// where present.
    /// Error cases:
    /// - a retention is zero, or too long to count in milliseconds
    /// - the backfill section fails validation (see `BackfillSection::validate`)
    pub fn validate(&self, production: bool) -> anyhow::Result<()> {
        // A sub-millisecond duration converts to zero milliseconds and would prune every current
        // bucket, so each retention must be at least one millisecond, the daily one included.
        let millis = |name: &str, retention: Duration| -> anyhow::Result<Millis> {
            let ms = Millis::try_from(retention.as_millis()).with_context(|| format!("history.marks.{name}"))?;
            ensure!(ms > 0, "history.marks.{name} must be at least one millisecond");
            Ok(ms)
        };
        for (name, retention) in [
            ("retention_1s", self.retention_1s),
            ("retention_1m", self.retention_1m),
            ("retention_1h", self.retention_1h),
        ] {
            millis(name, retention)?;
        }
        if let Some(ms) = self.retention_1d_ms().context("history.marks.retention_1d")? {
            ensure!(ms > 0, "history.marks.retention_1d must be at least one millisecond");
        }
        if let Some(backfill) = &self.backfill {
            backfill.validate(production)?;
        }
        Ok(())
    }
}

/// The depths a provider seeds each resolution to.
pub type Depths = (Duration, Duration, Duration);

impl BackfillSection {
    /// The depths of the 1m, 1h and 1d series for `venue`'s markets, `None` when no backfill covers it.
    pub fn depths(&self, venue: Venue) -> Option<Depths> {
        match venue {
            Venue::Coinbase => Some((self.depth_1m, self.depth_1h, self.depth_1d)),
            Venue::Massive => self.massive.as_ref().map(|v| (v.depth_1m, v.depth_1h, v.depth_1d)),
            Venue::Alpaca => self.alpaca.as_ref().map(|v| (v.depth_1m, v.depth_1h, v.depth_1d)),
            _ => None,
        }
    }

    /// The vendor section for `venue`, if it has one.
    pub fn vendor(&self, venue: Venue) -> Option<&VendorBackfill> {
        match venue {
            Venue::Massive => self.massive.as_ref(),
            Venue::Alpaca => self.alpaca.as_ref(),
            _ => None,
        }
    }

    /// Checks the depths are positive and countable in milliseconds, and each endpoint is the
    /// venue's own over TLS, or loopback HTTP outside a production build for a stand-in server.
    /// Error cases:
    /// - a depth is zero, or too long to count in milliseconds
    /// - a `base_url` does not parse, is not `https` on the venue's domain, or is plaintext outside
    ///   loopback or in a production build
    /// - a vendor's `requests_per_minute` is zero
    pub fn validate(&self, production: bool) -> anyhow::Result<()> {
        check_depths("", (self.depth_1m, self.depth_1h, self.depth_1d))?;
        check_url("history.marks.backfill", &self.base_url, "coinbase.com", production)?;
        for (name, vendor, domain) in
            [("massive", &self.massive, "massive.com"), ("alpaca", &self.alpaca, "alpaca.markets")]
        {
            let Some(vendor) = vendor else { continue };
            let section = format!("history.marks.backfill.{name}");
            check_depths(&format!("{name}."), (vendor.depth_1m, vendor.depth_1h, vendor.depth_1d))?;
            check_url(&section, &vendor.base_url, domain, production)?;
            ensure!(vendor.requests_per_minute > 0, "{section}.requests_per_minute must be non-zero");
        }
        Ok(())
    }
}

/// Checks each of the three depths is non-zero and countable in milliseconds.
/// Error cases:
/// - a depth is zero or too long to count, named under `prefix`
fn check_depths(prefix: &str, (m1, h1, d1): Depths) -> anyhow::Result<()> {
    for (name, depth) in [("depth_1m", m1), ("depth_1h", h1), ("depth_1d", d1)] {
        ensure!(!depth.is_zero(), "history.marks.backfill.{prefix}{name} must be non-zero");
        Millis::try_from(depth.as_millis()).with_context(|| format!("history.marks.backfill.{prefix}{name}"))?;
    }
    Ok(())
}

/// Checks `base_url` is `https` on `domain`, or loopback `http` outside a production build.
/// Error cases:
/// - it does not parse, has no host, is on another domain, or is plaintext off loopback or in a production build
fn check_url(section: &str, base_url: &str, domain: &str, production: bool) -> anyhow::Result<()> {
    let url = reqwest::Url::parse(base_url).with_context(|| format!("{section}.base_url"))?;
    let host = url.host_str().with_context(|| format!("{section}.base_url has no host"))?;
    match url.scheme() {
        "https" => ensure!(
            host == domain || host.strip_suffix(domain).is_some_and(|prefix| prefix.ends_with('.')),
            "{section}.base_url must be on the venue's own domain"
        ),
        "http" => {
            let loopback =
                host == "localhost" || host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
            ensure!(
                loopback && !production,
                "{section}.base_url allows plaintext HTTP only on loopback, and only outside a production build"
            );
        }
        other => bail!("{section}.base_url scheme {other:?} is not http or https"),
    }
    Ok(())
}

/// Two days of 1s marks: the finest series the cache keeps, for sub-minute timeframes.
pub(crate) fn default_marks_retention_1s() -> Duration {
    Duration::from_secs(48 * 60 * 60)
}

/// Sixty days of 1m marks.
pub(crate) fn default_marks_retention_1m() -> Duration {
    Duration::from_secs(60 * 24 * 60 * 60)
}

/// Two years of 1h marks.
pub(crate) fn default_marks_retention_1h() -> Duration {
    Duration::from_secs(2 * 365 * 24 * 60 * 60)
}
