//! The ladder against the engine it is read from: every step is checked with `Engine::quote` and,
//! where it matters, by placing the order.

use engine_core::command::{AdminCommand, Command, OrderKind, OrderRequest, Sequenced};
use engine_core::event::{Event, Reject};
use engine_core::price::SourceQuote;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, MarketId, Millis, Side};
use engine_core::{Engine, Fixed};

use super::ladder::{MarketQuote, Step, largest, market_quote};
use super::tests::{INTERVAL, Rig, T0, TRADER, engine};

pub(super) const BTC: MarketId = 1;
pub(super) const ETH: MarketId = 2;
const EUR_USD: MarketId = 10;
const DE40: MarketId = 23;
/// An account with 3 million USD, which runs out of margin before the house runs out of capacity.
const MARGIN: AccountId = AccountId([10; 20]);
/// An account with five cents.
const TINY: AccountId = AccountId([11; 20]);
/// An account that is short ETH in `with_an_eth_position`.
const SHORT: AccountId = AccountId([12; 20]);

fn fixed(text: &str) -> Fixed {
    text.parse().unwrap()
}

pub(super) fn apply(engine: &mut Engine, ts: Millis, cmd: Command) -> Vec<Event> {
    let seq = engine.last_seq().map_or(0, |seq| seq + 1);
    engine.apply(&Sequenced { seq, ts, cmd }).unwrap()
}

pub(super) fn price(engine: &mut Engine, market: MarketId, mid: Fixed, ts: Millis) {
    let quotes = ["a", "b"].map(|source| SourceQuote { source: source.into(), mid, ts, contract: None }).to_vec();
    apply(engine, ts, Command::Prices { market, quotes });
}

/// The dev engine with `capital` more USD of house capital.
fn funded(capital: i64) -> Engine {
    let mut engine = engine();
    let amount = Fixed::from_int(capital);
    apply(&mut engine, T0, Command::HouseCapital { amount, chain_ref: "0xh".into() });
    engine
}

pub(super) fn deposit(engine: &mut Engine, account: AccountId, amount: Fixed) {
    apply(engine, T0, Command::Deposit { account, amount, chain_ref: format!("0x{account}") });
}

pub(super) fn read(engine: &Engine, account: AccountId, market: MarketId) -> MarketQuote {
    market_quote(engine, &engine.quoter(), account, market).expect("a listed market")
}

pub(super) fn order(account: AccountId, market: MarketId, side: Side, qty: Fixed, quoted: Fixed, bps: i64) -> Command {
    Command::PlaceOrder(OrderRequest {
        account,
        client_id: 1,
        market,
        side,
        qty,
        kind: OrderKind::Market { quoted, max_slippage_bps: Some(bps) },
        reduce_only: false,
        auth: None,
        take_profit: None,
        stop_loss: None,
        trail_bps: None,
        guaranteed_stop: false,
    })
}

pub(super) fn fills(events: &[Event]) -> bool {
    events.iter().any(|event| matches!(event, Event::Fill(_)))
}

fn kind(reject: &Option<Reject>) -> String {
    serde_json::to_value(reject).unwrap()["kind"].as_str().unwrap().to_owned()
}

fn sides(quote: &MarketQuote) -> [(Side, &Vec<Step>); 2] {
    [(Side::Buy, &quote.ask), (Side::Sell, &quote.bid)]
}

/// The account's quote of `qty` on `side`, which must fill.
fn fitting(engine: &Engine, account: AccountId, market: MarketId, side: Side, qty: Fixed) -> Fixed {
    let quote = engine.quote(account, market, side, qty).unwrap_or_else(|e| panic!("{qty}: {e:?}"));
    assert_eq!(quote.declined, None, "{qty}");
    quote.price
}

