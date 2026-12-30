//! The `binary_vol_stale` episodes a start resolves for every underlying the parameters no longer name.
//!
//! BTC-USD and EUR-USD are named with no level ever set, and ETH-USD's level is set just before a notice drops
//! ETH-USD and EUR-USD, so ETH's ladders are listed when it applies. Once ETH's last series has settled, a node that
//! started after it resolves both episodes, though EUR-USD never had a level.

use engine_core::binary::BinaryParams;
use engine_core::command::AdminCommand;
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::params::ProtocolParams;

use super::*;
use crate::sequencer::alerts::binary_vol::{resolved_at_start, watched};

const EUR: MarketId = 10;

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_binary_vol_episodes_of_dropped_underlyings_resolve_after_a_start() {
    let (node, _genesis) = binary_node("binary-options-retired").await;
    let operator = Operator::serving(&node).await;
    price(&node, BTC, "100000").await;
    price(&node, ETH, "3500").await;
    let full: ProtocolParams = node.state.query(|engine| engine.params().cloned().unwrap()).await.unwrap();

    // A notice names EUR-USD as well, which applies a week on: BTC, ETH and EUR-USD have no level, so all page.
    let mut three = (*full.binaries).clone().unwrap();
    let mut third = three.underlyings.iter().find(|terms| terms.market == ETH).unwrap().clone();
    third.market = EUR;
    three.underlyings.push(third);
    let at = announce(&node, &operator, &three).await;
    wait_until(&node, at).await;
    price(&node, BTC, "100000").await;
    price(&node, ETH, "3500").await;
    apply(&operator, &node, &full, &three).await;
    let (stale, priced) = node.state.query(watched).await.unwrap();
    assert_eq!((stale, priced), ([BTC, ETH, EUR].into(), Default::default()), "each pages");

    // A second notice drops ETH and EUR-USD. ETH's level is set shortly before it applies, which lists its ladders.
    let mut btc_only = three.clone();
    btc_only.underlyings.retain(|terms| terms.market == BTC);
    let at = announce(&node, &operator, &btc_only).await;
    wait_until(&node, at - 2 * MINUTE_MS).await;
    price(&node, BTC, "100000").await;
    price(&node, ETH, "3500").await;
    let events = operator.send(&node, AdminCommand::SetBinaryVol(VolChange { underlying: ETH, level_bps: LEVEL_BPS }));
    assert!(events.await.unwrap().len() > 10, "ETH's ladders list");
    wait_until(&node, at).await;
    price(&node, BTC, "100000").await;
    price(&node, ETH, "3500").await;
    apply(&operator, &node, &full, &btc_only).await;
    let (stale, priced) = node.state.query(watched).await.unwrap();
    assert_eq!((stale, priced), ([BTC].into(), [ETH].into()), "ETH's listed series keep it watched");

    // Past ETH's last expiry its series settle void, and a start resolves the episodes of ETH and EUR-USD alone.
    let view = node.get("/v1/binaries").await;
    let eth = view["underlyings"].as_array().unwrap().iter().find(|u| u["market"] == ETH).unwrap();
    let last = eth["expiries"].as_array().unwrap().iter().map(|e| e["expiry_ms"].as_i64().unwrap()).max().unwrap();
    wait_until(&node, last + MINUTE_MS).await;
    tick(&node, 0).await;
    let (stale, priced) = node.state.query(watched).await.unwrap();
    assert!(stale == [BTC].into() && priced.is_empty(), "{stale:?} {priced:?}");
    let resolved = node.state.query(resolved_at_start).await.unwrap();
    for market in [ETH, EUR] {
        assert!(resolved.contains(&format!("binary_vol_stale{{market={market}}}")), "{market}: {resolved:?}");
    }
    assert!(!resolved.contains(&format!("binary_vol_stale{{market={BTC}}}")), "{resolved:?}");
}

/// A notice for `binaries` that applies a week on, which it gives the time of.
async fn announce(node: &Node, operator: &Operator, binaries: &BinaryParams) -> i64 {
    let at = node.clock.now_ms() + NOTICE_MS;
    let notice = ParamsNotice { binaries: Some(Box::new(binaries.clone())), effective_at: at, ..Default::default() };
    operator.applies(node, AdminCommand::AnnounceParams(notice)).await;
    at
}

async fn apply(operator: &Operator, node: &Node, full: &ProtocolParams, binaries: &BinaryParams) {
    let params = ProtocolParams { binaries: Some(binaries.clone()).into(), ..full.clone() };
    operator.applies(node, AdminCommand::SetParams(params)).await;
}
