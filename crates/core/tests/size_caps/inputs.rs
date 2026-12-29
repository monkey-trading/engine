//! The caps on what a command carries in: a price's quotes, sources and contracts, the sources a market holds, the
//! benchmark names kept, a custody or staking reference and a corporate action's id, each refused past its cap
//! naming it and echoing none of the input.

use std::collections::BTreeSet;

use engine_core::benchmark::{BenchmarkBatch, BenchmarkRate, MAX_BENCHMARK_RATES};
use engine_core::bounds::{
    MAX_BENCHMARK_NAME_BYTES, MAX_BENCHMARK_NAMES, MAX_CORPORATE_ID_BYTES, MAX_QUOTE_SOURCES, MAX_REFERENCE_BYTES,
    MAX_SOURCE_NAME_BYTES,
};
use engine_core::command::{AdminCommand, Command};
use engine_core::corporate::{Adjustment, CorporateAction};
use engine_core::deposits::{DepositBeneficiary, DepositReceipt};
use engine_core::eip712::B256;
use engine_core::emissions::TokenUnits;
use engine_core::event::Event;
use engine_core::protocol::ProtocolVersion;

use crate::common::toxicity::v54_params;
use crate::common::weekend::globex;
use crate::common::{BTC, acct, f, quote};
use crate::harness;

#[test]
fn a_price_past_a_cap_stores_none_of_its_quotes() {
    let mut h = harness(ProtocolVersion::LATEST);
    let held = h.engine.markets()[&BTC].quotes.clone();
    let many: Vec<_> = (0..=MAX_QUOTE_SOURCES).map(|n| quote(&format!("venue-{n}"), "50000", h.ts)).collect();
    let long = vec![quote(&"S".repeat(MAX_SOURCE_NAME_BYTES + 1), "50000", h.ts)];
    for (quotes, reason) in [
        (many, format!("more than {MAX_QUOTE_SOURCES} quotes in a price")),
        (long, format!("a quote source's name is over {MAX_SOURCE_NAME_BYTES} bytes")),
    ] {
        let events = h.cmd(Command::Prices { market: BTC, quotes });
        assert!(events.contains(&Event::PricesRejected { market: BTC, reason: reason.clone() }), "{events:?}");
        assert!(!serde_json::to_string(&events).unwrap().contains("SSSS"), "{reason}");
        assert_eq!(h.engine.markets()[&BTC].quotes, held);
    }
}

#[test]
fn a_market_holds_quotes_from_at_most_its_cap_of_sources() {
    // From `V122` a market whose listing names its sources holds quotes from them alone, at most the cap; one listed
    // before takes any source until a relisting names them.
    let mut h = harness(ProtocolVersion::V121);
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST });
    let held = h.engine.markets()[&BTC].quotes.len();
    let fill: Vec<_> = (held..MAX_QUOTE_SOURCES).map(|n| quote(&format!("venue-{n}"), "50000", h.ts)).collect();
    h.cmd(Command::Prices { market: BTC, quotes: fill });
    assert_eq!(h.engine.markets()[&BTC].quotes.len(), MAX_QUOTE_SOURCES);
    let events = h.cmd(Command::Prices { market: BTC, quotes: vec![quote("one-too-many", "50000", h.ts)] });
    let reason = format!("a market holds quotes from at most {MAX_QUOTE_SOURCES} sources a contract");
    assert!(events.contains(&Event::PricesRejected { market: BTC, reason }), "{events:?}");
    assert!(!h.engine.markets()[&BTC].quotes.contains_key("one-too-many"));
    // Once the held quotes are past the freshness window they never count again, and a new source takes a place.
    h.advance(h.engine.markets()[&BTC].spec.price_rules.max_age_ms + 1);
    let events = h.cmd(Command::Prices { market: BTC, quotes: vec![quote("replacement", "50000", h.ts)] });
    assert!(!events.iter().any(|event| matches!(event, Event::PricesRejected { .. })), "{events:?}");
    assert!(h.engine.markets()[&BTC].quotes.contains_key("replacement"));
    assert!(h.engine.markets()[&BTC].quotes.len() <= MAX_QUOTE_SOURCES);
}