/// The last tier is quoted at the largest size the account can open, when both bounded tops fit.
fn assert_last_tier(engine: &Engine, account: AccountId, declined_for: &str) {
    let quote = read(engine, account, BTC);
    for (side, steps) in sides(&quote) {
        let qtys: Vec<Fixed> = steps.iter().map(|step| step.qty).collect();
        // The two bounded tops (20 and 100 BTC), then the unbounded tier's step.
        assert_eq!(qtys.len(), 3, "{side:?}: {quote:?}");
        assert_eq!(qtys[..2], [Fixed::from_int(20), Fixed::from_int(100)]);
        assert!(steps.iter().all(|step| step.declined.is_none()), "{side:?}: {steps:?}");
        let last = &steps[2];
        assert!(last.qty > Fixed::from_int(100), "{side:?}: {last:?}");
        // It fills at the price the step says (the tier is dearer than those before it) ...
        assert_eq!(fitting(engine, account, BTC, side, last.qty), last.price, "{side:?}");
        // ... and a little more is declined, for the limit that ended the search: the search brackets
        // the size within a thousandth of the last doubling.
        let beyond = last.qty + last.qty.div_int(100);
        let over = engine.quote(account, BTC, side, beyond).unwrap();
        assert_eq!(kind(&over.declined), declined_for, "{side:?}: {beyond}");
        // The steps' prices never improve.
        let prices: Vec<Fixed> = steps.iter().map(|step| step.price).collect();
        let worse = |a: Fixed, b: Fixed| if side == Side::Buy { a <= b } else { a >= b };
        assert!(prices.windows(2).all(|pair| worse(pair[0], pair[1])), "{side:?}: {prices:?}");
    }
}

#[test]
fn the_last_tier_ends_where_the_house_runs_out_of_capacity() {
    // 100 million of house capital caps the account at 30% of it, 300 BTC, and 50 million of its own
    // margins far more than that.
    let engine = funded(90_000_000);
    assert_last_tier(&engine, TRADER, "house_capacity");
    let quote = read(&engine, TRADER, BTC);
    for (_, steps) in sides(&quote) {
        assert!(steps[2].qty <= Fixed::from_int(300) && steps[2].qty > Fixed::from_int(290), "{steps:?}");
    }
}

#[test]
fn the_last_tier_ends_where_the_account_runs_out_of_margin() {
    // A million of equity margins 180k to 10 million of notional and 5% of the rest: about 264 BTC.
    let mut engine = funded(90_000_000);
    deposit(&mut engine, MARGIN, Fixed::from_int(1_000_000));
    assert_last_tier(&engine, MARGIN, "insufficient_margin");
    let quote = read(&engine, MARGIN, BTC);
    for (_, steps) in sides(&quote) {
        assert!(steps[2].qty < Fixed::from_int(300), "{steps:?}");
    }
}

#[test]
fn a_ladder_in_a_market_quoted_in_euros_converts_each_top_at_the_fx_index() {
    let (fx, mid) = (fixed("1.1"), Fixed::from_int(2000));
    let build = || {
        let mut engine = funded(90_000_000);
        price(&mut engine, EUR_USD, fx, T0);
        price(&mut engine, DE40, mid, T0);
        engine
    };
    let engine = build();
    let quote = read(&engine, TRADER, DE40);
    assert_eq!(quote.unavailable, None);
    // The tiers end at 5 and 25 million USD of notional: euros at the FX index, then units at the mid.
    let tops = [5_000_000, 25_000_000].map(|usd| {
        Fixed::from_int(usd)
            .div_rounded(fx, engine_core::fixed::Rounding::Down)
            .div_rounded(mid, engine_core::fixed::Rounding::Down)
    });
    for (side, steps) in sides(&quote) {
        assert_eq!(steps.len(), 3, "{side:?}: {quote:?}");
        assert_eq!([steps[0].qty, steps[1].qty], tops, "{side:?}");
        assert!(steps.iter().all(|step| step.declined.is_none()), "{steps:?}");
        for step in steps {
            // An order at a step fills at its price, with a basis point to spare for none to be needed.
            let events = apply(&mut build(), T0, order(TRADER, DE40, side, step.qty, step.price, 0));
            assert!(fills(&events), "{side:?} {step:?}: {events:?}");
        }
    }
}

