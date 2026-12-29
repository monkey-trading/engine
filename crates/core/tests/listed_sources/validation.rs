//! What a listing's sources must be: at least `min_sources` of them, each named once with a product, within the caps,
//! and for a futures market mapping only listed contracts, each by at least `min_sources` of them; none for an option
//! series.

use super::*;
use engine_core::options::{OptionKind, OptionSpec};

#[test]
fn a_listing_names_its_sources_within_its_price_rules_contracts_and_caps() {
    let mut h = genesis(V122);
    let spot = |sources: Vec<ListedSource>| MarketSpec { sources, ..btc() };
    let futures = |sources: Vec<ListedSource>| MarketSpec { sources, ..us500() };
    let kraken = named(&["kraken"]).remove(0);
    let unproduced = ListedSource { product: String::new(), ..named(&["coinbase"]).remove(0) };
    let unmapped =
        ListedSource { contracts: BTreeMap::from([("ESH7".into(), String::new())]), ..mapping("venue1", &["ESZ6"]) };
    let many: Vec<String> = (0..17).map(|i| format!("venue{i}")).collect();
    let long = "x".repeat(33);
    let cases = [
        (spot(named(&["coinbase"])), "a listing names at least min_sources (2) sources"),
        (spot(named(&["coinbase", "coinbase"])), "source coinbase is named twice"),
        (spot(vec![unproduced, kraken.clone()]), "a listed source has a name and a product"),
        (
            spot(vec![mapping("coinbase", &["ESZ6"]), kraken]),
            "source coinbase maps contracts of a market not priced from futures",
        ),
        (
            futures(vec![mapping("venue0", &["ESZ6", "ESH7", "ESM7"]), mapping("venue1", &["ESZ6", "ESH7"])]),
            "source venue0 maps contract ESM7, which the market does not list",
        ),
        (
            futures(vec![mapping("venue0", &["ESZ6", "ESH7"]), mapping("venue1", &["ESZ6"])]),
            "contract ESH7 is mapped by fewer sources than min_sources (2)",
        ),
        (
            futures(vec![mapping("venue0", &["ESZ6", "ESH7"]), unmapped]),
            "source venue1 maps contract ESH7 to no symbol",
        ),
        (spot(named(&many.iter().map(String::as_str).collect::<Vec<_>>())), "more than 16 sources"),
        (spot(named(&[&long, "kraken"])), "a source's name is over 32 bytes"),
    ];
    for (spec, reason) in cases {
        rejected(&h.operate(AdminCommand::UpsertMarket(spec)), reason);
    }
    assert_eq!(h.engine.markets()[&BTC].spec.sources, btc().sources, "nothing was relisted");
}

#[test]
fn an_option_series_names_no_sources() {
    let mut h = genesis(V122);
    let expiry = chrono::DateTime::from_timestamp_millis(h.ts + 30 * DAY_MS).expect("in range");
    let option = Some(OptionSpec { underlying: BTC, kind: OptionKind::Call, strike: f("100000"), expiry });
    let series = MarketSpec { id: 30, symbol: "BTC-C-100000".into(), option, ..btc() };
    rejected(&h.operate(AdminCommand::UpsertMarket(series)), "an option series or a binary takes no venue quotes");
}

/// From `V122` a ceiling adoption binding a first listing binds one that names its sources, and a first listing an
/// adoption bound before it, which named none, is that listing naming its sources.
#[test]
fn an_adoption_binds_a_first_listing_naming_its_sources_and_one_bound_before_v122_takes_them() {
    use engine_core::operator_bounds::NOTICE_MS;
    let eth = MarketSpec { id: 2, symbol: "ETH-USD".into(), sources: Vec::new(), ..btc() };
    let adopt = |h: &Harness, listing: &MarketSpec| AdminCommand::AdoptCloseSpreadCeiling {
        market: 2,
        max_close_spread_bps: h.engine.close_spread_ceilings().expect("adopted")[&BTC],
        effective_at: h.ts + NOTICE_MS,
        listing: Some(listing.clone()),
    };
    let mut h = genesis(V122);
    let unsourced = adopt(&h, &eth);
    rejected(&h.operate(unsourced), "a listing names the sources its market takes quotes from");

    let mut h = genesis(V121);
    let bound = adopt(&h, &eth);
    h.operator_admin(bound);
    h.admin(AdminCommand::ActivateProtocol { version: V122 });
    h.advance(NOTICE_MS + 1);
    rejected(&h.operate(AdminCommand::UpsertMarket(eth.clone())), "a listing names the sources its market takes");
    let sourced = MarketSpec { sources: named(&["coinbase", "kraken"]), ..eth };
    let other = MarketSpec { symbol: "ETH-USD.2".into(), ..sourced.clone() };
    rejected(&h.operate(AdminCommand::UpsertMarket(other)), "market 2's first listing must be the listing its ceiling");
    h.operator_admin(AdminCommand::UpsertMarket(sourced));
}
