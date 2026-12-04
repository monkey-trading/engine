//! Knock-outs, from `V103`, through the API: a bull and a bear knock-out market of BTC-USD, each shown as the trader
//! made it. A buy is a buy and its position positive in the order answer, the account read, the history, the quote
//! ladder and the preview, while the engine holds the bear market's position short and the public log records it
//! so. BTC-USD's index starts at 100,000; a fresh wallet's orders of up to $500k pay the 2 bp first band, and the
//! dev genesis offers BTC-USD, and so both knock-outs, a 5 bp guaranteed-stop premium at a 100 bp minimum distance.
//!
//! 1. A previews a buy of 1 of each market at a level, and sees the premium and the margin it would hold.
//! 2. A buys 1 of each: both fills are buys and both positions 1, and the engine holds the bear market short.
//! 3. The account read shows both positions positive, each level, premium and margin.
//! 4. The signed quote ladder closes each position by selling it.
//! 5. A sells half of each: both fills are sells, and half of what was held back is released.
//! 6. The history shows the same fills, and the log records the engine's view.

use engine_core::knock_out::KnockOutDirection;
use engine_core::types::MarketId;

use super::levels::{guaranteed, levels, market, of_type, order};
use super::levels_scenario::{accepted, fixed, history, id, levels_node_from, read, serve_history};
use super::spreads::{price, quote};
use super::*;

const BTC: MarketId = 1;
/// The next free ids after the dev genesis's markets, which its loader gives the knock-outs in order.
const BULL: MarketId = 41;
const BEAR: MarketId = 42;

/// The dev genesis, which lists a bull and a bear knock-out of BTC-USD beside it at its terms.
fn with_knock_outs() -> Genesis {
    let genesis = dev_config().genesis;
    let listed = |id: MarketId, direction| {
        genesis.markets.iter().any(|spec| spec.id == id && spec.knock_out.is_some_and(|k| k.direction == direction))
    };
    assert!(listed(BULL, KnockOutDirection::Bull) && listed(BEAR, KnockOutDirection::Bear));
    genesis
}

/// The preview route's answer for `client` buying or selling `qty` of `market`, naming `level` when given.
async fn preview(node: &Node, client: &SigningKey, market: MarketId, side: &str, qty: &str, level: &str) -> Value {
    let query = format!("market={market}&side={side}&qty={qty}&level={level}");
    node.get(&format!("/v1/accounts/{}/preview?{query}", id(client))).await
}

/// The fills `events` holds in `market`, as (side, qty, position).
fn fills(events: &Value, market: MarketId) -> Vec<(String, String, String)> {
    let text = |fill: &Value, field: &str| fill[field].as_str().unwrap().to_owned();
    of_type(events, "fill")
        .iter()
        .filter(|fill| fill["market"] == market)
        .map(|fill| (text(fill, "side"), text(fill, "qty"), text(fill, "position")))
        .collect()
}