#[test]
fn a_market_that_is_closed_or_has_no_fx_price_says_why_and_has_no_steps() {
    let (fx, mid) = (fixed("1.1"), Fixed::from_int(2000));
    // Priced, then shut: the weekend.
    let mut closed = funded(0);
    price(&mut closed, EUR_USD, fx, T0);
    price(&mut closed, DE40, mid, T0);
    let saturday = T0 + 4 * 86_400_000;
    price(&mut closed, DE40, mid, saturday);
    let quote = read(&closed, TRADER, DE40);
    assert!(!quote.open);
    assert_eq!(kind(&quote.unavailable), "market_closed", "{quote:?}");
    assert!(quote.ask.is_empty() && quote.bid.is_empty() && quote.close.is_none());

    // Open and priced, but the euro has no index to convert at.
    let mut unpriced = funded(0);
    price(&mut unpriced, DE40, mid, T0);
    let quote = read(&unpriced, TRADER, DE40);
    assert!(quote.open);
    assert_eq!(quote.unavailable, Some(Reject::NoFxPrice { fx_market: EUR_USD }), "{quote:?}");
    assert!(quote.ask.is_empty() && quote.bid.is_empty());
}

#[test]
fn an_account_that_can_open_under_a_dollar_gets_a_step_for_it() {
    let mut engine = engine();
    deposit(&mut engine, TINY, fixed("0.005"));
    let quote = read(&engine, TINY, BTC);
    // Half a cent covers 1% margin and BTC's 2bp first band on just under half a dollar: 0.005 / 1,020,
    // or 0.0000049019 BTC at 100,000.
    for (side, steps) in sides(&quote) {
        let fitting_steps: Vec<_> = steps.iter().filter(|step| step.declined.is_none()).collect();
        let step = fitting_steps.last().unwrap_or_else(|| panic!("{side:?}: {quote:?}"));
        assert!(step.qty > fixed("0.0000048") && step.qty <= fixed("0.000004902"), "{side:?}: {step:?}");
        assert_eq!(fitting(&engine, TINY, BTC, side, step.qty), step.price);
        let beyond = engine.quote(TINY, BTC, side, step.qty + step.qty.div_int(100)).unwrap();
        assert_eq!(kind(&beyond.declined), "insufficient_margin", "{side:?}");
    }
}

/// An engine where `TRADER` is long and `SHORT` short 1,000 ETH at 1,000 USD, so the next unit is
/// in the 3 bps tier.
fn with_an_eth_position() -> Engine {
    let mut engine = funded(90_000_000);
    deposit(&mut engine, SHORT, Fixed::from_int(50_000_000));
    price(&mut engine, ETH, Fixed::from_int(1000), T0);
    for (account, side) in [(TRADER, Side::Buy), (SHORT, Side::Sell)] {
        let events =
            apply(&mut engine, T0, order(account, ETH, side, Fixed::from_int(1000), Fixed::from_int(1000), 10_000));
        assert!(fills(&events), "{events:?}");
    }
    engine
}

/// The documented limit of a step's price: a fill's spread cost rounds up to a unit before it is
/// divided by the order's size, so an order of a cent's notional is within a basis point of the
/// step, and one a thousand millionth of that is not.
#[test]
fn a_step_prices_an_order_of_a_cent_within_a_basis_point_and_a_far_smaller_one_above_it() {
    let engine = with_an_eth_position();
    let one_bp = |price: Fixed, step: Fixed| (price - step).abs().mul_int(10_000) <= step;
    for (account, side) in [(TRADER, Side::Buy), (SHORT, Side::Sell)] {
        let quote = read(&engine, account, ETH);
        let steps = if side == Side::Buy { &quote.ask } else { &quote.bid };
        let step = steps[0].price;
        // 0.00001 ETH is a cent at 1,000 USD.
        let cent = fitting(&engine, account, ETH, side, fixed("0.00001"));
        assert!(one_bp(cent, step), "{side:?}: {cent} against {step}");
        let tiny = fitting(&engine, account, ETH, side, fixed("0.000000001"));
        assert!(!one_bp(tiny, step), "{side:?}: {tiny} against {step}");
    }
}

