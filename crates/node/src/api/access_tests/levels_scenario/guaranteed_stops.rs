//! The `V97` and `V102` dev scenario: guaranteed stops on a dev node, through the signed order and levels routes, the
//! account, market and house reads and the public log's replay, on deterministic time with BTC-USD's index
//! starting at 100,000. The dev genesis's fixture offers BTC a 5 bp premium, a 100 bp minimum distance, a
//! 3,000 bp maximum distance and 7 and 15 times the minimum at stress levels 1 and 2, and WTI a 6 bp premium;
//! a fresh wallet's close of up to $500k pays BTC's 2 bp first band.
//!
//! 1. A and B each open 1 BTC with a stop loss at 98,000, A's guaranteed. A's premium on it, 49 USD, is
//!    held back from its free margin and counts in its initial requirement; B holds nothing back.
//! 2. A guaranteed stop 50 bp from the closing price and a guaranteed stop on a limit order are refused, naming why.
//! 3. A price at 90,000 fills B's stop at its closing price, 89,982, and A's at its level, 98,000, with
//!    no spread, A paying the premium and the house taking the 8,018 USD between the two.
//! 4. C's guaranteed stop, removed, pays nothing and releases its premium.
//! 5. W holds 1,000 WTI with a guaranteed stop at 68 over the weekend closure: while WTI is shut it cannot be
//!    set again or moved nearer, can move further, to 67, and the first price after the reopening, 60, fills
//!    it at 67.
//! 6. A guaranteed stop 40% below BTC's closing price is refused naming BTC's maximum distance, and one 25%
//!    below is set. E sets a guaranteed stop 10% below. A fast move of 4.5% takes BTC to stress level 2, whose
//!    minimum distance is 15 times 100 bp: D moving its stop to 10% is refused naming 1,500 bp, and to 16% is
//!    set. E's stop, inside 15% of the price now, is not checked again and fills at its level when the price
//!    falls through it.
//! 7. ETH's fixture adds 0.1 bp of premium for each bp of distance beyond the minimum: S's guaranteed stop 5% below
//!    ETH's closing price records a rate of about 45 bp, nine times the 5 bp base, held back as its premium, and
//!    a stop nearer, 23 bp beyond the minimum, records about 7 bp.
//! 8. The house state shows the worst-case shortfall of the stops held; the public log replays to the same
//!    accounts, and a restarted node reports the same levels.

use engine_core::types::MarketId;

use super::super::earned_leverage::{wait, wait_until};
use super::super::levels::{guaranteed, levels, market, of_type, order, set_levels};
use super::super::spreads::price;
use super::super::weekend_margin::{CLOSE, REOPEN, WTI};
use super::super::*;
use super::{accepted, fill_of, fixed, id, levels_node, read, restart};

const BTC: MarketId = 1;
const ETH: MarketId = 2;
/// Past BTC's one-minute move window, so the next price is measured from itself and raises no stress.
const PAST_THE_MOVE_WINDOW_MS: u64 = 70_000;

