//! A listing's sources from `V122`, through `Engine::apply`: a market whose listing names sources refuses a quote from
//! any other source, or for a contract its listing does not map to the source, and stores the rest; every first listing
//! names them, within its price rules and contracts, but a knock-out market's, which are its underlying's; a market
//! listed before `V122` takes a quote from any source until a relisting names them, which only a notice or a vote
//! does, never back to none; and a relisting drops the quotes held from a source it leaves out.

mod common;

#[path = "listed_sources/changes.rs"]
mod changes;
#[path = "listed_sources/validation.rs"]
mod validation;

use std::collections::BTreeMap;

use common::close_spread::{ceilings, source_key};
use common::spreads::tenths;
use common::toxicity::v54_params;
use common::{BTC, CHAIN_ID, Harness, VAULT, f, market, operator, quote};
use engine_core::access::AccessPolicy;
use engine_core::auth::ClientAuth;
use engine_core::close_spread::CloseSpreadCeiling;
use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::futures::FuturesContract;
use engine_core::market::{ListedSource, MarketSpec};
use engine_core::params::ProtocolParams;
use engine_core::price::SourceQuote;
use engine_core::protocol::ProtocolVersion;
use engine_core::session::Schedule;
use engine_core::types::{AssetClass, MarketId, Millis};
use engine_core::volume_tier::launch_volume_tiers;

const DAY_MS: Millis = 86_400_000;
const V121: ProtocolVersion = ProtocolVersion::V121;
const V122: ProtocolVersion = ProtocolVersion::V122;
/// US 500, priced from E-mini futures.
const US500: MarketId = 20;

#[test]
fn a_quote_from_a_source_the_listing_does_not_name_is_refused_and_the_named_sources_price_the_market() {
    let mut h = genesis(V122);
    let quotes = ["coinbase", "kraken", "bitstamp"].map(|source| quote(source, "100000", h.ts)).to_vec();
    let events = h.cmd(Command::Prices { market: BTC, quotes });
    assert_eq!(
        refusals(&events),
        ["quote from bitstamp, a source the market's listing does not name"],
        "only the unnamed source is refused"
    );
    assert_eq!(held(&h, BTC), ["coinbase", "kraken"]);
    assert_eq!(h.engine.markets()[&BTC].mark, Some(f("100000")), "the named sources price it");
}

#[test]
fn a_futures_quote_for_a_contract_its_source_does_not_map_is_refused() {
    let mut h = genesis(V122);
    let all = ["venue0", "venue1", "venue2"];
    assert_eq!(refusals(&futures_prices(&mut h, &all, "ESZ6", "6000")), Vec::<String>::new(), "each maps December");
    assert_eq!(held(&h, US500), all);
    let events = futures_prices(&mut h, &all, "ESH7", "6040");
    assert_eq!(
        refusals(&events),
        ["quote from venue2 for contract ESH7, which the market's listing does not map to it"]
    );
    let next = &h.engine.markets()[&US500].futures.as_ref().expect("priced from futures").next_quotes;
    assert_eq!(next.keys().collect::<Vec<_>>(), ["venue0", "venue1"]);
}

#[test]
fn before_v122_no_listing_names_sources_and_a_quote_from_any_source_counts() {
    let mut h = genesis(V121);
    let sourced = MarketSpec { sources: named(&["coinbase", "kraken"]), ..btc() };
    rejected(&h.operate(AdminCommand::UpsertMarket(sourced)), "a listing's sources need protocol V122");
    let quotes = ["a", "b"].map(|source| quote(source, "100000", h.ts)).to_vec();
    assert_eq!(refusals(&h.cmd(Command::Prices { market: BTC, quotes })), Vec::<String>::new());
    assert_eq!(held(&h, BTC), ["a", "b"]);
}

#[test]
fn from_v122_a_first_listing_names_its_sources_and_a_relisting_keeps_naming_them() {
    let mut h = genesis(V122);
    let eth = MarketSpec { id: 2, symbol: "ETH-USD".into(), sources: Vec::new(), ..btc() };
    rejected(&h.operate(AdminCommand::UpsertMarket(eth)), "a listing names the sources its market takes quotes from");
    let unsourced = MarketSpec { sources: Vec::new(), ..h.engine.markets()[&BTC].spec.clone() };
    rejected(&h.operate(AdminCommand::UpsertMarket(unsourced)), "a relisting names its market's sources");
}

// ── Helpers ──

