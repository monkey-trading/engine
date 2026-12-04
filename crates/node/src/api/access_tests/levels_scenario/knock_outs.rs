//! The `V103` dev scenario: knock-outs on a dev node, through the signed order and levels routes, the preview, the
//! account, market and house reads and the public log's replay, on deterministic time with BTC-USD's index starting
//! at 100,000. The dev genesis lists BTC-USD-BULL and BTC-USD-BEAR beside BTC-USD at its terms, a labelled fixture:
//! a 5 bp premium, a 100 bp minimum distance, a 1,000 bp gap budget and a 2,000 bp cap of its house cap.
//!
//! 1. The market read names each knock-out's underlying and direction, and the three marks are equal at every stamp.
//! 2. A previews a buy of 1 bull at a level of 98,000, and buys it: the premium and the margin it showed are
//!    held back, and the level is the position's guaranteed stop. B buys 1 bear at a level of 102,000.
//! 3. A level inside the minimum distance, a limit order, an add at another level, a sell with nothing to reduce and
//!    an ordinary stop loss in place of a guarantee are each refused, naming why.
//! 4. A sets a take profit, and a change of the level is refused; A sells half, and half of what was held back goes.
//! 5. A price at 110,000 fills B's bear at its level, 102,000, with no spread, the premium charged and the loss the margin.
//! 6. A price at 90,000 fills A's bull at its level, 98,000, through the gap.
//! 7. The house state's worst-case shortfall counted the knock-outs' notional at their levels while they were held,
//!    and holds none once both have fired.
//! 8. The public log replays to the same accounts, and a restarted node recovers the same root.

use engine_core::types::MarketId;

use super::super::earned_leverage::wait;
use super::super::levels::{guaranteed, levels, market, of_type, order, set_levels};
use super::super::spreads::price;
use super::super::*;
use super::{accepted, fill_of, fixed, id, levels_node, listed, read, restart};

const BTC: MarketId = 1;
/// The next free ids after the dev genesis's markets, which its loader gives the knock-outs in order.
const BULL: MarketId = 41;
const BEAR: MarketId = 42;
/// Past BTC's one-minute move window, so the next price is measured from itself and raises no stress.
const PAST_THE_MOVE_WINDOW_MS: u64 = 70_000;

/// BTC-USD priced at `mid`, which prices both knock-outs with it in the same command; their marks equal its.
async fn price_all(node: &Node, mid: &str) -> Vec<Event> {
    let events = price(node, BTC, mid).await;
    let marks =
        node.state.query(|engine| [BTC, BULL, BEAR].map(|market| engine.markets()[&market].mark)).await.unwrap();
    assert!(marks[0].is_some() && marks.iter().all(|mark| *mark == marks[0]), "the marks part at {mid}: {marks:?}");
    events
}