#[test]
fn the_widest_reference_the_engine_builds_is_within_the_cap() {
    // A deposit receipt's reference, the longest: a retry of a screening carries it as its `chain_ref`.
    let receipt = DepositReceipt {
        block: u64::MAX,
        block_hash: B256::repeat_byte(0xff),
        tx_hash: B256::repeat_byte(0xff),
        log_index: u64::MAX,
        transaction_deposit_index: u64::MAX,
        deposit_id: u64::MAX,
        beneficiary: DepositBeneficiary::House,
        amount: f("1"),
        event: None,
    };
    assert!(receipt.reference().len() <= MAX_REFERENCE_BYTES, "{} bytes", receipt.reference().len());
    assert!(receipt.transaction_reference().len() <= MAX_REFERENCE_BYTES);
}

#[test]
fn a_reference_past_its_cap_is_refused_before_the_command_acts() {
    let mut h = harness(ProtocolVersion::LATEST);
    let chain_ref = format!("ECHO{}", "0".repeat(MAX_REFERENCE_BYTES));
    let stake =
        Command::Stake { account: acct(1), amount: TokenUnits(1), block: 1, chain_ref: chain_ref.clone(), input: None };
    let events = h.cmd(stake);
    let reason = format!("a chain mirror's reference is over {MAX_REFERENCE_BYTES} bytes");
    assert_eq!(events, [Event::InputRefused { reason }]);
    let events = h.cmd(Command::Deposit { account: acct(1), amount: f("100"), chain_ref });
    let reason = format!("a custody reference is over {MAX_REFERENCE_BYTES} bytes");
    assert_eq!(events, [Event::InputRefused { reason }]);
    assert!(!h.engine.accounts().contains_key(&acct(1)));
}

#[test]
fn the_engine_keeps_at_most_its_cap_of_benchmark_observations() {
    let mut h = harness(ProtocolVersion::LATEST);
    // The cap's worth kept for SOFR, dated after today, as a catch-up far behind could keep them.
    let today = chrono::DateTime::from_timestamp_millis(h.ts).expect("in range").date_naive();
    let dated = |n: i64| (today + chrono::Duration::days(n)).to_string();
    let kept: serde_json::Map<String, serde_json::Value> =
        (1..=MAX_BENCHMARK_RATES as i64).map(|n| (dated(n), serde_json::json!("0.043"))).collect();
    let mut state = serde_json::to_value(&h.engine).expect("the engine encodes");
    state["benchmark_history"] = serde_json::json!({ "SOFR": kept });
    h.engine = serde_json::from_value(state).expect("and decodes");
    let events = h.operate(AdminCommand::SetBenchmarkRate { benchmark: "SOFR".into(), annual_bps: 430 });
    let reason = format!("more than {MAX_BENCHMARK_RATES} benchmark observations kept");
    assert_eq!(events, [Event::AdminRejected { reason }]);
}

#[test]
fn the_engine_keeps_at_most_its_cap_of_benchmark_names() {
    let mut h = harness(ProtocolVersion::LATEST);
    let kept = h.engine.benchmark_history().len();
    for n in kept..MAX_BENCHMARK_NAMES {
        let events = h.operate(AdminCommand::SetBenchmarkRate { benchmark: format!("B{n}"), annual_bps: 100 });
        assert_eq!(events, [Event::AdminApplied]);
    }
    let events = h.operate(AdminCommand::SetBenchmarkRate { benchmark: "ONE-MORE".into(), annual_bps: 100 });
    let reason = format!("more than {MAX_BENCHMARK_NAMES} benchmark names kept");
    assert_eq!(events, [Event::AdminRejected { reason }]);
    let long = "B".repeat(MAX_BENCHMARK_NAME_BYTES + 1);
    let events = h.operate(AdminCommand::SetBenchmarkRate { benchmark: long, annual_bps: 100 });
    let reason = format!("a benchmark's name is over {MAX_BENCHMARK_NAME_BYTES} bytes");
    assert_eq!(events, [Event::AdminRejected { reason }]);
}

