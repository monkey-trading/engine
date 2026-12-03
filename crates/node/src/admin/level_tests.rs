//! `engine admin`'s minimum level distance flag, from `V79`, and its guaranteed stop spec file, from `V97`.

use engine_core::command::AdminCommand;
use engine_core::guaranteed_stop::{GuaranteedStopSpec, StressMultiples};
use engine_core::listing_bounds::ListingNotice;
use engine_core::market::MarketSpec;

use crate::admin::tests::action;
use crate::test_support::{dev_config, scratch_dir};

#[test]
fn announce_listing_names_a_minimum_level_distance() {
    let args = ["announce-listing", "1", "--min-level-distance-bps", "45", "--effective-at", "2027-01-01T00:00:00Z"];
    let notice = ListingNotice {
        markup_bps: None,
        min_level_distance_bps: Some(45),
        ..ListingNotice::markup(0, 1_798_761_600_000)
    };
    assert_eq!(action(&args).command().unwrap(), AdminCommand::AnnounceListing { market: 1, notice });
}

/// A market spec file in a scratch directory, naming `guaranteed_stop` or none.
fn spec_file(name: &str, guaranteed_stop: Option<GuaranteedStopSpec>) -> String {
    let dir = scratch_dir(name);
    std::fs::create_dir_all(&dir).unwrap();
    let spec = MarketSpec { guaranteed_stop, ..dev_config().genesis.markets[0].clone() };
    let path = dir.join("spec.toml");
    std::fs::write(&path, toml::to_string(&spec).unwrap()).unwrap();
    path.to_string_lossy().into_owned()
}

#[test]
fn announce_listing_takes_a_guaranteed_stop_from_a_spec_file_and_refuses_a_file_that_names_none() {
    let spec = GuaranteedStopSpec {
        premium_tenth_bps: 30,
        min_distance_bps: 150,
        gap_budget_bps: 600,
        cap_bps: 400,
        max_distance_bps: Some(400),
        premium_slope_milli: Some(1_000),
        stress_multiples: Some(StressMultiples { level_1_bps: 20_000, level_2_bps: 40_000 }),
    };
    let (named, unnamed) = (spec_file("admin-guaranteed-named", Some(spec)), spec_file("admin-guaranteed-none", None));
    let effective_at = ["--effective-at", "2027-01-01T00:00:00Z"];
    let args = ["announce-listing", "1", "--guaranteed-stop-from", &named, effective_at[0], effective_at[1]];
    let notice =
        ListingNotice { markup_bps: None, guaranteed_stop: Some(spec), ..ListingNotice::markup(0, 1_798_761_600_000) };
    assert_eq!(action(&args).command().unwrap(), AdminCommand::AnnounceListing { market: 1, notice });
    // A file with no spec is refused, whatever else the command names, rather than leaving the spec out.
    let args = [
        "announce-listing",
        "1",
        "--markup-bps",
        "5",
        "--guaranteed-stop-from",
        &unnamed,
        effective_at[0],
        effective_at[1],
    ];
    let error = format!("{:#}", action(&args).command().unwrap_err());
    assert!(error.contains("spec.toml") && error.contains("names no guaranteed_stop"), "{error}");
}
