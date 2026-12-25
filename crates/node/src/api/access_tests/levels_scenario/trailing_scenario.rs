//! The `V96` dev scenario: trailing stops on a dev node, through the signed order and levels routes, the
//! account read, the history, the public log's replay and a restart, on deterministic time with
//! BTC-USD's index starting at 100,000. BTC's minimum level distance is 30 bps and a fresh wallet's close
//! pays its 2 bp first band, so a long closes at the index less 2 bps.
//!
//! 1. A opens a long naming a trail of 100 bps; a trail under 30 bps, and one whose first stop is inside
//!    30 bps of its closing price, are refused.
//! 2. The index rises to 101,000 and 102,000 and eases between them: the stop follows each high and holds
//!    on the pullback.
//! 3. A price whose closing price reaches the stop fills the whole position at that closing price.
//! 4. B's resting buy limit names a trail that attaches at its fill, and C moves its trail by request:
//!    naming the same trail keeps it, another starts again, and a stop loss replaces it.
//! 5. The history and the public log replay to the same state; a restarted node recovers each stop where
//!    it stood, and B's fires on the first price after the restart that reaches it.

use engine_core::levels::{LevelKind, LevelsRemoved, PositionLevels, Trail};
use engine_core::types::MarketId;
use tokio::time::sleep;

use super::super::earned_leverage::wait;
use super::super::levels::{levels, market, of_type, order, set_levels};
use super::super::spreads::price;
use super::super::*;
use super::{
    accepted, fill_of, fired, fixed, history, id, levels_node, listed, read, restart, serve_history, triggered,
};

const BTC: MarketId = 1;
/// Past BTC's one-minute move window, so the next price is measured from itself and raises no stress.
const PAST_THE_MOVE_WINDOW_MS: u64 = 70_000;

