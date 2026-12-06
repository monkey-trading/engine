//! The series arguments of `engine admin`: `set-option-surface`, `set-binary-vol` and the notice files that name
//! option bounds and binary parameters.

use chrono::{DateTime, Utc};
use std::path::PathBuf;

use clap::Args;
use engine_core::Fixed;
use engine_core::binary::VolChange;
use engine_core::options::SurfaceChange;
use engine_core::types::MarketId;

/// An option surface, in volatility as a year's fraction (0.6 is 60%).
#[derive(Args, Debug)]
pub struct SurfaceArgs {
    /// The market the options are on.
    underlying: MarketId,
    /// The series' expiry, in RFC 3339 (`2027-01-29T08:00:00Z`).
    #[arg(long)]
    expiry: DateTime<Utc>,
    #[arg(long)]
    level: Fixed,
    #[arg(long, default_value = "0", allow_hyphen_values = true)]
    skew: Fixed,
    #[arg(long, default_value = "0")]
    curvature: Fixed,
}

impl From<SurfaceArgs> for SurfaceChange {
    fn from(args: SurfaceArgs) -> Self {
        SurfaceChange {
            underlying: args.underlying,
            expiry: args.expiry,
            level: args.level,
            skew: args.skew,
            curvature: args.curvature,
        }
    }
}

/// The parameters files a notice names the series' terms from.
#[derive(Args, Debug)]
pub struct SeriesNotices {
    /// From V104, a TOML parameters file whose option bounds a later `set-params` applies.
    #[arg(long)]
    pub options_from: Option<PathBuf>,
    /// From V107, a TOML parameters file whose `[binaries]` a later `set-params` applies.
    #[arg(long)]
    pub binaries_from: Option<PathBuf>,
}

/// The 30-day volatility level of an underlying's binaries, in bps of one (4500 is 45 vol points).
#[derive(Args, Debug)]
pub struct VolArgs {
    /// The market the binaries are on.
    underlying: MarketId,
    #[arg(long)]
    level_bps: i64,
}

impl From<VolArgs> for VolChange {
    fn from(args: VolArgs) -> Self {
        VolChange { underlying: args.underlying, level_bps: args.level_bps }
    }
}

#[cfg(test)]
mod vol_tests {
    use clap::Parser;

    use super::*;

    #[derive(Parser)]
    struct VolCli {
        #[command(flatten)]
        vol: VolArgs,
    }

    #[test]
    fn a_level_names_its_underlying_and_its_bps() {
        let change: VolChange =
            VolCli::try_parse_from(["engine", "1", "--level-bps", "4500"]).expect("parses").vol.into();
        assert_eq!(change, VolChange { underlying: 1, level_bps: 4500 });
        assert!(VolCli::try_parse_from(["engine", "1"]).is_err(), "a level is required");
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use clap::Parser;

    use super::*;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        surface: SurfaceArgs,
    }

    fn change(args: &[&str]) -> SurfaceChange {
        let argv = ["engine"].into_iter().chain(args.iter().copied());
        Cli::try_parse_from(argv).expect("parses").surface.into()
    }

    #[test]
    fn a_surface_takes_its_market_expiry_and_smile_with_a_negative_skew_and_zero_defaults() {
        let expiry = Utc.with_ymd_and_hms(2027, 1, 29, 8, 0, 0).unwrap();
        let full = change(&[
            "7",
            "--expiry",
            "2027-01-29T08:00:00Z",
            "--level",
            "0.6",
            "--skew",
            "-0.2",
            "--curvature",
            "0.5",
        ]);
        let want = |skew: &str, curvature: &str| SurfaceChange {
            underlying: 7,
            expiry,
            level: "0.6".parse().unwrap(),
            skew: skew.parse().unwrap(),
            curvature: curvature.parse().unwrap(),
        };
        assert_eq!(full, want("-0.2", "0.5"));
        assert_eq!(change(&["7", "--expiry", "2027-01-29T08:00:00Z", "--level", "0.6"]), want("0", "0"));
        assert!(Cli::try_parse_from(["engine", "7", "--level", "0.6"]).is_err(), "an expiry is required");
    }
}