#[test]
fn the_largest_size_search_reaches_the_smallest_quantity_from_the_largest_order() {
    let up_to = |limit: Fixed| move |qty: Fixed| (qty <= limit).then_some(qty);
    let floor = Fixed::from_raw(1);
    for limit in [Fixed::from_raw(1), Fixed::from_raw(5_000), Fixed::from_raw(3_000_000)] {
        let found = largest(&up_to(limit), floor, Fixed::ZERO, Fixed::MAX_INPUT).expect("a size").qty;
        // Within a thousandth after the bisection, or exact where the gap is under a unit.
        assert!(found <= limit && found >= limit - limit.div_int(500), "{limit}: {found}");
    }
}

#[test]
fn the_largest_size_search_finds_a_size_that_fills_where_the_least_size_does_not() {
    // Under portfolio margin a small hedge can be declined where a larger one fills: here 40 to 350 fill.
    let window = |qty: Fixed| (qty > Fixed::from_int(39) && qty < Fixed::from_int(350)).then_some(qty);
    let floor = Fixed::from_int(1);
    let found = largest(&window, floor, Fixed::ZERO, Fixed::from_int(1_250)).expect("a size fills").qty;
    assert!(window(found).is_some() && found > Fixed::from_int(349), "{found}");
    // With nothing that fills, the search finds nothing.
    assert_eq!(largest(&|_: Fixed| None, floor, Fixed::ZERO, Fixed::from_int(1_250)), None);
}

#[test]
fn a_position_past_the_input_bound_is_quoted_to_close_at_the_bound() {
    let mut engine = funded(100_000_000);
    deposit(&mut engine, MARGIN, Fixed::from_int(1_000_000));
    let cheap = fixed("0.0005");
    price(&mut engine, BTC, cheap, T0);
    for _ in 0..2 {
        let events = apply(&mut engine, T0, order(MARGIN, BTC, Side::Buy, fixed("600000000"), cheap, 10_000));
        assert!(fills(&events), "{events:?}");
    }
    let close = read(&engine, MARGIN, BTC).close.expect("a close is quoted for a position past the bound");
    assert_eq!((close.side, close.qty), (Side::Sell, Fixed::MAX_INPUT));
    // The closing side is quoted up to the bound too, not left empty: an order of that size fills.
    let quote = read(&engine, MARGIN, BTC);
    assert_eq!(quote.bid.last().map(|step| step.qty), Some(Fixed::MAX_INPUT), "{quote:?}");
}

/// `TRADER` long 120 BTC at 100,000 ($12m, through all three of BTC's tiers), with house capacity
/// for it, then `V52`, under which a close pays the tiers it closes through.
fn holding_through_every_tier() -> [Command; 3] {
    let capital = Command::HouseCapital { amount: Fixed::from_int(90_000_000), chain_ref: "0xh".into() };
    let (qty, mid) = (Fixed::from_int(120), Fixed::from_int(100_000));
    let v52 = Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V52 });
    [capital, order(TRADER, BTC, Side::Buy, qty, mid, 10_000), v52]
}