/// The initial requirement an account read shows.
fn initial_margin(read: &Value) -> Fixed {
    fixed(read["initial_margin"].as_str().expect("the read names its initial requirement"))
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_guaranteed_stops_fill_at_their_level_through_a_gap_and_charge_a_premium() {
    let (mut node, genesis) = levels_node("guaranteed-stops-dev-scenario").await;
    let wallets: [SigningKey; 7] = std::array::from_fn(|n| key(0xa1 + u8::try_from(n).unwrap()));
    for wallet in &wallets {
        node.onboard(wallet).await;
    }
    let [a, b, c, w, d, e, sloped] = &wallets;

    // 1. A and B open 1 BTC with a stop loss at 98,000, A's guaranteed: its premium, 5 bp of 98,000, is held
    // back from A's free margin and counts in its initial requirement.
    price(&node, BTC, "100000").await;
    let events = accepted(order(&node, a, BTC, Side::Buy, "1", market("100000"), guaranteed("98000")).await);
    assert_eq!(of_type(&events, "position_levels_set").len(), 1, "{events}");
    accepted(order(&node, b, BTC, Side::Buy, "1", market("100000"), levels(None, Some("98000"))).await);
    let (read_a, read_b) = (read(&node, a).await, read(&node, b).await);
    assert_eq!(read_a["levels"], json!({ "1": { "stop_loss": "98000", "guaranteed_stop": true } }), "{read_a}");
    assert_eq!(read_a["guaranteed_stops"], json!({ "1": "49" }), "{read_a}");
    assert!(read_b.get("guaranteed_stops").is_none(), "{read_b}");
    assert_eq!(initial_margin(&read_a) - initial_margin(&read_b), fixed("49"));
    assert_eq!(
        fixed(read_b["withdrawable"].as_str().unwrap()) - fixed(read_a["withdrawable"].as_str().unwrap()),
        fixed("49")
    );
    let market_read = super::levels_scenario::listed(&node, BTC).await;
    assert_eq!(
        market_read["guaranteed_stop"],
        json!({
            "premium_tenth_bps": 50,
            "min_distance_bps": 100,
            "gap_budget_bps": 1000,
            "cap_bps": 2000,
            "max_distance_bps": 3000,
            "stress_multiples": { "level_1_bps": 70000, "level_2_bps": 150000 }
        })
    );
    let state = node.get("/v1/house/state").await;
    assert!(fixed(state["guaranteed_stops"]["worst_case"].as_str().unwrap()) > Fixed::ZERO, "{state}");

    // 2. Refusals name why.
    let events = accepted(set_levels(&node, a, a, BTC, guaranteed("99500")).await);
    let reason =
        json!({ "kind": "guaranteed_stop_too_close", "level": "99500", "min_distance_bps": 100, "reference": "99980" });
    assert_eq!((&events[0]["type"], &events[0]["reason"]), (&json!("order_rejected"), &reason), "{events}");
    let limit = OrderKind::Limit { price: Fixed::from_int(99_000) };
    let events = accepted(order(&node, c, BTC, Side::Buy, "1", limit, guaranteed("97000")).await);
    assert_eq!(events[0]["reason"]["kind"], "guaranteed_stop_unavailable", "{events}");

    // 3. One price at 90,000 fills B's stop at its closing price and A's at its level, with no spread.
    wait(&node, PAST_THE_MOVE_WINDOW_MS).await;
    let events = price(&node, BTC, "90000").await;
    let (fill_a, fill_b) = (fill_of(&events, a), fill_of(&events, b));
    assert_eq!((fill_b.price, fill_b.spread_bps), (fixed("89982"), 2), "{events:?}");
    assert_eq!((fill_a.price, fill_a.spread_bps, fill_a.position), (fixed("98000"), 0, Fixed::ZERO), "{events:?}");
    let filled = events
        .iter()
        .find_map(|event| match event {
            Event::GuaranteedStopFilled(fill) if fill.account == id(a) => {
                Some((fill.level, fill.closing_price, fill.shortfall, fill.premium))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("{events:?}"));
    assert_eq!(filled, (fixed("98000"), fixed("89982"), fixed("8018"), fixed("49")));
    let read_a = read(&node, a).await;
    assert!(read_a.get("guaranteed_stops").is_none() && read_a.get("levels").is_none(), "{read_a}");

    // 4. C's guaranteed stop, removed, pays nothing and releases its premium.
    wait(&node, PAST_THE_MOVE_WINDOW_MS).await;
    price(&node, BTC, "100000").await;
    accepted(order(&node, c, BTC, Side::Buy, "1", market("100000"), guaranteed("98000")).await);
    let held = read(&node, c).await;
    assert_eq!(held["guaranteed_stops"], json!({ "1": "49" }), "{held}");
    let events = accepted(set_levels(&node, c, c, BTC, levels(None, None)).await);
    assert_eq!(of_type(&events, "position_levels_set").len(), 1, "{events}");
    let released = read(&node, c).await;
    assert!(released.get("guaranteed_stops").is_none(), "{released}");
    assert_eq!(initial_margin(&held) - initial_margin(&released), fixed("49"));
    assert_eq!(released["balance"], held["balance"]);

    // 5. W holds 1,000 WTI with a guaranteed stop at 68 over the weekend closure.
    price(&node, WTI, "70").await;
    accepted(order(&node, w, WTI, Side::Buy, "1000", market("70"), guaranteed("68")).await);
    wait_until(&node, CLOSE - 1_000).await;
    price(&node, WTI, "70").await;
    wait_until(&node, CLOSE + 20 * 3_600_000).await;
    price(&node, WTI, "67").await;
    assert_eq!(listed_open(&node, WTI).await, json!(false));
    let nearer = accepted(set_levels(&node, w, w, WTI, guaranteed("69")).await);
    assert_eq!(nearer[0]["reason"]["kind"], "guaranteed_stop_unavailable", "{nearer}");
    let further = accepted(set_levels(&node, w, w, WTI, guaranteed("67")).await);
    assert_eq!(of_type(&further, "position_levels_set").len(), 1, "{further}");
    wait_until(&node, REOPEN + 60_000).await;
    let events = price(&node, WTI, "60").await;
    let fill = fill_of(&events, w);
    assert_eq!((fill.price, fill.spread_bps, fill.position), (fixed("67"), 0, Fixed::ZERO), "{events:?}");

    // 6. A stop 40% below BTC's closing price is beyond its maximum distance, and one 25% below is set; E sets
    // one 10% below. BTC's fast move of 4.5% takes it to stress level 2, whose minimum distance is 15 times
    // 100 bp: D's stop moved to 10% below is inside it, and 16% below is set. E's stop is not checked again.
    wait(&node, PAST_THE_MOVE_WINDOW_MS).await;
    price(&node, BTC, "100000").await;
    let events = accepted(order(&node, d, BTC, Side::Buy, "1", market("100000"), guaranteed("60000")).await);
    let too_far =
        json!({ "kind": "guaranteed_stop_too_far", "level": "60000", "max_distance_bps": 3000, "reference": "99980" });
    assert_eq!((&events[0]["type"], &events[0]["reason"]), (&json!("order_rejected"), &too_far), "{events}");
    let events = accepted(order(&node, d, BTC, Side::Buy, "1", market("100000"), guaranteed("75000")).await);
    assert_eq!(of_type(&events, "position_levels_set").len(), 1, "{events}");
    accepted(order(&node, e, BTC, Side::Buy, "1", market("100000"), guaranteed("90000")).await);
    price(&node, BTC, "95500").await;
    assert_eq!(super::levels_scenario::listed(&node, BTC).await["stress_level"], 2);
    let events = accepted(set_levels(&node, d, d, BTC, guaranteed("90000")).await);
    assert_eq!(events[0]["reason"]["kind"], "guaranteed_stop_too_close", "{events}");
    assert_eq!(events[0]["reason"]["min_distance_bps"], 1500, "{events}");
    let events = accepted(set_levels(&node, d, d, BTC, guaranteed("80000")).await);
    assert_eq!(of_type(&events, "position_levels_set").len(), 1, "{events}");
    assert_eq!(read(&node, d).await["levels"], json!({ "1": { "stop_loss": "80000", "guaranteed_stop": true } }));
    assert_eq!(read(&node, e).await["levels"], json!({ "1": { "stop_loss": "90000", "guaranteed_stop": true } }));
    let events = price(&node, BTC, "85000").await;
    let fill = fill_of(&events, e);
    assert_eq!((fill.price, fill.spread_bps, fill.position), (fixed("90000"), 0, Fixed::ZERO), "{events:?}");

    // 7. ETH's fixture names a premium slope of 0.1 bp for each bp beyond the 100 bp minimum distance. S's stop 5% below
    // the closing price is about 400 bp beyond it, so its rate is the 5 bp base plus about 40 bp, and its premium
    // about 45 bp of the 3,800 stop's notional; moved to 3,950, 23 bp beyond the minimum, it falls to about 7 bp.
    price(&node, ETH, "4000").await;
    accepted(order(&node, sloped, ETH, Side::Buy, "1", market("4000"), guaranteed("3800")).await);
    let read_s = read(&node, sloped).await;
    let premium = fixed(read_s["guaranteed_stops"]["2"].as_str().expect("S holds a guaranteed stop in ETH"));
    assert!(premium > fixed("17.0") && premium < fixed("17.2"), "{read_s}");
    let events = accepted(set_levels(&node, sloped, sloped, ETH, guaranteed("3950")).await);
    assert_eq!(of_type(&events, "position_levels_set").len(), 1, "{events}");
    let nearer = fixed(read(&node, sloped).await["guaranteed_stops"]["2"].as_str().unwrap());
    // 3,950 is about 123 bp below the closing price: 23 bp beyond the minimum, a rate of about 7.3 bp.
    assert!(nearer > fixed("2.8") && nearer < fixed("3.0"), "{nearer}");

    // 8. The public log replays to the same accounts, and a restarted node recovers the same root.
    let ids: Vec<AccountId> = wallets.iter().map(id).collect();
    let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: VAULT };
    let signer = AccountId(EnclaveKey::test_key().address());
    node.replays_unit_by_unit();
    let mut replayed = replay_with_signer(&node.entries(), domain, signer).unwrap().engine;
    let accounts = ids.clone();
    let live =
        node.state.query(move |engine| accounts.iter().map(|id| engine.accounts()[id].clone()).collect::<Vec<_>>());
    let replayed_accounts: Vec<_> = ids.iter().map(|id| replayed.accounts()[id].clone()).collect();
    assert_eq!(live.await.unwrap(), replayed_accounts);
    assert!(replayed.guaranteed_notional_matches());
    let root = restart(&mut node, &genesis).await;
    assert_eq!(root, replayed.state_root());
}

/// Whether `market`'s exchange is open now, from the market read.
async fn listed_open(node: &Node, market: MarketId) -> Value {
    super::levels_scenario::listed(node, market).await["open"].clone()
}