/// The refusal `events` hold: its reason's kind.
fn refusal(events: &Value) -> &str {
    assert_eq!(events[0]["type"], "order_rejected", "{events}");
    events[0]["reason"]["kind"].as_str().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_knock_outs_fill_at_their_level_charge_their_premium_and_release_what_a_sale_closes() {
    let (mut node, genesis) = levels_node("knock-outs-dev-scenario").await;
    let wallets: [SigningKey; 2] = std::array::from_fn(|n| key(0xc1 + u8::try_from(n).unwrap()));
    for wallet in &wallets {
        node.onboard(wallet).await;
    }
    let [a, b] = &wallets;

    // 1. The market read names each knock-out's underlying and direction; the marks are equal at every stamp.
    for (market, direction) in [(BULL, "bull"), (BEAR, "bear")] {
        let read = listed(&node, market).await;
        assert_eq!(read["knock_out"], json!({ "direction": direction, "underlying": 1 }), "{read}");
    }
    price_all(&node, "100000").await;

    // 2. A previews a buy of 1 bull at 98,000 and buys it; B buys 1 bear at 102,000.
    let preview = node.get(&format!("/v1/accounts/{}/preview?market={BULL}&side=buy&qty=1&level=98000", id(a))).await;
    assert_eq!(preview["knock_out"]["level"], "98000", "{preview}");
    let (premium, margin) = (
        fixed(preview["knock_out"]["premium"].as_str().unwrap()),
        fixed(preview["knock_out"]["margin"].as_str().unwrap()),
    );
    assert_eq!(premium, fixed("49"), "{preview}");
    let before = read(&node, a).await;
    let events = accepted(order(&node, a, BULL, Side::Buy, "1", market("100000"), guaranteed("98000")).await);
    assert_eq!(of_type(&events, "fill").len(), 1, "{events}");
    let after = read(&node, a).await;
    let entry = fixed(after["positions"][BULL.to_string()]["entry"].as_str().unwrap());
    assert_eq!(margin, entry - fixed("98000"), "the margin shown is what the position can lose");
    assert_eq!(after["knock_outs"][BULL.to_string()]["margin"], margin.to_string(), "{after}");
    // What may be withdrawn falls by at least the premium and the margin: the spread paid and the 1 bp band come too.
    let fall = fixed(before["withdrawable"].as_str().unwrap()) - fixed(after["withdrawable"].as_str().unwrap());
    assert!(fall >= premium + margin, "{fall}");
    accepted(order(&node, b, BEAR, Side::Buy, "1", market("100000"), guaranteed("102000")).await);
    let held = read(&node, b).await;
    assert_eq!(held["positions"][BEAR.to_string()]["qty"], "1", "the trader sees a positive position: {held}");

    // The house counts both knock-outs' notional at their levels in its worst case, at the 10% gap budget.
    let state = node.get("/v1/house/state").await;
    assert_eq!(state["guaranteed_stops"]["worst_case"], "20000", "{state}");

    // 3. Refusals name why.
    let near = accepted(order(&node, b, BULL, Side::Buy, "1", market("100000"), guaranteed("99500")).await);
    assert_eq!(refusal(&near), "guaranteed_stop_too_close", "{near}");
    let limit = OrderKind::Limit { price: Fixed::from_int(99_000) };
    let events = accepted(order(&node, b, BULL, Side::Buy, "1", limit, guaranteed("97000")).await);
    assert_eq!(refusal(&events), "knock_out_unavailable", "{events}");
    let other = accepted(order(&node, a, BULL, Side::Buy, "1", market("100000"), guaranteed("97000")).await);
    assert_eq!(refusal(&other), "knock_out_unavailable", "{other}");
    let sell = accepted(order(&node, b, BULL, Side::Sell, "1", market("100000"), levels(None, None)).await);
    assert_eq!(refusal(&sell), "knock_out_unavailable", "{sell}");
    let ordinary = accepted(order(&node, b, BULL, Side::Buy, "1", market("100000"), levels(None, Some("97000"))).await);
    assert_eq!(refusal(&ordinary), "knock_out_unavailable", "{ordinary}");

    // 4. A sets a take profit; changing the level is refused; a sale of half leaves half the premium held.
    let events = accepted(set_levels(&node, a, a, BULL, levels(Some("110000"), None)).await);
    assert_eq!(of_type(&events, "position_levels_set").len(), 1, "{events}");
    let moved = accepted(set_levels(&node, a, a, BULL, guaranteed("97000")).await);
    assert_eq!(refusal(&moved), "knock_out_unavailable", "{moved}");
    accepted(order(&node, a, BULL, Side::Sell, "0.5", market("100000"), levels(None, None)).await);
    assert_eq!(read(&node, a).await["knock_outs"][BULL.to_string()]["premium"], "24.5");

    // 5. A price at 110,000 fills B's bear at its level, with no spread; the premium is charged.
    wait(&node, PAST_THE_MOVE_WINDOW_MS).await;
    let b_before = read(&node, b).await;
    let events = price_all(&node, "110000").await;
    let fill = fill_of(&events, b);
    assert_eq!((fill.price, fill.spread_bps, fill.position), (fixed("102000"), 0, Fixed::ZERO), "{events:?}");
    assert!(
        events.iter().any(|event| matches!(event, Event::GuaranteedStopFilled(fill) if fill.premium.is_positive()))
    );
    let b_after = read(&node, b).await;
    assert!(b_after["knock_outs"].is_null() && b_after.get("levels").is_none(), "{b_after}");
    let lost = fixed(b_before["balance"].as_str().unwrap()) - fixed(b_after["balance"].as_str().unwrap());
    assert!(lost > Fixed::ZERO && lost <= fixed("2100"), "B lost at most its margin: {lost}");

    // 6. A price at 90,000 fills A's bull at its level through the gap.
    wait(&node, PAST_THE_MOVE_WINDOW_MS).await;
    let events = price_all(&node, "90000").await;
    let fill = fill_of(&events, a);
    assert_eq!((fill.price, fill.spread_bps, fill.position), (fixed("98000"), 0, Fixed::ZERO), "{events:?}");

    // 7. Both knock-outs having fired, the house holds no worst case.
    let state = node.get("/v1/house/state").await;
    assert_eq!(state["guaranteed_stops"]["worst_case"], "0", "{state}");

    // 8. The public log replays to the same accounts, and a restarted node recovers the same root.
    let ids: Vec<AccountId> = wallets.iter().map(id).collect();
    let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: VAULT };
    let signer = AccountId(EnclaveKey::test_key().address());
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