#[test]
fn a_dated_batch_past_the_names_or_observations_kept_is_refused_storing_none_of_it() {
    let mut h = harness(ProtocolVersion::LATEST);
    let as_of = h.engine.benchmark_date(h.ts);
    let rate =
        |benchmark: &str| BenchmarkRate { benchmark: benchmark.into(), effective_date: as_of, annual_rate: f("0.043") };
    let financed: BTreeSet<String> = h.engine.markets().values().map(|m| m.spec.financing.benchmark.clone()).collect();
    let batch = |rates: Vec<BenchmarkRate>| {
        let mut checked = financed.clone();
        checked.extend(rates.iter().map(|rate| rate.benchmark.clone()));
        AdminCommand::SetBenchmarkRates(BenchmarkBatch { as_of, checked, rates })
    };
    // The cap's worth of names kept, and a batch naming one more.
    for n in h.engine.benchmark_history().len()..MAX_BENCHMARK_NAMES {
        let events = h.operate(AdminCommand::SetBenchmarkRate { benchmark: format!("B{n}"), annual_bps: 430 });
        assert_eq!(events, [Event::AdminApplied]);
    }
    let names = batch(vec![rate("SOFR"), rate("ONE-MORE")]);
    let reason = format!("more than {MAX_BENCHMARK_NAMES} benchmark names kept");
    assert_eq!(h.operate(names).last(), Some(&Event::AdminRejected { reason }));
    assert!(!h.engine.benchmark_history().contains_key("ONE-MORE"));
    // The cap's worth of observations kept for SOFR, dated after today, and a batch adding today's.
    let dated = |n: i64| (as_of + chrono::Duration::days(n)).to_string();
    let kept: serde_json::Map<String, serde_json::Value> =
        (1..=MAX_BENCHMARK_RATES as i64).map(|n| (dated(n), serde_json::json!("0.043"))).collect();
    let mut state = serde_json::to_value(&h.engine).expect("the engine encodes");
    state["benchmark_history"] = serde_json::json!({ "SOFR": kept });
    h.engine = serde_json::from_value(state).expect("and decodes");
    let reason = format!("more than {MAX_BENCHMARK_RATES} benchmark observations kept");
    assert_eq!(h.operate(batch(vec![rate("SOFR")])).last(), Some(&Event::AdminRejected { reason }));
    assert!(!h.engine.benchmark_history()["SOFR"].contains_key(&as_of));
}

#[test]
fn a_corporate_action_id_past_its_cap_is_refused() {
    let mut h = harness(ProtocolVersion::LATEST);
    let action = CorporateAction {
        id: "I".repeat(MAX_CORPORATE_ID_BYTES + 1),
        market: crate::common::AAPL,
        previous_close: h.ts + 86_400_000,
        ex_open: h.ts + 2 * 86_400_000,
        adjustment: Adjustment::Split { new_units: 2, old_units: 1 },
    };
    let events = h.operate(AdminCommand::ScheduleCorporateAction(action));
    let reason = format!("a corporate action's id is over {MAX_CORPORATE_ID_BYTES} bytes");
    assert_eq!(events, [Event::AdminRejected { reason }]);
}

#[test]
fn the_ceiling_registry_holds_entries_for_at_most_the_market_cap() {
    use engine_core::market::MAX_LISTED_MARKETS;
    use engine_core::operator_bounds::NOTICE_MS;
    use engine_core::params::ProtocolParams;

    let base = harness(ProtocolVersion::LATEST).engine.close_spread_ceilings().expect("adopted").len();
    let extra: Vec<u32> = (1_000..).take(MAX_LISTED_MARKETS - base).collect();
    let params = ProtocolParams { volume_tiers: engine_core::volume_tier::launch_volume_tiers(), ..v54_params() };
    let mut h =
        crate::common::weekend::genesis_listing(ProtocolVersion::LATEST, globex(vec![]), (0, 0), params, &extra);
    assert_eq!(h.engine.close_spread_ceilings().expect("adopted").len(), MAX_LISTED_MARKETS);
    let effective_at = h.ts + NOTICE_MS;
    let reason = format!("the close-spread ceiling registry holds at most {MAX_LISTED_MARKETS} markets");
    let unlisted =
        AdminCommand::AdoptCloseSpreadCeiling { market: 9_000, max_close_spread_bps: 20, effective_at, listing: None };
    assert_eq!(h.operate(unlisted), [Event::AdminRejected { reason }]);
    // A market the registry holds may still lower its ceiling.
    let btc = h.engine.close_spread_ceilings().expect("adopted")[&BTC];
    let lowered = AdminCommand::AdoptCloseSpreadCeiling {
        market: BTC,
        max_close_spread_bps: btc - 1,
        effective_at,
        listing: None,
    };
    assert_eq!(h.operate(lowered), [Event::AdminApplied]);
}