/// A log at `version` that lists BTC, and US 500 on December and March E-minis, at genesis, from `V122` BTC from
/// coinbase and kraken and US 500 from venue0 and venue1, which map both contracts, and venue2, which maps December
/// alone; then the ceiling registry and the access policy.
fn genesis(version: ProtocolVersion) -> Harness {
    let mut h = Harness::empty();
    h.admin(AdminCommand::SetClientAuth(ClientAuth::Eip712 { chain_id: CHAIN_ID, vault: VAULT }));
    h.admin(AdminCommand::SetOperator(operator()));
    h.admin(AdminCommand::ActivateProtocol { version });
    h.admin(AdminCommand::SetParams(ProtocolParams { volume_tiers: launch_volume_tiers(), ..v54_params() }));
    h.admin(AdminCommand::SetBenchmarkRate { benchmark: "SOFR".into(), annual_bps: 430 });
    let sourced = version >= V122;
    let (btc, us500) = (btc(), us500());
    let btc = if sourced { btc } else { MarketSpec { sources: Vec::new(), ..btc } };
    let us500 = if sourced { us500 } else { MarketSpec { sources: Vec::new(), ..us500 } };
    h.admin(AdminCommand::UpsertMarket(btc));
    h.admin(AdminCommand::UpsertMarket(us500));
    h.cmd(Command::HouseCapital { amount: h.house_capital, chain_ref: "genesis".into() });
    let mut entries: Vec<CloseSpreadCeiling> = ceilings().into_iter().filter(|c| c.market == BTC).collect();
    entries.push(CloseSpreadCeiling { market: US500, max_close_spread_bps: 25 });
    h.admin(AdminCommand::SetCloseSpreadCeilings { ceilings: entries });
    h.admin(AdminCommand::SetAccessPolicy(AccessPolicy { source: source_key(), max_age_ms: 1_000 }));
    h
}

/// BTC-USD, from coinbase and kraken.
fn btc() -> MarketSpec {
    MarketSpec {
        spread_tiers: tenths(&[(Some(1_000_000), 10), (Some(5_000_000), 20), (None, 50)]),
        markout_floor_bps: Some(f("1")),
        min_level_distance_bps: Some(20),
        sources: named(&["coinbase", "kraken"]),
        ..market(BTC, "BTC-USD", AssetClass::Crypto, Schedule::AlwaysOpen, 1_000)
    }
}

/// US 500 on December and March E-minis, from venue0 and venue1, which map both, and venue2, which maps December.
fn us500() -> MarketSpec {
    let start = common::start();
    MarketSpec {
        contracts: vec![contract("ESZ6", start - 90 * DAY_MS), contract("ESH7", start + 3_600_000)],
        spread_tiers: tenths(&[(Some(1_000_000), 10), (Some(5_000_000), 20), (None, 50)]),
        markout_floor_bps: Some(f("1")),
        min_level_distance_bps: Some(25),
        sources: vec![
            mapping("venue0", &["ESZ6", "ESH7"]),
            mapping("venue1", &["ESZ6", "ESH7"]),
            mapping("venue2", &["ESZ6"]),
        ],
        ..market(US500, "US500", AssetClass::Index, Schedule::AlwaysOpen, 500)
    }
}

fn contract(name: &str, from: Millis) -> FuturesContract {
    FuturesContract { contract: name.into(), from: chrono::DateTime::from_timestamp_millis(from).expect("in range") }
}

/// Spot sources by name, each quoting BTC-USD.
fn named(names: &[&str]) -> Vec<ListedSource> {
    names
        .iter()
        .map(|name| ListedSource { name: (*name).into(), product: "BTC-USD".into(), contracts: BTreeMap::new() })
        .collect()
}

/// A futures source quoting the E-mini `contracts`, each under its own code.
fn mapping(name: &str, contracts: &[&str]) -> ListedSource {
    let contracts = contracts.iter().map(|contract| ((*contract).into(), (*contract).into())).collect();
    ListedSource { name: name.into(), product: "ES".into(), contracts }
}

/// One quote from each of `sources` for `contract` at `mid`, stamped now.
fn futures_prices(h: &mut Harness, sources: &[&str], contract: &str, mid: &str) -> Vec<Event> {
    let quotes = sources
        .iter()
        .map(|source| SourceQuote { contract: Some(contract.into()), ..quote(source, mid, h.ts) })
        .collect();
    h.cmd(Command::Prices { market: US500, quotes })
}

/// The reasons `events` refuse quotes for.
fn refusals(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::PricesRejected { reason, .. } => Some(reason.clone()),
            _ => None,
        })
        .collect()
}

/// The sources `market` holds a quote from, for the contract it prices from.
fn held(h: &Harness, market: MarketId) -> Vec<String> {
    h.engine.markets()[&market].quotes.keys().cloned().collect()
}

fn rejected(events: &[Event], reason: &str) {
    assert!(matches!(events.last(), Some(Event::AdminRejected { reason: r }) if r.contains(reason)), "{events:?}");
}
