//! A notice that drops an underlying from the binary parameters while its strikes are listed, and a reduce-only
//! underlying, as `GET /v1/binaries` and the `binary_vol_stale` alert read them.
//!
//! 1. ETH-USD's level is set and its ladders list; a notice then drops ETH, which applies a week on. The strikes
//!    stay quotable under the model they were listed with: the read shows ETH unnamed with its level, its range and
//!    its trading strikes, and the alert watches it.
//! 2. A level set for the dropped underlying is taken. Once it passes the series' staleness the strikes refuse
//!    orders with `stale_level`, and the alert fires for ETH although the parameters name it no longer.
//! 3. A reduce-only underlying, and every market reduce-only, show its strikes as taking sales only, with prices and
//!    no capacity.
//! 4. Before `V107` the alert watches nothing.

use engine_core::command::AdminCommand;
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;

use super::*;
use crate::sequencer::alerts::binary_vol::watched;

/// ETH-USD's level set by the operator at `bps`.
async fn set_eth(operator: &Operator, node: &Node, bps: i64) {
    set_level_of(operator, node, ETH, bps).await;
}

async fn set_level_of(operator: &Operator, node: &Node, underlying: MarketId, bps: i64) {
    let command = AdminCommand::SetBinaryVol(VolChange { underlying, level_bps: bps });
    let events = operator.send(node, command).await.unwrap();
    assert_eq!(events.first(), Some(&Event::AdminApplied), "{events:?}");
}

/// ETH-USD's entry in `view`.
fn eth(view: &Value) -> &Value {
    view["underlyings"].as_array().unwrap().iter().find(|u| u["market"] == ETH).unwrap()
}