#[test]
fn a_close_steps_at_each_tier_it_closes_through_and_each_step_covers_every_smaller_order() {
    let mut engine = engine();
    for cmd in holding_through_every_tier() {
        let events = apply(&mut engine, T0, cmd);
        assert!(!events.iter().any(|event| matches!(event, Event::AdminRejected { .. })), "{events:?}");
    }
    let quote = read(&engine, TRADER, BTC);
    // Selling closes the long to 10m (20 BTC) in the top tier and to 2m (100 BTC) through the middle,
    // then reverses through 2m (140) and 10m (220) of short.
    let qtys: Vec<Fixed> = quote.bid.iter().map(|step| step.qty).collect();
    assert_eq!(qtys[..4], [20, 100, 140, 220].map(Fixed::from_int), "{quote:?}");
    assert_eq!(quote.bid[0].price, fitting(&engine, TRADER, BTC, Side::Sell, Fixed::from_int(20)));
    // An order takes the first step at least its size, whose price is no better than its own.
    for units in (1..=260).step_by(7) {
        let qty = Fixed::from_int(units);
        let Some(step) = quote.bid.iter().find(|step| step.qty >= qty) else { continue };
        let own = engine.quote(TRADER, BTC, Side::Sell, qty).unwrap();
        if own.declined.is_none() {
            assert!(step.price <= own.price, "{qty}: {step:?} against {own:?}");
        }
    }
    // The whole close is the close quote's, exactly.
    let close = quote.close.expect("a position is held");
    let whole = fitting(&engine, TRADER, BTC, Side::Sell, Fixed::from_int(120));
    assert_eq!((close.qty, close.price), (Fixed::from_int(120), whole));
}

#[test]
fn a_side_whose_smallest_reversal_the_ceiling_refuses_ends_at_the_whole_close() {
    let mut engine = engine();
    for cmd in holding_through_every_tier() {
        apply(&mut engine, T0, cmd);
    }
    // At level 2, 10bps and 4x, closing the 120 BTC through every tier costs 27.3bps a unit, over a
    // 26bps ceiling, so a sell one unit past the position is refused, while 40 BTC more at the first
    // tier's 18bps brings the average to 25bps, under it. The minimum order is the whole order's, so
    // a $4m one, 40 BTC, leaves the sell one unit past the position the smallest reversal still.
    for min_order in [None, Some("4000000")] {
        let mut state = serde_json::to_value(&engine).unwrap();
        state["markets"]["1"]["stress"]["level"] = serde_json::json!(2);
        state["markets"]["1"]["stress"]["auto"] = serde_json::json!(2);
        state["close_spread_ceilings"]["1"] = serde_json::json!(26);
        if let Some(min_order) = min_order {
            state["markets"]["1"]["spec"]["min_order_notional"] = serde_json::json!(min_order);
        }
        let engine: Engine = serde_json::from_value(state).unwrap();
        let held = Fixed::from_int(120);
        let next = engine.quote(TRADER, BTC, Side::Sell, held + Fixed::from_raw(1));
        assert!(matches!(next, Err(Reject::CloseSpreadCeiling { ceiling_bps: 26 })), "{min_order:?}: {next:?}");
        assert_eq!(engine.quote(TRADER, BTC, Side::Sell, Fixed::from_int(160)).unwrap().declined, None);
        let quote = read(&engine, TRADER, BTC);
        let qtys: Vec<Fixed> = quote.bid.iter().map(|step| step.qty).collect();
        assert_eq!(qtys, [20, 100, 120].map(Fixed::from_int), "{min_order:?}: {quote:?}");
        // Each step's size fills, and so does every smaller order, at no better than its step.
        for units in 1..=120 {
            let qty = Fixed::from_int(units);
            let step = quote.bid.iter().find(|step| step.qty >= qty).expect("a step");
            assert!(step.price <= fitting(&engine, TRADER, BTC, Side::Sell, qty), "{qty}: {step:?}");
        }
    }
}

