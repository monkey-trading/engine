//! Portfolio margin's launch grid against the study that proposed it. The study's residual shocks are per unit of
//! loading-weighted exposure and the engine charges them per unit of the position's own notional (#1976), so each
//! grouped member's `residual_shock_bps` and `max_residual_shock_bps` are the study's value times its loading,
//! rounded up to whole basis points, derived here from `research/portfolio-margin/results`.

use super::*;

const PROPOSAL: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../research/portfolio-margin/results/proposal.toml");
const BOUNDS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../research/portfolio-margin/results/bounds.csv");

/// The study's stricter bounds: its 99.9th percentile over 5 minutes.
const BOUND_QUANTILE: &str = "0.999";
const BOUND_HORIZON_S: &str = "300";

/// `ceil(shock × loading)`, with the shock in tenths of a basis point and the loading in thousandths.
fn per_notional(shock_tenth_bps: i128, loading_milli: i128) -> i64 {
    i64::try_from((shock_tenth_bps * loading_milli + 9_999) / 10_000).expect("a few bps")
}

/// A study return as tenths of a basis point, from its decimal text, which holds at most five decimals.
fn tenths_of_a_bp(text: &str) -> i128 {
    let (whole, fraction) = text.split_once('.').expect("a decimal");
    assert!(whole == "0" && fraction.len() <= 5, "{text}");
    format!("{fraction:0<5}").parse().expect("digits")
}

/// Each member's symbol, loading in thousandths and the study's residual shock in tenths of a basis point.
fn proposal() -> BTreeMap<String, (i128, i128)> {
    let proposal: toml::Table = fs::read_to_string(PROPOSAL).unwrap().parse().unwrap();
    let groups = proposal["genesis"]["params"]["portfolio_margin"]["groups"].as_array().expect("groups");
    groups
        .iter()
        .flat_map(|group| group["members"].as_array().expect("members"))
        .map(|member| {
            let number = |key: &str| i128::from(member[key].as_integer().unwrap_or_else(|| panic!("{key}")));
            (
                member["market"].as_str().expect("market").to_owned(),
                (number("loading_milli"), number("residual_tenth_bps")),
            )
        })
        .collect()
}

/// Each member's symbol and the study's stricter bound on its residual shock in tenths of a basis point.
fn bounds() -> BTreeMap<String, i128> {
    let csv = fs::read_to_string(BOUNDS).unwrap();
    let mut lines = csv.lines();
    let header: Vec<&str> = lines.next().expect("a header").split(',').collect();
    let column = |name: &str| header.iter().position(|h| *h == name).unwrap_or_else(|| panic!("{name}"));
    let (quantile, horizon) = (column("q"), column("horizon_s"));
    let mut bounds = BTreeMap::new();
    for row in lines.map(|line| line.split(',').collect::<Vec<_>>()) {
        if row[quantile] != BOUND_QUANTILE || row[horizon] != BOUND_HORIZON_S {
            continue;
        }
        for (at, name) in header.iter().enumerate().filter_map(|(at, h)| h.strip_prefix("rho_").map(|n| (at, n))) {
            if !row[at].is_empty() {
                bounds.insert(name.to_owned(), tenths_of_a_bp(row[at]));
            }
        }
    }
    bounds
}

#[test]
fn each_grouped_members_residual_shocks_are_the_studys_times_its_loading_rounded_up() {
    let genesis = production_genesis("portfolio-shock-unit");
    let (proposal, bounds) = (proposal(), bounds());
    let members: Vec<_> = genesis.params.portfolio_grid.groups.iter().flat_map(|group| &group.members).collect();
    assert_eq!(members.len(), proposal.len(), "every member the study proposes is grouped, and no other");
    for member in members {
        let symbol = &genesis.markets.iter().find(|market| market.id == member.market).expect("listed").symbol;
        let (loading_milli, shock) = proposal[symbol];
        assert_eq!(member.loading.raw(), loading_milli * 1_000_000, "{symbol}'s loading");
        assert_eq!(member.residual_shock_bps, per_notional(shock, loading_milli), "{symbol}'s residual shock");
        assert_eq!(
            member.max_residual_shock_bps,
            per_notional(bounds[symbol], loading_milli),
            "{symbol}'s bound on its residual shock"
        );
    }
}

/// The conversion is the loading's: a market with a loading under one pays less than the study's number, one over
/// one pays more, and a market of loading one the same, rounded up.
#[test]
fn the_conversion_scales_by_the_loading_and_rounds_up() {
    assert_eq!(per_notional(280, 610), 18, "gold: 28.0 bps of exposure is 17.08 bps of notional");
    assert_eq!(per_notional(122, 1_390), 17, "silver: 12.2 bps is 16.958");
    assert_eq!(per_notional(100, 1_000), 10);
    assert_eq!(per_notional(101, 1_000), 11, "any remainder rounds up");
}
