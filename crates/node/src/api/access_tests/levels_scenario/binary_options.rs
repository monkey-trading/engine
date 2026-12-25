//! Binary options, from `V107`, on a dev node through the signed API on deterministic time, BTC-USD's index at
//! 100,000 from Tuesday 14:00 UTC: the dev genesis names binaries on BTC-USD and ETH-USD, and the engine lists a
//! ladder when the operator sets a volatility level. A bet is the ordinary signed market order in a strike's market.
//!
//! 1. Before a level is set nothing is listed; setting BTC's lists a daily and a weekly ladder, and `/v1/binaries`
//!    shows each strike's yes and no prices, its capacity and that it trades. `/v1/markets` leaves the strikes out.
//! 2. A buys yes in the strike nearest the index and opens no in the next strike up: the fills' cash, the account
//!    read's holdings and balance. A sale that would turn yes into no and an order past a cap are refused; the
//!    capacity the read shows is exactly what the caps take.
//! 3. A binary has no order preview, quote ladder or position map, and says so.
//! 4. A level older than its staleness stops trading in every strike and the read says why; a new one restarts it;
//!    from the cut-off nothing trades in the day's strikes.
//! 5. BTC priced every second through the daily's settlement window settles the yes strike and the no one, each
//!    holder's payout reaching its balance, and the strikes leave the read. Each strike logs the root over its
//!    holders' payouts: the history lists A's payouts, derived, and the payouts read proves each against its root.
//! 6. The public log replays to the same accounts, and a restarted node recovers the same root.
//! 7. `engine replay --micro-steps` replays it unit by unit to the same events, digests and roots.

mod dropped;
mod retired;

use axum::http::StatusCode;
use engine_core::binary::{BinaryPayoutProof, BinarySettled, VolChange};
use engine_core::command::AdminCommand;
use engine_core::eip712::B256;
use engine_core::types::MarketId;

use super::super::earned_leverage::{wait, wait_until};
use super::super::levels::{levels, market, order};
use super::super::spreads::{Operator, price, quote};
use super::super::*;
use super::{accepted, binary_node, fixed, history, id, read, restart, serve_history};
use crate::clock::Clock;

const BTC: MarketId = 1;
const ETH: MarketId = 2;
const MINUTE_MS: i64 = 60_000;
const BINARY_ID_BASE: MarketId = 0x4000_0000;
const LEVEL_BPS: i64 = 4500;

/// BTC-USD's volatility level set by the operator: the listings the engine made with it, after the instruction applied.
async fn set_level(operator: &Operator, node: &Node) -> Vec<Event> {
    let events =
        operator.send(node, AdminCommand::SetBinaryVol(VolChange { underlying: BTC, level_bps: LEVEL_BPS })).await;
    let mut events = events.unwrap();
    assert_eq!(events.remove(0), Event::AdminApplied);
    events
}

/// The node's time moved on `ms` and a tick sequenced: the events it gave.
async fn tick(node: &Node, ms: u64) -> Vec<Event> {
    node.clock.advance(Duration::from_millis(ms));
    node.retrust().await;
    node.source.lock().unwrap().observed_at = node.clock.now_ms();
    node.state.submit(Command::Tick).await.unwrap()
}

/// `/v1/binaries`' strikes of `underlying`'s `kind` expiries, ascending.
fn strikes(view: &Value, underlying: MarketId, kind: &str) -> Vec<Value> {
    let listed = view["underlyings"].as_array().unwrap().iter().find(|u| u["market"] == underlying).unwrap();
    let expiries: Vec<&Value> = listed["expiries"].as_array().unwrap().iter().filter(|e| e["kind"] == kind).collect();
    assert!(expiries.len() <= 1, "one {kind} expiry is listed at a time: {view}");
    expiries.first().map_or_else(Vec::new, |e| e["strikes"].as_array().unwrap().clone())
}

fn expiry_of(view: &Value, kind: &str) -> i64 {
    let listed = view["underlyings"].as_array().unwrap().iter().find(|u| u["market"] == BTC).unwrap();
    listed["expiries"].as_array().unwrap().iter().find(|e| e["kind"] == kind).unwrap()["expiry_ms"].as_i64().unwrap()
}

