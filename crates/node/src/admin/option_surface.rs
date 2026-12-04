//! `engine admin set-option-surface`'s arguments.

use chrono::{DateTime, Utc};
use clap::Args;
use engine_core::Fixed;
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