/// The strikes of ETH-USD in `view`.
fn eth_strikes(view: &Value) -> Vec<Value> {
    eth(view)["expiries"].as_array().unwrap().iter().flat_map(|e| e["strikes"].as_array().unwrap().clone()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_binary_options_of_a_dropped_underlying_stay_read_and_watched_and_reduce_only_takes_sales() {
    let (node, _genesis) = binary_node("binary-options-dropped").await;
    let operator = Operator::serving(&node).await;
    price(&node, BTC, "100000").await;
    price(&node, ETH, "3500").await;

    // 1. ETH's ladders list, a notice drops ETH, and it applies a week on with ETH's strikes still listed.
    set_eth(&operator, &node, LEVEL_BPS).await;
    set_level_of(&operator, &node, BTC, LEVEL_BPS).await;
    let btc_before = node.get("/v1/binaries").await;
    let listed =
        |view: &Value| view["underlyings"].as_array().unwrap().iter().find(|u| u["market"] == BTC).unwrap().clone();
    let older = listed(&btc_before)["volatility"]["staleness_ms"].as_i64().unwrap();
    let full: ProtocolParams = node.state.query(|engine| engine.params().cloned().unwrap()).await.unwrap();
    let mut btc_only = (*full.binaries).clone().unwrap();
    btc_only.underlyings.retain(|terms| terms.market == BTC);
    // BTC's staleness is raised too, which its series listed before keep the shorter of.
    btc_only.underlyings[0].staleness_ms = older * 3 / 2;
    let at = node.clock.now_ms() + NOTICE_MS;
    let notice = ParamsNotice { binaries: Some(Box::new(btc_only.clone())), effective_at: at, ..Default::default() };
    operator.applies(&node, AdminCommand::AnnounceParams(notice)).await;
    node.move_time((NOTICE_MS - 2 * MINUTE_MS) as u64).await;
    price(&node, ETH, "3500").await;
    price(&node, BTC, "100000").await;
    set_eth(&operator, &node, LEVEL_BPS).await;
    set_level_of(&operator, &node, BTC, LEVEL_BPS).await;
    node.move_time(2 * MINUTE_MS as u64).await;
    price(&node, ETH, "3500").await;
    price(&node, BTC, "100000").await;
    operator.applies(&node, AdminCommand::SetParams(ProtocolParams { binaries: Some(btc_only).into(), ..full })).await;
    set_eth(&operator, &node, LEVEL_BPS + 50).await;
    let view = node.get("/v1/binaries").await;
    assert_eq!(eth(&view)["named"], false, "{view}");
    assert_eq!(eth(&view)["volatility"]["level_bps"], LEVEL_BPS + 50, "a dropped underlying shows its level: {view}");
    assert_eq!(eth(&view)["volatility"]["staleness_ms"], 900_000, "{view}");
    assert_eq!(eth(&view)["volatility"]["shortest_staleness_ms"], 900_000, "{view}");
    let btc = listed(&view);
    assert_eq!(btc["volatility"]["staleness_ms"], older * 3 / 2, "the terms now in force: {view}");
    assert_eq!(btc["volatility"]["shortest_staleness_ms"], older, "the series listed before stop at the older: {view}");
    assert_eq!(eth(&view)["volatility"]["prices"], true, "{view}");
    assert_eq!(eth(&view)["vol_range"], json!({"min_bps": LEVEL_BPS - 25, "max_bps": LEVEL_BPS + 75}), "{view}");
    let strikes = eth_strikes(&view);
    assert!(strikes.len() > 5, "ETH's listed strikes stay: {view}");
    assert!(strikes.iter().all(|s| s["tradable"] == true && s.get("capacity").is_some()), "{view}");
    let (stale, priced) = node.state.query(watched).await.unwrap();
    assert!(priced.contains(&ETH) && !stale.contains(&ETH), "{stale:?} {priced:?}");

    // 2. Past its staleness the level stops pricing: the strikes say so and the alert watches ETH.
    node.move_time(901_000).await;
    price(&node, ETH, "3500").await;
    let view = node.get("/v1/binaries").await;
    assert_eq!(eth(&view)["volatility"]["prices"], false, "{view}");
    assert!(eth_strikes(&view).iter().all(|s| s["tradable"] == false && s["reason"] == "stale_level"), "{view}");
    let (stale, _) = node.state.query(watched).await.unwrap();
    assert!(stale.contains(&ETH), "a dropped underlying with listed strikes keeps its alert: {stale:?}");
    set_eth(&operator, &node, LEVEL_BPS + 100).await;
    let view = node.get("/v1/binaries").await;
    assert!(eth_strikes(&view).iter().all(|s| s["tradable"] == true), "a level set after the drop prices again");
    let (stale, priced) = node.state.query(watched).await.unwrap();
    assert!(priced.contains(&ETH) && !stale.contains(&ETH), "{stale:?} {priced:?}");

    // 3. A reduce-only underlying and a reduce-only market-wide switch each show the strikes as sales only.
    for market in [Some(ETH), None] {
        operator.applies(&node, AdminCommand::SetReduceOnly { market, reduce_only: true }).await;
        let view = node.get("/v1/binaries").await;
        for strike in eth_strikes(&view) {
            assert_eq!((&strike["tradable"], &strike["reason"]), (&json!(false), &json!("reduce_only")), "{strike}");
            assert!(strike.get("capacity").is_none() && strike.get("yes").is_some(), "sales only: {strike}");
        }
        operator.applies(&node, AdminCommand::SetReduceOnly { market, reduce_only: false }).await;
        let view = node.get("/v1/binaries").await;
        assert!(eth_strikes(&view).iter().all(|s| s["tradable"] == true && s.get("capacity").is_some()), "{view}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_binary_levels_alert_watches_nothing_before_v107() {
    let genesis = crate::test_support::dev_config().genesis;
    let before = Node::start_from("binary-alert-v106", true, true, false, &genesis, ProtocolVersion::V106).await;
    let (stale, priced) = before.state.query(watched).await.unwrap();
    assert!(stale.is_empty() && priced.is_empty(), "{stale:?} {priced:?}");
    let (now, _) = binary_node("binary-alert-latest").await;
    let (stale, _) = now.state.query(watched).await.unwrap();
    assert_eq!(stale, [BTC, ETH].into(), "the dev genesis names both with no level set");
}
