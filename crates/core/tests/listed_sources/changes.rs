//! A market's sources changed: by a listing notice and the relisting it names, with the contracts and price rules the
//! sources map and meet, from a market listed before `V122`, across a knock-out family, and dropping the quotes,
//! front and next, its new sources no longer take.

use super::*;
use common::knock_out::{BEAR, BULL, funded};
use engine_core::listing_bounds::ListingNotice;
use engine_core::market::PriceRules;
use engine_core::operator_bounds::NOTICE_MS;

#[test]
fn a_market_listed_before_v122_takes_any_source_until_a_noticed_relisting_names_them() {
    let mut h = genesis(V121);
    h.admin(AdminCommand::ActivateProtocol { version: V122 });
    let legacy = h.engine.markets()[&BTC].spec.clone();
    assert!(legacy.sources.is_empty());
    let quotes = ["a", "b"].map(|source| quote(source, "100000", h.ts)).to_vec();
    assert_eq!(refusals(&h.cmd(Command::Prices { market: BTC, quotes })), Vec::<String>::new());
    // A relisting that names none keeps the market taking any source.
    h.operator_admin(AdminCommand::UpsertMarket(legacy.clone()));

    // Naming them is a change of sources, which waits for a notice.
    let sourced = btc_with(&legacy, named(&["coinbase", "kraken"]));
    rejected(&h.operate(AdminCommand::UpsertMarket(sourced.clone())), "market 1's source change needs a notice");
    h.operator_admin(sources_notice(BTC, sourced.sources.clone(), h.ts + NOTICE_MS));
    h.advance(NOTICE_MS);
    let quotes = ["a", "coinbase"].map(|source| quote(source, "100000", h.ts)).to_vec();
    h.cmd(Command::Prices { market: BTC, quotes });
    assert_eq!(held(&h, BTC), ["a", "b", "coinbase"]);
    h.operator_admin(AdminCommand::UpsertMarket(sourced));
    assert_eq!(held(&h, BTC), ["coinbase"], "the relisting drops the quotes from the sources it leaves out");
    assert!(h.engine.operator_bounds().markups.is_empty(), "the notice is spent");

    let events = h.cmd(Command::Prices { market: BTC, quotes: vec![quote("a", "100000", h.ts)] });
    assert_eq!(refusals(&events), ["quote from a, a source the market's listing does not name"]);
    rejected(&h.operate(AdminCommand::UpsertMarket(legacy)), "a relisting names its market's sources");
}

#[test]
fn a_notice_names_sources_with_the_contracts_and_price_rules_they_map_and_meet() {
    let mut h = genesis(V122);
    let at = h.ts + NOTICE_MS;
    let mut contracts = us500().contracts;
    contracts.push(contract("ESM7", common::start() + 120 * DAY_MS));
    let june = ListingNotice { markup_bps: None, contracts: Some(contracts.clone()), ..ListingNotice::markup(0, at) };
    let announce = |market, notice| AdminCommand::AnnounceListing { market, notice };
    rejected(
        &h.operate(announce(US500, june.clone())),
        "contract ESM7 is mapped by fewer sources than min_sources (2)",
    );
    let mapped = vec![mapping("venue0", &["ESZ6", "ESH7", "ESM7"]), mapping("venue1", &["ESZ6", "ESH7", "ESM7"])];
    h.operator_admin(announce(US500, ListingNotice { sources: Some(mapped.clone()), ..june }));

    let rules = PriceRules { min_sources: 3, ..btc().price_rules };
    let three = ListingNotice { markup_bps: None, price_rules: Some(rules), ..ListingNotice::markup(0, at) };
    rejected(&h.operate(announce(BTC, three.clone())), "a listing names at least min_sources (3) sources");
    let none = ListingNotice { sources: Some(Vec::new()), ..three.clone() };
    rejected(&h.operate(announce(BTC, none)), "a sources notice names at least one source");
    let wider = named(&["coinbase", "kraken", "bitstamp"]);
    h.operator_admin(announce(BTC, ListingNotice { sources: Some(wider.clone()), ..three }));

    h.advance(NOTICE_MS);
    futures_prices(&mut h, &["venue0", "venue1", "venue2"], "ESZ6", "6000");
    let listed = h.engine.markets()[&US500].spec.clone();
    h.operator_admin(AdminCommand::UpsertMarket(MarketSpec { contracts, sources: mapped, ..listed }));
    assert_eq!(held(&h, US500), ["venue0", "venue1"], "venue2 is no longer named");
    let listed = h.engine.markets()[&BTC].spec.clone();
    h.operator_admin(AdminCommand::UpsertMarket(MarketSpec { price_rules: rules, sources: wider, ..listed }));
    let markups = &h.engine.operator_bounds().markups;
    assert!(!markups.contains_key(&BTC), "BTC's notice is spent");
    assert!(markups.get(&US500).is_none_or(|notice| notice.sources.is_none()), "US 500's sources are spent");
}

