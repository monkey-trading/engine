//! Buying, selling back and opening no contracts at the live quote.

use super::*;
use common::close_spread::trade;
use engine_core::binary::BinaryFilled;
use engine_core::event::Reject;
use engine_core::types::Side;

pub fn f(text: &str) -> Fixed {
    text.parse().unwrap()
}

/// The daily whose strike is nearest the index, which prices near a half.
pub fn near_the_money(h: &Harness) -> MarketId {
    let spot = h.engine.markets()[&BTC].mark.expect("BTC is priced");
    ladder(h, ExpiryKind::Daily)
        .into_iter()
        .min_by_key(|id| (h.engine.markets()[id].spec.binary.as_ref().unwrap().strike - spot).abs())
        .expect("a daily is listed")
}

pub fn balance(h: &Harness, client: &Client) -> Fixed {
    h.engine.accounts()[&client.account].balance
}

pub fn held(h: &Harness, client: &Client, market: MarketId) -> Fixed {
    h.engine.accounts()[&client.account].binaries.get(&market).map_or(Fixed::ZERO, |position| position.qty)
}

/// The fill an accepted order made.
pub fn filled(events: &[Event]) -> BinaryFilled {
    events
        .iter()
        .find_map(|event| match event {
            Event::BinaryFilled(fill) => Some(fill.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no fill in {events:?}"))
}

/// The refusal an order met.
pub fn refusal(events: &[Event]) -> String {
    events
        .iter()
        .find_map(|event| match event {
            Event::OrderRejected { reason: Reject::BinaryUnavailable { reason }, .. } => Some(reason.clone()),
            Event::OrderRejected { reason, .. } => Some(format!("{reason:?}")),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no refusal in {events:?}"))
}

pub fn buy(h: &mut Harness, client: &Client, market: MarketId, qty: &str) -> Vec<Event> {
    let ask = h.engine.binary_quote(market).expect("quoted").ask;
    trade(h, client, market, Side::Buy, qty, &ask.to_string())
}

pub fn sell(h: &mut Harness, client: &Client, market: MarketId, qty: &str) -> Vec<Event> {
    let bid = h.engine.binary_quote(market).expect("quoted").bid;
    trade(h, client, market, Side::Sell, qty, &bid.to_string())
}

pub fn market_ready() -> (Harness, Client, MarketId) {
    let (mut h, client) = launched(params());
    set_level(&mut h, LEVEL);
    let market = near_the_money(&h);
    (h, client, market)
}

#[test]
fn a_buy_pays_the_ask_a_contract_at_a_time_and_a_sell_back_receives_the_bid() {
    let (mut h, client, market) = market_ready();
    let quote = h.engine.binary_quote(market).unwrap();
    assert!(quote.bid < quote.mid && quote.mid < quote.ask, "{quote:?}");
    let (cash, house) = (balance(&h, &client), h.engine.house_cash());
    let fill = filled(&buy(&mut h, &client, market, "100"));
    assert_eq!((fill.price, fill.qty, fill.held), (quote.ask, f("100"), f("100")));
    assert_eq!(fill.cash, -quote.ask.mul(f("100")));
    assert_eq!(balance(&h, &client), cash + fill.cash);
    assert_eq!(h.engine.house_cash(), house - fill.cash, "the premium is the house's");
    assert_eq!(held(&h, &client, market), f("100"));
    // The position is a binary holding, not a CFD one, so no margin reads it.
    assert!(h.engine.accounts()[&client.account].positions.is_empty());

    let back = filled(&sell(&mut h, &client, market, "100"));
    assert_eq!((back.price, back.held), (quote.bid, Fixed::ZERO));
    assert_eq!(balance(&h, &client), cash - (quote.ask - quote.bid).mul(f("100")), "the spread is the whole cost");
    assert_eq!(h.engine.house_cash(), house + (quote.ask - quote.bid).mul(f("100")));
    assert!(h.engine.accounts()[&client.account].binaries.is_empty());
}

#[test]
fn a_sell_with_nothing_held_opens_no_at_one_less_the_bid_and_a_buy_closes_it() {
    let (mut h, client, market) = market_ready();
    let quote = h.engine.binary_quote(market).unwrap();
    let cash = balance(&h, &client);
    let open = filled(&sell(&mut h, &client, market, "40"));
    assert_eq!((open.price, open.held), (quote.bid, f("-40")));
    assert_eq!(open.cash, -(Fixed::from_int(1) - quote.bid).mul(f("40")));
    let close = filled(&buy(&mut h, &client, market, "40"));
    assert_eq!((close.price, close.held), (quote.ask, Fixed::ZERO));
    assert_eq!(close.cash, (Fixed::from_int(1) - quote.ask).mul(f("40")));
    assert_eq!(balance(&h, &client), cash - (quote.ask - quote.bid).mul(f("40")));
}

#[test]
fn an_order_that_would_cross_zero_is_refused_and_leaves_everything_as_it_was() {
    let (mut h, client, market) = market_ready();
    buy(&mut h, &client, market, "10");
    let (cash, root) = (balance(&h, &client), h.engine.house_cash());
    let bid = h.engine.binary_quote(market).unwrap().bid;
    let events = trade(&mut h, &client, market, Side::Sell, "11", &bid.to_string());
    assert!(refusal(&events).contains("close first"), "{events:?}");
    assert_eq!((balance(&h, &client), h.engine.house_cash(), held(&h, &client, market)), (cash, root, f("10")));
}

#[test]
fn a_part_contract_is_refused() {
    let (mut h, client, market) = market_ready();
    assert!(refusal(&buy(&mut h, &client, market, "1.5")).contains("whole contracts"));
    assert!(refusal(&buy(&mut h, &client, market, "0")).contains("whole contracts"));
    assert_eq!(held(&h, &client, market), Fixed::ZERO);
}

#[test]
fn the_capacity_a_strike_reports_is_the_most_the_caps_take_of_each_side() {
    let (mut h, client, market) = market_ready();
    let capacity = h.engine.binary_capacity(market).expect("a quoted strike has a capacity");
    assert!(capacity.yes.is_positive() && capacity.no.is_positive());
    // One contract more than the capacity is refused, and exactly the capacity is taken.
    let over = (capacity.yes + Fixed::from_int(1)).to_string();
    assert!(refusal(&buy(&mut h, &client, market, &over)).contains("reached"));
    let events = buy(&mut h, &client, market, &capacity.yes.to_string());
    assert!(events.iter().any(|e| matches!(e, Event::BinaryFilled(_))), "{events:?}");
    assert_eq!(h.engine.binary_capacity(market).unwrap().yes, Fixed::ZERO);
    // The no side of another strike likewise, bought with cash of its own.
    let (_, above) = super::settlement::straddling(&h);
    let client = Client { expires_at: h.ts + 60_000, ..Client::new(0x45) };
    common::close_spread::attest(&mut h, &client);
    common::close_spread::fund(&mut h, &client, "100000");
    let capacity = h.engine.binary_capacity(above).unwrap();
    let over = (capacity.no + Fixed::from_int(1)).to_string();
    let bid = h.engine.binary_quote(above).unwrap().bid;
    assert!(refusal(&trade(&mut h, &client, above, Side::Sell, &over, &bid.to_string())).contains("reached"));
    let events = trade(&mut h, &client, above, Side::Sell, &capacity.no.to_string(), &bid.to_string());
    assert!(events.iter().any(|e| matches!(e, Event::BinaryFilled(_))), "{events:?}");
    let standing = h.engine.binary_standings(client.account);
    assert_eq!(standing.len(), 1);
    assert!(standing.iter().all(|s| s.sell_back.unwrap() < s.paid_per_contract.mul(s.qty.abs())), "{standing:?}");
}