fn money(value: &Value) -> Fixed {
    fixed(value.as_str().unwrap_or_else(|| panic!("not a decimal: {value}")))
}

/// A path's status and body, whatever the status.
async fn status_of(node: &Node, path: &str) -> (StatusCode, Value) {
    let response = node.app.clone().oneshot(Request::get(path).body(Body::empty()).unwrap()).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

/// `client`'s bet of `qty` contracts: a buy or a sale in `market`, quoted at the yes price `quoted`.
async fn bet(node: &Node, client: &SigningKey, market_id: MarketId, side: Side, qty: &str, quoted: &Value) -> Value {
    accepted(order(node, client, market_id, side, qty, market(quoted.as_str().unwrap()), levels(None, None)).await)
}

/// The refusal `events` hold, as text.
fn refused(events: &Value) -> String {
    assert_eq!(events[0]["type"], "order_rejected", "{events}");
    events[0]["reason"].to_string()
}

fn fill(events: &Value) -> &Value {
    events
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["type"] == "binary_filled")
        .unwrap_or_else(|| panic!("{events}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_binary_options_list_trade_refuse_and_settle_through_the_signed_api() {
    let (mut node, genesis) = binary_node("binary-options-dev-scenario").await;
    let operator = Operator::serving(&node).await;
    let wallet = key(0xd1);
    node.onboard(&wallet).await;
    let account = id(&wallet);
    price(&node, BTC, "100000").await;

    // 1. Nothing is listed until a level is set, which lists a daily and a weekly ladder on BTC-USD alone.
    let view = node.get("/v1/binaries").await;
    let named: Vec<_> = view["underlyings"].as_array().unwrap().iter().map(|u| (&u["market"], &u["named"])).collect();
    assert_eq!(named, [(&json!(BTC), &json!(true)), (&json!(ETH), &json!(true))], "{view}");
    assert!(view["underlyings"].as_array().unwrap().iter().all(|u| u["expiries"] == json!([])), "{view}");
    assert!(view["underlyings"][0].get("volatility").is_none(), "{view}");
    let listed = set_level(&operator, &node).await;
    assert!(listed.iter().all(|event| matches!(event, Event::BinaryListed(_))), "{listed:?}");
    assert!(listed.len() > 10, "the engine lists the ladders with the level: {listed:?}");
    let view = node.get("/v1/binaries").await;
    let (btc, eth) = (&view["underlyings"][0], &view["underlyings"][1]);
    let now = view["now_ms"].as_i64().unwrap();
    assert_eq!(btc["volatility"]["level_bps"], LEVEL_BPS, "{view}");
    // What a next set may take: the minute's step either side of the level, and no sooner than the minimum interval.
    assert_eq!(view["min_set_interval_ms"], 5_000, "{view}");
    assert_eq!(btc["vol_range"], json!({"min_bps": LEVEL_BPS - 75, "max_bps": LEVEL_BPS + 75}), "{view}");
    assert_eq!(eth["vol_range"], json!({"min_bps": 1000, "max_bps": 22_500}), "an unset level may take any in bounds");
    assert_eq!(btc["volatility"]["staleness_ms"], 600_000);
    assert_eq!(
        (&btc["volatility"]["prices"], btc["volatility"]["prices_until_ms"].as_i64()),
        (&json!(true), Some(now + 600_000))
    );
    assert_eq!(eth["expiries"], json!([]), "ETH-USD has no level");
    let daily = strikes(&view, BTC, "daily");
    let weekly = strikes(&view, BTC, "weekly");
    assert!(daily.len() > 5 && weekly.len() > 5, "{} dailies and {} weeklies", daily.len(), weekly.len());
    let (daily_expiry, weekly_expiry) = (expiry_of(&view, "daily"), expiry_of(&view, "weekly"));
    // Tuesday 14:00 UTC: the next 08:00 and the Friday's.
    assert_eq!((daily_expiry, weekly_expiry), (1_792_569_600_000, 1_792_742_400_000), "{view}");
    for strike in daily.iter().chain(&weekly) {
        let (yes, no) = (&strike["yes"], &strike["no"]);
        assert!(money(&yes["bid"]) < money(&yes["mid"]) && money(&yes["mid"]) < money(&yes["ask"]), "{strike}");
        let one = Fixed::ONE;
        assert_eq!(money(&no["bid"]), one - money(&yes["ask"]), "{strike}");
        assert_eq!(money(&no["ask"]), one - money(&yes["bid"]), "{strike}");
        assert!(strike["tradable"] == true && strike.get("reason").is_none(), "{strike}");
        assert!(
            money(&strike["capacity"]["yes"]) > Fixed::ZERO && money(&strike["capacity"]["no"]) > Fixed::ZERO,
            "{strike}"
        );
        assert!(strike["market"].as_u64().unwrap() >= u64::from(BINARY_ID_BASE), "{strike}");
    }
    let expiry = &btc["expiries"][0];
    assert_eq!(expiry["cutoff_ms"].as_i64().unwrap(), daily_expiry - 45 * MINUTE_MS);
    assert_eq!(expiry["settlement_window_start_ms"].as_i64().unwrap(), daily_expiry - 30 * MINUTE_MS);
    assert_eq!(expiry["settlement_window_ms"], 30 * MINUTE_MS);
    let markets = node.get("/v1/markets").await;
    assert!(markets.as_array().unwrap().iter().all(|m| m["id"].as_u64().unwrap() < u64::from(BINARY_ID_BASE)));

    // 2. A buys yes in the strike nearest the index, and opens no in the one above it.
    let nearest = (0..daily.len()).min_by_key(|n| (money(&daily[*n]["strike"]) - fixed("100000")).abs()).unwrap();
    let (near, above) = (&daily[nearest], &daily[nearest + 1]);
    let (m1, m2) = (near["market"].as_u64().unwrap() as MarketId, above["market"].as_u64().unwrap() as MarketId);
    let events = bet(&node, &wallet, m1, Side::Buy, "100", &near["yes"]["ask"]).await;
    let bought = fill(&events);
    assert_eq!((&bought["price"], &bought["held"]), (&near["yes"]["ask"], &json!("100")), "{events}");
    assert_eq!(money(&bought["cash"]), -fixed("100").mul(money(&near["yes"]["ask"])));
    let events = bet(&node, &wallet, m2, Side::Sell, "50", &above["yes"]["bid"]).await;
    let opened = fill(&events);
    assert_eq!(opened["held"], "-50", "{events}");
    let no_price = Fixed::ONE - money(&above["yes"]["bid"]);
    assert_eq!(money(&opened["cash"]), -fixed("50").mul(no_price), "{events}");
    let cash = fixed("100000") - fixed("100").mul(money(&near["yes"]["ask"])) - fixed("50").mul(no_price);
    let held = read(&node, &wallet).await;
    assert_eq!(money(&held["balance"]), cash, "{held}");
    assert!(held["positions"].as_object().is_none_or(|p| p.is_empty()), "a binary is no CFD position: {held}");
    let (yes_held, no_held) = (&held["binaries"][m1.to_string()], &held["binaries"][m2.to_string()]);
    assert_eq!(
        (&yes_held["side"], &yes_held["contracts"], &yes_held["payout_if_wins"]),
        (&json!("yes"), &json!("100"), &json!("100"))
    );
    assert_eq!(money(&yes_held["paid_per_contract"]), money(&near["yes"]["ask"]), "{held}");
    assert_eq!(money(&yes_held["sell_back"]), fixed("100").mul(money(&near["yes"]["bid"])), "{held}");
    assert_eq!(
        (&no_held["side"], &no_held["contracts"], &no_held["payout_if_wins"]),
        (&json!("no"), &json!("50"), &json!("50"))
    );
    assert_eq!(money(&no_held["paid_per_contract"]), no_price, "{held}");
    assert_eq!(money(&no_held["sell_back"]), fixed("50").mul(Fixed::ONE - money(&above["yes"]["ask"])), "{held}");
    // A sale of more yes than held would turn it into no; an order past the cap's capacity is refused, at the capacity
    // the read shows and not one contract past it.
    let events = bet(&node, &wallet, m1, Side::Sell, "101", &near["yes"]["bid"]).await;
    assert!(refused(&events).contains("close first"), "{events}");
    let view = node.get("/v1/binaries").await;
    let capacity = strikes(&view, BTC, "daily")[nearest]["capacity"]["yes"].as_str().unwrap().to_owned();
    let quoted = strikes(&view, BTC, "daily")[nearest]["yes"]["ask"].clone();
    let over = (capacity.parse::<i64>().unwrap() + 1).to_string();
    let events = bet(&node, &wallet, m1, Side::Buy, &over, &quoted).await;
    assert!(refused(&events).contains("is reached"), "{events}");
    let events = bet(&node, &wallet, m1, Side::Buy, &capacity, &quoted).await;
    assert_eq!(fill(&events)["qty"], capacity.as_str(), "{events}");
    let view = node.get("/v1/binaries").await;
    assert_eq!(strikes(&view, BTC, "daily")[nearest]["capacity"]["yes"], "0", "the strike takes no more yes");
    let total_yes = fixed("100") + fixed(&capacity);

    // 3. A binary has no preview, ladder or position map.
    let (status, body) = status_of(&node, &format!("/v1/accounts/{account}/preview?market={m1}&side=buy&qty=1")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let ladder = quote(&node, account, m1).await;
    assert_eq!(ladder["unavailable"]["kind"], "binary_unavailable", "{ladder}");
    assert!(ladder["ask"].as_array().unwrap().is_empty() && ladder["close"].is_null(), "{ladder}");
    let (status, _) = status_of(&node, &format!("/v1/house/positions?market={m1}")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 4. Eleven minutes on, the level no longer prices: nothing trades and the read says why. A new level, and a
    // price for the index, restart it. Forty minutes before the daily expiry its strikes take no order whatever the
    // level, while the weekly's, on a stale level again, say that.
    wait(&node, 11 * 60_000).await;
    let view = node.get("/v1/binaries").await;
    assert_eq!(view["underlyings"][0]["volatility"]["prices"], false, "{view}");
    for strike in strikes(&view, BTC, "daily").iter().chain(&strikes(&view, BTC, "weekly")) {
        assert_eq!((&strike["tradable"], &strike["reason"]), (&json!(false), &json!("stale_level")), "{strike}");
        assert!(strike.get("yes").is_none() && strike.get("capacity").is_none(), "{strike}");
    }
    let events = bet(&node, &wallet, m1, Side::Sell, "1", &near["yes"]["bid"]).await;
    assert!(refused(&events).contains("stale"), "{events}");
    price(&node, BTC, "100000").await;
    assert!(set_level(&operator, &node).await.is_empty(), "a ladder is listed once");
    let view = node.get("/v1/binaries").await;
    assert!(strikes(&view, BTC, "daily").iter().all(|strike| strike["tradable"] == true), "{view}");
    wait_until(&node, daily_expiry - 40 * MINUTE_MS).await;
    let view = node.get("/v1/binaries").await;
    assert!(strikes(&view, BTC, "daily").iter().all(|s| s["reason"] == "past_cutoff"), "{view}");
    assert!(strikes(&view, BTC, "weekly").iter().all(|s| s["reason"] == "stale_level"), "{view}");
    let events = bet(&node, &wallet, m1, Side::Sell, "1", &near["yes"]["bid"]).await;
    assert!(refused(&events).contains("cut-off"), "{events}");

    // 5. BTC priced every second through the window at a price between the two strikes: the yes strike pays
    // yes and the no strike pays no. A quote prices for a second, so the window is counted a second at a time.
    let (low, high) = (money(&near["strike"]), money(&above["strike"]));
    let settle = (low + (high - low).div_int(4)).to_string();
    wait_until(&node, daily_expiry - 31 * MINUTE_MS).await;
    let before = node.state.query(move |engine| engine.accounts()[&account].balance).await.unwrap();
    price(&node, BTC, &settle).await;
    let (mut events, mut priced) = (Vec::new(), Vec::new());
    while node.clock.now_ms() < daily_expiry {
        // The tick at the expiry settles the strikes; no price does, the one at the expiry included.
        events.extend(tick(&node, 1_000).await);
        priced.extend(price(&node, BTC, &settle).await);
    }
    assert!(!priced.iter().any(|event| matches!(event, Event::BinarySettled(_))), "{priced:?}");
    let settled: Vec<&BinarySettled> = events
        .iter()
        .filter_map(|event| match event {
            Event::BinarySettled(settled) => Some(settled),
            _ => None,
        })
        .collect();
    let of = |market: MarketId| *settled.iter().find(|s| s.market == market).expect("the strike settled");
    assert_eq!((of(m1).yes, of(m1).void, of(m1).average), (true, false, Some(fixed(&settle))), "{settled:?}");
    assert_eq!((of(m2).yes, of(m2).void, of(m2).average), (false, false, Some(fixed(&settle))), "{settled:?}");
    assert_eq!((of(m1).holders, of(m1).paid, of(m2).holders, of(m2).paid), (1, total_yes, 1, fixed("50")));
    assert!(!events.iter().any(|event| matches!(event, Event::BinaryPayout(_))), "no payout is logged: {events:?}");
    let after = read(&node, &wallet).await;
    assert_eq!(money(&after["balance"]), before + total_yes + fixed("50"), "{after}");
    assert!(after.get("binaries").is_none(), "{after}");
    let view = node.get("/v1/binaries").await;
    assert!(strikes(&view, BTC, "daily").is_empty(), "settled strikes leave the read: {view}");
    // Each payout is a derived row: the history lists it, and the payouts read proves it against its strike's root.
    serve_history(&mut node).await;
    let mut paid: Vec<(MarketId, Fixed, Fixed, String)> = history(&node, &wallet, "binary_payout")
        .await
        .iter()
        .map(|row| {
            let market = MarketId::try_from(row["market"].as_u64().unwrap()).unwrap();
            (market, money(&row["qty"]), money(&row["payout"]), row["cursor"].as_str().unwrap().to_owned())
        })
        .collect();
    paid.sort();
    let mut expected = vec![(m1, total_yes, total_yes), (m2, -fixed("50"), fixed("50"))];
    expected.sort();
    assert_eq!(paid.iter().map(|(m, qty, payout, _)| (*m, *qty, *payout)).collect::<Vec<_>>(), expected);
    let seq = paid[0].3.split(':').next().unwrap();
    let proofs = node.get(&format!("/v1/accounts/{account}/binary-payouts/{seq}")).await;
    for (market, ..) in &paid {
        let strikes = proofs["settlements"].as_array().unwrap();
        let at = strikes.iter().find(|s| s["market"] == *market).unwrap_or_else(|| panic!("{proofs}"));
        let root: B256 = serde_json::from_value(at["root"].clone()).unwrap();
        let proof: BinaryPayoutProof = serde_json::from_value(at["proof"].clone()).unwrap();
        assert!(root == of(*market).payouts_root && proof.verify(root) && proof.account == account, "{at}");
    }

    // 6. The public log replays to the same accounts, and a restarted node recovers the same root.
    let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: VAULT };
    let signer = AccountId(EnclaveKey::test_key().address());
    let mut replayed = replay_with_signer(&node.entries(), domain, signer).unwrap().engine;
    let live = node.state.query(move |engine| engine.accounts()[&account].clone()).await.unwrap();
    assert_eq!(live, replayed.accounts()[&account]);
    assert_eq!(restart(&mut node, &genesis).await, replayed.state_root());

    // 7. `engine replay --micro-steps` runs every command again unit by unit, the settlement one holder a unit, to its
    //    events, digest and roots.
    crate::micro_steps::replay_scenario(&node.dir).expect("every command replays unit by unit");
}
