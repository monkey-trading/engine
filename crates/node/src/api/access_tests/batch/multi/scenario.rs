//! The `V101` dev scenario (#627): a multi-leg order through the signed order route, the preview route and the
//! public log, on deterministic time. The node's genesis names one crypto group, BTC-USD with ETH-USD, at 2.5%
//! bands and the earned leverage scenario's tier floors, so an account at tier 0 holds 5% against a lone
//! position and the group's credit against a hedge.
//!
//!  1. A, on about $20,000, is refused a lone $450k BTC-USD long for margin, and the BTC-USD/ETH-USD pair of
//!     $450k each fills as one order, on one nonce and one screening, in one group.
//!  2. An order whose ETH-USD leg slips, and one whose ETH-USD leg is past the house's capacity, are refused at
//!     that leg, naming its index and reason, and leave A's account and the house as they were, each having
//!     used its one nonce; an order over A's combined margin is refused as a whole.
//!  3. The preview reads the same order's fills, and its refusal as the order gives it.
//!  4. After the exchange closes, an order that adds an AAPL leg is refused at it, again leaving A as it was.
//!  5. A closes the pair in one reduce-only order sized past both positions, and holds nothing.
//!  6. The public log replays to the same state, and a restart recovers the root it replays to.

use engine_core::market::Tier;
use engine_core::portfolio::{GroupMember, OffsetGroup, PortfolioGrid};
use engine_core::types::MarketId;

use super::{leg, logged, multi_until, next_nonce, types};
use crate::api::access_tests::earned_leverage::{wait_until, withdraw};
use crate::api::access_tests::spreads::{order_events, price};
use crate::api::access_tests::*;
use crate::clock::Clock;

const BTC: MarketId = 1;
const ETH: MarketId = 2;
const AAPL: MarketId = 40;

/// The scenario's genesis: the dev genesis with the group, the bands and the tier floors above.
fn genesis() -> Genesis {
    let mut genesis = dev_config().genesis;
    let member = |market, loading: &str| GroupMember {
        market,
        loading: loading.parse().unwrap(),
        residual_shock_bps: 5,
        max_residual_shock_bps: 20,
    };
    let crypto = OffsetGroup {
        name: "crypto".into(),
        floor_share_bps: 1_000,
        max_floor_share_bps: 10_000,
        members: vec![member(BTC, "1"), member(ETH, "1.25")],
    };
    genesis.params.portfolio_grid = PortfolioGrid { groups: vec![crypto] }.into();
    for market in genesis.markets.iter_mut().filter(|market| [BTC, ETH].contains(&market.id)) {
        market.margin_tiers = vec![Tier { up_to: None, bps: 250 }];
    }
    let tiers = [(0, 500), (100_000, 200), (400_000, 0), (10_000_000, 0)];
    for (tier, (threshold, floor)) in genesis.params.volume_tiers.iter_mut().zip(tiers) {
        (tier.threshold, tier.day_divisor, tier.margin_floor_bps) = (Fixed::from_int(threshold), 1, floor);
    }
    genesis
}

/// The account `id` holds and the house's net asset value.
async fn standing(node: &Node, id: AccountId) -> (engine_core::account::Account, Fixed) {
    node.state.query(move |engine| (engine.accounts()[&id].clone(), engine.house_nav())).await.unwrap()
}

/// Posts `legs` as `client`'s next order, expiring a minute from the node's clock; the events it gives.
async fn post(node: &Node, client: &SigningKey, legs: Vec<engine_core::command::MultiLeg>, reduce_only: bool) -> Value {
    let nonce = next_nonce(node, client).await;
    let expires_at = node.clock.now_ms() + 60_000;
    let (status, events) =
        node.post("/v1/orders/multi", multi_until(client, client, nonce, legs, reduce_only, expires_at)).await;
    assert_eq!(status, StatusCode::OK, "{events}");
    events
}