#[test]
fn a_reversal_side_ends_below_the_first_top_the_ceiling_refuses_where_band_rates_fall() {
    let mut engine = engine();
    let capital = Command::HouseCapital { amount: Fixed::from_int(90_000_000), chain_ref: "0xh".into() };
    let (qty, mid) = (Fixed::from_int(5), Fixed::from_int(100_000));
    let v52 = Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V52 });
    for cmd in [capital, order(TRADER, BTC, Side::Buy, qty, mid, 10_000), v52] {
        apply(&mut engine, T0, cmd);
    }
    // Bands a listing notice admits, each from BTC's launch rate to twice it, that fall at $5m: 2bp
    // to $2m, 8bp to $5m, 4bp to $10m and 8bp above. At level 2, 10bps and 4x, under a 30bps
    // ceiling, a long of 5 BTC sells 25 BTC at 18bps, 40 BTC at 27bps, 55 BTC at 31.1bps, refused,
    // and 105 BTC at 28.7bps, admitted again. A $4m minimum order, 40 BTC, refuses the 25 BTC top
    // for its size, and every reversal below 40 BTC.
    // (minimum order, the first step)
    for (min_order, first) in [(None, Some(Fixed::from_int(25))), (Some("4000000"), None)] {
        let mut state = serde_json::to_value(&engine).unwrap();
        state["markets"]["1"]["spec"]["spread_tiers"] = serde_json::json!([
            { "up_to": "2000000", "tenth_bps": 20 },
            { "up_to": "5000000", "tenth_bps": 80 },
            { "up_to": "10000000", "tenth_bps": 40 },
            { "tenth_bps": 80 },
        ]);
        state["markets"]["1"]["stress"]["level"] = serde_json::json!(2);
        state["markets"]["1"]["stress"]["auto"] = serde_json::json!(2);
        state["close_spread_ceilings"]["1"] = serde_json::json!(30);
        if let Some(min_order) = min_order {
            state["markets"]["1"]["spec"]["min_order_notional"] = serde_json::json!(min_order);
        }
        let engine: Engine = serde_json::from_value(state).unwrap();
        let refused = engine.quote(TRADER, BTC, Side::Sell, Fixed::from_int(55));
        assert!(matches!(refused, Err(Reject::CloseSpreadCeiling { ceiling_bps: 30 })), "{refused:?}");
        assert_eq!(engine.quote(TRADER, BTC, Side::Sell, Fixed::from_int(105)).unwrap().declined, None);
        let quote = read(&engine, TRADER, BTC);
        let last = quote.bid.last().expect("a reversal is quoted");
        if let Some(first) = first {
            assert_eq!(quote.bid[0].qty, first, "{min_order:?}: {quote:?}");
        }
        assert!(last.qty > Fixed::from_int(49) && last.qty < Fixed::from_int(55), "{min_order:?}: {quote:?}");
        // Every size the minimum admits up to the last step, by tenths of a BTC, fills at no better
        // than its step.
        let least = if min_order.is_some() { Fixed::from_int(40) } else { Fixed::ZERO };
        let tenth = Fixed::ONE.div_int(10);
        let sizes = (1..).map(|n| tenth.mul_int(n)).take_while(|qty| *qty < last.qty).chain([last.qty]);
        for qty in sizes.filter(|qty| *qty >= least) {
            let step = quote.bid.iter().find(|step| step.qty >= qty).expect("a step");
            assert!(step.price <= fitting(&engine, TRADER, BTC, Side::Sell, qty), "{qty}: {step:?}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn the_stream_quotes_partial_closes_and_a_reversal_through_the_tiers() {
    let mut rig = Rig::new();
    for cmd in holding_through_every_tier() {
        rig.sequence(cmd);
    }
    rig.subscribe("[1]");
    let quotes = rig.within(INTERVAL).await.expect("the first quotes");
    let step = |step: &serde_json::Value, key: &str| -> Fixed { step[key].as_str().unwrap().parse().unwrap() };
    let bid = quotes[0]["bid"].as_array().unwrap();
    let qtys: Vec<Fixed> = bid.iter().map(|s| step(s, "qty")).collect();
    assert_eq!(qtys[..4], [20, 100, 140, 220].map(Fixed::from_int), "{bid:?}");
    // A sell's steps never improve as they grow, and the close is quoted below the mid.
    let prices: Vec<Fixed> = bid.iter().map(|s| step(s, "price")).collect();
    assert!(prices.windows(2).all(|pair| pair[1] <= pair[0]), "{prices:?}");
    assert_eq!(quotes[0]["close"]["qty"], "120");
    assert!(step(&quotes[0]["close"], "price") < Fixed::from_int(100_000));
}

#[test]
fn a_scored_accounts_quote_names_the_toxicity_add_on_its_prices_include() {
    let mut engine = funded(100_000_000);
    let events =
        apply(&mut engine, T0, Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST }));
    assert_eq!(events.last(), Some(&Event::AdminApplied), "{events:?}");
    let neutral = read(&engine, TRADER, BTC);
    // Scored an hour ago as 25 toxic fills leave an account: a score of about 5.6, the first tier.
    let mut state = serde_json::to_value(&engine).unwrap();
    let key = serde_json::to_value(TRADER).unwrap().as_str().unwrap().to_owned();
    let step = T0 / 3_600_000 - 1;
    state["toxicity_scores"][key] = serde_json::json!({
        "edge": "40000", "weight_squares": "50000000", "fills": "25", "notional": "25000", "step": step
    });
    let mut scored: Engine = serde_json::from_value(state).unwrap();
    scored.restore_indexes();
    let tiered = read(&scored, TRADER, BTC);
    assert_eq!((neutral.toxicity_bps, tiered.toxicity_bps), (0, 2));
    assert_eq!(tiered.toxicity_bps, scored.toxicity_standing(TRADER).unwrap().add_on_bps);
    // Every price is 2 bps of the index further from it, to within the rounding of a fill's cost.
    let add_on = scored.markets()[&BTC].index(scored.now()).unwrap().mid.mul_bps(2);
    assert_eq!((tiered.ask[0].qty, tiered.bid[0].qty), (neutral.ask[0].qty, neutral.bid[0].qty));
    let wider = [tiered.ask[0].price - neutral.ask[0].price, neutral.bid[0].price - tiered.bid[0].price];
    assert!(wider.iter().all(|wider| (*wider - add_on).abs() <= Fixed::from_raw(10)), "{wider:?} against {add_on}");
}