/// `bps` as the trail a request or an order names.
fn trail(bps: i64) -> PositionLevels {
    PositionLevels { trail: Some(Trail::named(bps)), ..levels(None, None) }
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_trailing_stops_follow_the_index_and_close_at_the_closing_price() {
    let (mut node, genesis) = levels_node("trailing-dev-scenario").await;
    let wallets: [SigningKey; 3] = std::array::from_fn(|n| key(0xa1 + u8::try_from(n).unwrap()));
    for wallet in &wallets {
        node.onboard(wallet).await;
    }
    let [a, b, c] = &wallets;

    // 1. A opens 1 BTC with a trail of 100 bps: its first stop is 99,000. Its closing price is 99,980.
    price(&node, BTC, "100000").await;
    let events = accepted(order(&node, a, BTC, Side::Buy, "1", market("100000"), trail(100)).await);
    assert_eq!(of_type(&events, "position_levels_set").len(), 1, "{events}");
    let stop = |bps: i64, stop: &str| json!({ "1": { "trail_bps": bps, "trailing_stop": stop } });
    assert_eq!(read(&node, a).await["levels"], stop(100, "99000"));
    let out_of_range = json!({ "kind": "trail_out_of_range", "bps": 20, "min_bps": 30, "max_bps": 5000 });
    let events = accepted(set_levels(&node, a, a, BTC, trail(20)).await);
    assert_eq!((&events[0]["type"], &events[0]["reason"]), (&json!("order_rejected"), &out_of_range), "{events}");
    let too_close =
        json!({ "kind": "level_too_close", "level": "99700", "min_distance_bps": 30, "reference": "99980" });
    let events = accepted(set_levels(&node, a, a, BTC, trail(30)).await);
    assert_eq!((&events[0]["type"], &events[0]["reason"]), (&json!("order_rejected"), &too_close), "{events}");
    assert_eq!(read(&node, a).await["levels"], stop(100, "99000"));

    // 2. The stop follows the highs and holds on the pullback.
    for (mid, expected) in [("101000", "99990"), ("100500", "99990"), ("102000", "100980")] {
        wait(&node, PAST_THE_MOVE_WINDOW_MS).await;
        assert!(!fired(&price(&node, BTC, mid).await));
        assert_eq!(read(&node, a).await["levels"], stop(100, expected), "at {mid}");
    }

    // 3. At 100,980 the closing price, 100,959.804, is below the stop: the whole position fills there.
    wait(&node, PAST_THE_MOVE_WINDOW_MS).await;
    let events = price(&node, BTC, "100980").await;
    let fill = fill_of(&events, a);
    assert_eq!((fill.qty, fill.price, fill.position), (fixed("1"), fixed("100959.804"), Fixed::ZERO), "{events:?}");
    assert!(events.contains(&triggered(a, BTC, LevelKind::StopLoss, "100980", fill.order_id)), "{events:?}");
    let gone = Event::PositionLevelsRemoved {
        account: id(a),
        market: BTC,
        take_profit: None,
        stop_loss: None,
        trail_bps: Some(100),
        guaranteed_stop: false,
        reason: LevelsRemoved::StopLoss,
    };
    assert!(events.contains(&gone), "{events:?}");
    assert!(read(&node, a).await.get("levels").is_none());

    // 4. B rests a buy limit at 99,000 naming a trail of 100 bps, which attaches when the index falls to
    // 98,900 and fills it: the stop is 97,911, and follows the index up to 99,500 as 98,505.
    wait(&node, PAST_THE_MOVE_WINDOW_MS).await;
    price(&node, BTC, "100000").await;
    let limit = OrderKind::Limit { price: Fixed::from_int(99_000) };
    accepted(order(&node, b, BTC, Side::Buy, "1", limit, trail(100)).await);
    assert_eq!(read(&node, b).await["orders"].as_object().unwrap().values().next().unwrap()["trail_bps"], 100);
    wait(&node, PAST_THE_MOVE_WINDOW_MS).await;
    let events = price(&node, BTC, "98900").await;
    assert_eq!(fill_of(&events, b).position, Fixed::ONE, "{events:?}");
    assert_eq!(read(&node, b).await["levels"], stop(100, "97911"));
    wait(&node, PAST_THE_MOVE_WINDOW_MS).await;
    price(&node, BTC, "99500").await;
    assert_eq!(read(&node, b).await["levels"], stop(100, "98505"));

    // C opens at 99,500 and trails 200 bps: 97,510. At 100,000 it is 98,000; naming 200 again leaves it, 300
    // starts again from the index, 97,000, and a stop loss at 97,000 replaces the trail.
    accepted(order(&node, c, BTC, Side::Buy, "1", market("99500"), levels(None, None)).await);
    accepted(set_levels(&node, c, c, BTC, trail(200)).await);
    assert_eq!(read(&node, c).await["levels"], stop(200, "97510"));
    wait(&node, PAST_THE_MOVE_WINDOW_MS).await;
    price(&node, BTC, "100000").await;
    accepted(set_levels(&node, c, c, BTC, trail(200)).await);
    assert_eq!(read(&node, c).await["levels"], stop(200, "98000"));
    accepted(set_levels(&node, c, c, BTC, trail(300)).await);
    assert_eq!(read(&node, c).await["levels"], stop(300, "97000"));
    accepted(set_levels(&node, c, c, BTC, levels(None, Some("97000"))).await);
    assert_eq!(read(&node, c).await["levels"], json!({ "1": { "stop_loss": "97000" } }));
    assert_eq!(listed(&node, BTC).await["stress_level"], 0);

    // 5. The history names the trail; the public log replays to the same state and the restarted node to
    // the same root, and B's stop, recovered at 99,000 from the high of 100,000, follows a new high and then fires.
    serve_history(&mut node).await;
    let set = history(&node, a, "position_levels_set").await;
    assert_eq!(set.iter().map(|event| event["trail_bps"].clone()).collect::<Vec<_>>(), [json!(100)]);
    let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: VAULT };
    let signer = AccountId(EnclaveKey::test_key().address());
    node.replays_unit_by_unit();
    let mut replayed = replay_with_signer(&node.entries(), domain, signer).unwrap().engine;
    let live = node.state.query(|engine| engine.markets()[&BTC].trail_peaks.clone()).await.unwrap();
    assert_eq!(live, replayed.markets()[&BTC].trail_peaks);
    let accounts: Vec<AccountId> = wallets.iter().map(id).collect();
    let live_accounts = accounts.clone();
    let held =
        node.state.query(move |e| live_accounts.iter().map(|id| e.accounts()[id].levels.clone()).collect::<Vec<_>>());
    let held = held.await.unwrap();
    assert_eq!(held, accounts.iter().map(|id| replayed.accounts()[id].levels.clone()).collect::<Vec<_>>());
    let root = restart(&mut node, &genesis).await;
    assert_eq!(root, replayed.state_root());
    assert_eq!(read(&node, b).await["levels"], stop(100, "99000"));
    wait(&node, PAST_THE_MOVE_WINDOW_MS).await;
    price(&node, BTC, "100500").await;
    assert_eq!(read(&node, b).await["levels"], stop(100, "99495"));
    wait(&node, PAST_THE_MOVE_WINDOW_MS).await;
    let events = price(&node, BTC, "99490").await;
    let fill = fill_of(&events, b);
    assert!(events.contains(&triggered(b, BTC, LevelKind::StopLoss, "99495", fill.order_id)), "{events:?}");
    sleep(Duration::from_millis(1)).await;
}