/// `events`, the one refusal of a multi-leg order: its leg index and reason kind.
fn refusal(events: &Value) -> (Option<u64>, String) {
    assert_eq!(types(events), ["multi_order_rejected"], "{events}");
    (events[0]["leg"].as_u64(), events[0]["reason"]["kind"].as_str().unwrap().to_owned())
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_a_multi_leg_order_fills_every_leg_or_none() {
    let genesis = genesis();
    let mut node =
        Node::start_from("multi-order-dev-scenario", true, true, false, &genesis, ProtocolVersion::LATEST).await;
    let a = key(0xc1);
    let a_id = eip712::address(a.verifying_key());
    node.onboard(&a).await;
    price(&node, BTC, "100000").await;
    price(&node, ETH, "4000").await;
    let read = node.get(&format!("/v1/accounts/{a_id}")).await;
    let equity: Fixed = read["equity"].as_str().unwrap().parse().unwrap();
    let out = i64::try_from(equity.raw() / Fixed::ONE.raw()).unwrap() - 20_000;
    withdraw(&node, &a, out).await;

    // 1. The lone leg is refused for margin; the pair fills, on one nonce, screened once, in one group.
    let refused = order_events(&node, &a, BTC, Side::Buy, "4.5", "100000").await;
    assert_eq!(refused[0]["reason"]["kind"], "insufficient_margin", "{refused}");
    let pair = vec![leg(BTC, Side::Buy, "4.5", 100000), leg(ETH, Side::Sell, "112.5", 4000)];
    node.forget_decisions();
    let nonce = next_nonce(&node, &a).await;
    let screened = node.source.lock().unwrap().requests.len();
    let events = post(&node, &a, pair.clone(), false).await;
    assert_eq!(types(&events), ["multi_order_accepted", "fill", "fill"], "{events}");
    assert_eq!(node.source.lock().unwrap().requests.len(), screened + 1, "one screening request");
    assert_eq!(next_nonce(&node, &a).await, nonce + 1);
    assert_eq!(logged(&node).len(), 1);
    assert_eq!(events[0]["group"], logged(&node)[0], "{events}");
    let (held, _) = standing(&node, a_id).await;
    assert_eq!((held.position(BTC).qty, held.position(ETH).qty), ("4.5".parse().unwrap(), "-112.5".parse().unwrap()));

    // 2. Refusals name their leg, leave the account and the house as they were, and use one nonce each.
    let slipping = vec![leg(BTC, Side::Buy, "0.1", 100000), leg(ETH, Side::Sell, "1", 5000)];
    let beyond = vec![leg(BTC, Side::Buy, "0.1", 100000), leg(ETH, Side::Sell, "5000000", 4000)];
    let over = vec![leg(BTC, Side::Buy, "8", 100000), leg(ETH, Side::Sell, "1", 4000)];
    for (legs, expected) in [
        (slipping, (Some(1), "slippage")),
        (beyond, (Some(1), "house_capacity")),
        (over, (None, "insufficient_margin")),
    ] {
        let before = (standing(&node, a_id).await, next_nonce(&node, &a).await);
        let events = post(&node, &a, legs, false).await;
        assert_eq!(refusal(&events), (expected.0, expected.1.to_owned()), "{events}");
        assert_eq!((standing(&node, a_id).await, next_nonce(&node, &a).await), (before.0, before.1 + 1));
    }

    // 3. The preview reads the pair's fills as the order gave them, and an over-margin order's refusal as the
    // order gives it.
    let path = format!("/v1/accounts/{a_id}/preview/multi?legs={BTC}:buy:0.1,{ETH}:sell:2");
    let preview = node.get(&path).await;
    assert!(preview["refused"].is_null() && preview["legs"].as_array().unwrap().len() == 2, "{preview}");
    let path = format!("/v1/accounts/{a_id}/preview/multi?legs={BTC}:buy:8,{ETH}:sell:1");
    let preview = node.get(&path).await;
    assert_eq!(
        (preview["refused"]["leg"].as_u64(), preview["refused"]["reason"]["kind"].as_str()),
        (None, Some("insufficient_margin"))
    );

    // 4. Once the exchange has closed, a closed-market leg is refused at its index, leaving A as it was.
    wait_until(&node, NOW + 7 * 3_600_000).await;
    price(&node, BTC, "100000").await;
    price(&node, ETH, "4000").await;
    let before = (standing(&node, a_id).await, next_nonce(&node, &a).await);
    let closed = vec![leg(BTC, Side::Buy, "0.1", 100000), leg(AAPL, Side::Buy, "1", 200)];
    let events = post(&node, &a, closed, false).await;
    assert_eq!(refusal(&events), (Some(1), "market_closed".to_owned()), "{events}");
    assert_eq!((standing(&node, a_id).await, next_nonce(&node, &a).await), (before.0, before.1 + 1));

    // 5. One reduce-only order, sized past both positions, closes the pair.
    let closing = vec![leg(BTC, Side::Sell, "9", 100000), leg(ETH, Side::Buy, "900", 4000)];
    let events = post(&node, &a, closing, true).await;
    assert_eq!(types(&events), ["multi_order_accepted", "fill", "fill"], "{events}");
    let (held, _) = standing(&node, a_id).await;
    assert!(held.positions.is_empty(), "{held:?}");

    // 6. The public log replays to the same state, and a restart recovers the root it replays to.
    let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: VAULT };
    let signer = AccountId(EnclaveKey::test_key().address());
    node.replays_unit_by_unit();
    let mut replayed = replay_with_signer(&node.entries(), domain, signer).unwrap().engine;
    let live = standing(&node, a_id).await.0;
    assert_eq!(replayed.accounts()[&a_id], live);
    let policy = node.state.query(|engine| engine.access_policy().cloned()).await.unwrap();
    let (operator, clock, dir) = (node.state.operator, node.clock.clone(), node.dir.clone());
    let sequencer = node.tasks.remove(1);
    sequencer.abort();
    let _ = sequencer.await;
    drop(node);
    let cfg = crate::sequencer::SequencerConfig {
        access_policy: policy,
        chain_id: 31_337,
        vault: VAULT,
        operator,
        clock,
        genesis: crate::sequencer::genesis_commands(&genesis),
        ..sequencer_config(&dir, watch::channel(Manifest::default()).0)
    };
    let enclave = Arc::new(EnclaveKey::test_key());
    let mut recovered =
        Sequencer::recover(cfg, enclave, broadcast::channel(16).0, mpsc::unbounded_channel().0).unwrap();
    assert_eq!(recovered.state_root(), replayed.state_root());
}