#[test]
fn from_v59_the_steps_follow_the_accounts_own_best_price_bound() {
    let mut engine = funded(100_000_000);
    let events =
        apply(&mut engine, T0, Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST }));
    assert_eq!(events.last(), Some(&Event::AdminApplied), "{events:?}");
    // BTC's first band ends at $2m, and a fresh account's at a quarter of it: 5 BTC at 100,000.
    let fresh = read(&engine, TRADER, BTC);
    assert_eq!(fresh.ask[0].qty, Fixed::from_int(5), "{fresh:?}");
    // $500k counted on each of the last two days reaches tier 1, whose first band ends at half the
    // bound, $1m.
    let mut state = serde_json::to_value(&engine).unwrap();
    let key = serde_json::to_value(TRADER).unwrap().as_str().unwrap().to_owned();
    let today = engine_core::volume_tier::day_of(engine.now());
    let days = [today - 1, today].map(|day| serde_json::json!({"day": day, "volume": "500000"}));
    state["volumes"][key] = serde_json::json!({ "days": days });
    let mut tiered: Engine = serde_json::from_value(state).unwrap();
    tiered.restore_indexes();
    assert_eq!(tiered.volume_tier(TRADER), 1);
    let quote = read(&tiered, TRADER, BTC);
    assert_eq!(quote.ask[0].qty, Fixed::from_int(10), "{quote:?}");
    // An order of that size fills at that step's price: 2bp on all of it.
    let (qty, price) = (quote.ask[0].qty, quote.ask[0].price);
    assert_eq!((price, fitting(&tiered, TRADER, BTC, Side::Buy, qty)), (Fixed::from_int(100_020), price));
}