fn fill(side: &str, qty: &str, position: &str) -> (String, String, String) {
    (side.into(), qty.into(), position.into())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bull_and_a_bear_knock_out_both_show_a_buy_and_a_positive_position_in_every_read() {
    let (mut node, _) = levels_node_from("knock-outs", with_knock_outs()).await;
    let wallet = key(0xb1);
    node.onboard(&wallet).await;
    let account = id(&wallet);
    price(&node, BTC, "100000").await;
    // A bull's level lies below the index and a bear's above it.
    let levels_of = [(BULL, "98000"), (BEAR, "102000")];

    // 1. The preview names the premium and the margin before the order: 5 bp of the notional at the level, and the
    // distance from the fill to the level, the same 2,020 both ways since each fill pays its 2 bp.
    for (market, level) in levels_of {
        let preview = preview(&node, &wallet, market, "buy", "1", level).await;
        assert_eq!((&preview["side"], &preview["level"]), (&json!("buy"), &json!(level)), "{preview}");
        let premium = if market == BULL { "49" } else { "51" };
        assert_eq!(preview["knock_out"], json!({ "level": level, "premium": premium, "margin": "2020" }), "{preview}");
        assert!(preview["refused"].is_null(), "{preview}");
    }

    // 2. A buys 1 of each, a bull's at the ask and a bear's, the engine's short, at the bid.
    for (market, level) in levels_of {
        let events = accepted(order(&node, &wallet, market, Side::Buy, "1", market_order(), guaranteed(level)).await);
        assert_eq!(fills(&events, market), [fill("buy", "1", "1")], "{events}");
    }
    let held = node
        .state
        .query(move |engine| [BULL, BEAR].map(|market| engine.accounts()[&account].position(market).qty))
        .await
        .unwrap();
    assert_eq!(held, [fixed("1"), fixed("-1")], "the engine holds a bear knock-out short");
    // A market that is not a knock-out is shown as it always was.
    let events = accepted(order(&node, &wallet, BTC, Side::Buy, "1", market_order(), levels(None, None)).await);
    assert_eq!(fills(&events, BTC), [fill("buy", "1", "1")], "{events}");

    // 3. The account read shows both positions positive, and each knock-out's terms.
    let account_read = read(&node, &wallet).await;
    assert_eq!(account_read["positions"]["41"], json!({ "qty": "1", "entry": "100020" }), "{account_read}");
    assert_eq!(account_read["positions"]["42"], json!({ "qty": "1", "entry": "99980" }), "{account_read}");
    assert_eq!(
        account_read["knock_outs"],
        json!({
            "41": { "level": "98000", "premium": "49", "margin": "2020" },
            "42": { "level": "102000", "premium": "51", "margin": "2020" },
        }),
        "{account_read}"
    );
    assert_eq!(account_read["levels"]["42"], json!({ "stop_loss": "102000", "guaranteed_stop": true }));

    // 4. The quote ladder closes each position by selling it: a bull at the bid and a bear at the ask.
    for (market, price) in [(BULL, "99980"), (BEAR, "100020")] {
        let quote = quote(&node, account, market).await;
        assert_eq!(quote["close"], json!({ "side": "sell", "qty": "1", "price": price }), "{quote}");
        assert_eq!(quote["bid"].as_array().unwrap().last().unwrap()["qty"], "1", "a sell only reduces: {quote}");
        assert!(!quote["ask"].as_array().unwrap().is_empty(), "a buy opens more: {quote}");
        // A buy's prices are adverse in the engine's direction: a bull's rise with size, a bear's, a sale of the
        // underlying, fall, and each step holds for every smaller size.
        let prices: Vec<f64> = quote["ask"]
            .as_array()
            .unwrap()
            .iter()
            .map(|step| step["price"].as_str().unwrap().parse().unwrap())
            .collect();
        let ordered = |a: &f64, b: &f64| if market == BULL { a <= b } else { a >= b };
        assert!(prices.windows(2).all(|pair| ordered(&pair[0], &pair[1])), "{quote}");
    }
    let sell = preview(&node, &wallet, BEAR, "sell", "1", "102000").await;
    assert_eq!(
        (&sell["side"], &sell["fill"]["price"], sell.get("knock_out")),
        (&json!("sell"), &json!("100020"), None)
    );

    // 5. A sells half of each: both fills are sells, and half of what the positions held back goes.
    for market in [BULL, BEAR] {
        let events =
            accepted(order(&node, &wallet, market, Side::Sell, "0.5", market_order(), levels(None, None)).await);
        assert_eq!(fills(&events, market), [fill("sell", "0.5", "0.5")], "{events}");
    }
    assert_eq!(read(&node, &wallet).await["positions"]["42"]["qty"], "0.5");

    // 6. The history serves the trader's view, and the public log the engine's.
    serve_history(&mut node).await;
    let rows = history(&node, &wallet, "fill").await;
    for market in [BULL, BEAR, BTC] {
        let of_market: Vec<&Value> = rows.iter().filter(|row| row["market"] == market).collect();
        let shown: Vec<_> =
            of_market.iter().map(|row| (row["side"].as_str().unwrap(), row["position"].as_str().unwrap())).collect();
        let expected: &[_] = if market == BTC { &[("buy", "1")] } else { &[("sell", "0.5"), ("buy", "1")] };
        assert_eq!(shown, expected, "market {market}: {rows:?}");
    }
    let logged: Vec<_> = crate::test_support::logged_history(&node.dir, account)
        .into_iter()
        .filter_map(|row| match row.event {
            Event::Fill(fill) if fill.market == BEAR => Some((fill.side, fill.position)),
            _ => None,
        })
        .collect();
    assert_eq!(logged, [(Side::Buy, fixed("-0.5")), (Side::Sell, fixed("-1"))], "the log keeps the engine's view");
}

/// A market order, quoted at the index.
fn market_order() -> OrderKind {
    market("100000")
}