#[test]
fn a_knock_out_market_takes_its_underlyings_sources_and_moves_with_them() {
    let (mut h, _) = funded();
    let sourced = btc_with(&h.engine.markets()[&BTC].spec, named(&["venue0", "venue1"]));
    h.operator_admin(sources_notice(BTC, sourced.sources.clone(), h.ts + NOTICE_MS));
    assert_eq!(
        h.engine.operator_bounds().markups[&BULL].sources.as_ref(),
        Some(&sourced.sources),
        "the notice is copied"
    );
    h.advance(NOTICE_MS);
    let alone = AdminCommand::RelistMarkets { specs: vec![sourced.clone()] };
    rejected(&h.operate(alone), &format!("market {BULL} is a knock-out of market {BTC}: relist them together"));
    h.operator_admin(AdminCommand::UpsertMarket(sourced.clone()));
    for id in [BULL, BEAR] {
        assert_eq!(h.engine.markets()[&id].spec.sources, sourced.sources, "market {id} moves with its underlying");
    }
    let events = h.quotes(BTC, &["100000", "100000", "100000"]);
    assert_eq!(refusals(&events), ["quote from venue2, a source the market's listing does not name"], "logged once");
    assert_eq!(held(&h, BULL), ["venue0", "venue1"]);
}

/// A relisting drops the quotes held for either contract from a source it leaves out, and those for a contract it no
/// longer maps to a source it still names.
#[test]
fn a_relisting_drops_the_front_and_next_quotes_its_sources_no_longer_take() {
    let mut h = genesis(V122);
    futures_prices(&mut h, &["venue0", "venue1", "venue2"], "ESZ6", "6000");
    futures_prices(&mut h, &["venue0", "venue1"], "ESH7", "6040");
    let next = |h: &Harness| -> Vec<String> {
        let futures = h.engine.markets()[&US500].futures.as_ref().expect("priced from futures");
        futures.next_quotes.keys().cloned().collect()
    };
    assert_eq!(
        (held(&h, US500), next(&h)),
        (vec!["venue0".into(), "venue1".into(), "venue2".into()], vec!["venue0".into(), "venue1".into()])
    );
    let sources =
        vec![mapping("venue0", &["ESZ6"]), mapping("venue2", &["ESZ6", "ESH7"]), mapping("venue3", &["ESZ6", "ESH7"])];
    h.operator_admin(sources_notice(US500, sources.clone(), h.ts + NOTICE_MS));
    h.advance(NOTICE_MS);
    let listed = h.engine.markets()[&US500].spec.clone();
    h.operator_admin(AdminCommand::UpsertMarket(MarketSpec { sources, ..listed }));
    assert_eq!(held(&h, US500), ["venue0", "venue2"], "venue1 is left out");
    assert_eq!(next(&h), Vec::<String>::new(), "venue1 is left out, and venue0 no longer maps March");
}

/// On a market whose listing names sources, a contract added after the last maps it to its sources, so it waits for a
/// notice or a vote like any other change of sources, even on a market that holds no positions.
#[test]
fn a_contract_added_after_the_last_to_a_sourced_market_waits_for_a_notice() {
    let mut h = genesis(V122);
    let listed = h.engine.markets()[&US500].spec.clone();
    let mut contracts = listed.contracts.clone();
    contracts.push(contract("ESM7", common::start() + 120 * DAY_MS));
    let mut sources = listed.sources.clone();
    for source in sources.iter_mut().filter(|source| source.name != "venue2") {
        source.contracts.insert("ESM7".into(), "ESM7".into());
    }
    let june = MarketSpec { contracts: contracts.clone(), sources: sources.clone(), ..listed.clone() };
    rejected(&h.operate(AdminCommand::UpsertMarket(june.clone())), "market 20's source change needs a notice");
    let unmapped = MarketSpec { contracts: contracts.clone(), ..listed };
    rejected(&h.operate(AdminCommand::UpsertMarket(unmapped)), "contract ESM7 is mapped by fewer sources");
    let notice = ListingNotice {
        markup_bps: None,
        contracts: Some(contracts),
        sources: Some(sources),
        ..ListingNotice::markup(0, h.ts + NOTICE_MS)
    };
    h.operator_admin(AdminCommand::AnnounceListing { market: US500, notice });
    h.advance(NOTICE_MS);
    h.operator_admin(AdminCommand::UpsertMarket(june));
    assert_eq!(h.engine.markets()[&US500].spec.contracts.len(), 3);
}

/// `listed` naming `sources`.
fn btc_with(listed: &MarketSpec, sources: Vec<ListedSource>) -> MarketSpec {
    MarketSpec { sources, ..listed.clone() }
}

/// A notice naming `sources` for `market` from `effective_at`.
fn sources_notice(market: MarketId, sources: Vec<ListedSource>, effective_at: Millis) -> AdminCommand {
    let notice = ListingNotice { markup_bps: None, sources: Some(sources), ..ListingNotice::markup(0, effective_at) };
    AdminCommand::AnnounceListing { market, notice }
}
