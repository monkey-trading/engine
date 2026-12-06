//! The caps on what the house could lose, checked when a fill adds.

use super::settlement::{expiry_of, straddling};
use super::trading::{buy, f, filled, held, refusal, sell};
use super::*;
use engine_core::binary::BinaryExpiry;

/// The proposal's parameters with `change` applied to each expiry's terms.
fn capped(change: impl Fn(&mut BinaryExpiry)) -> BinaryParams {
    let mut params = params();
    for underlying in &mut params.underlyings {
        underlying.expiries.iter_mut().for_each(&change);
    }
    params
}

fn ready(params: BinaryParams) -> (Harness, Client) {
    let (mut h, client) = launched(params);
    set_level(&mut h, LEVEL);
    (h, client)
}

#[test]
fn a_strike_stops_taking_contracts_past_its_usdc_ceiling() {
    let (mut h, client) = ready(capped(|e| e.max_strike_payout_usdc = f("150")));
    let (below, _) = straddling(&h);
    assert!(buy(&mut h, &client, below, "100").iter().any(|e| matches!(e, Event::BinaryFilled(_))));
    let events = buy(&mut h, &client, below, "51");
    assert!(refusal(&events).contains("ceiling"), "{events:?}");
    assert_eq!(held(&h, &client, below), f("100"));
    // Up to the ceiling exactly is taken, and the no side has a ceiling of its own.
    assert!(buy(&mut h, &client, below, "50").iter().any(|e| matches!(e, Event::BinaryFilled(_))));
    let above = straddling(&h).1;
    assert!(sell(&mut h, &client, above, "150").iter().any(|e| matches!(e, Event::BinaryFilled(_))));
}

#[test]
fn a_strike_stops_taking_contracts_past_its_share_of_the_houses_capital() {
    // A tenth of a bp of NAV on a strike: with $100m of capital, $10,000 of loss.
    let (mut h, client) = ready(capped(|e| e.max_strike_payout_tenth_bps = 10));
    let (below, _) = straddling(&h);
    let nav = h.engine.house_nav();
    assert!(nav > f("90000000"), "{nav}");
    // Yes contracts of 0.5 or so pay 1: their loss on the house is about half a contract each.
    let events = buy(&mut h, &client, below, "30000");
    assert!(refusal(&events).contains("share of the house's capital"), "{events:?}");
    assert!(buy(&mut h, &client, below, "10000").iter().any(|e| matches!(e, Event::BinaryFilled(_))));
}

#[test]
fn an_expiry_is_capped_at_its_worst_settlement_across_every_strike() {
    // Each strike alone may lose a tenth of a percent, the whole expiry a tenth of that.
    let (mut h, client) = ready(capped(|e| {
        e.max_strike_payout_tenth_bps = 10_000;
        e.max_expiry_payout_tenth_bps = 10;
    }));
    let (below, above) = straddling(&h);
    // Two strikes' yes sides pay together when the index ends above both: their losses add.
    assert!(buy(&mut h, &client, below, "10000").iter().any(|e| matches!(e, Event::BinaryFilled(_))));
    let events = buy(&mut h, &client, above, "30000");
    assert!(refusal(&events).contains("expiry"), "{events:?}");
    // A no contract at the higher strike pays where the yes at the lower one does not: the loss spreads, not adds.
    assert!(sell(&mut h, &client, above, "10000").iter().any(|e| matches!(e, Event::BinaryFilled(_))));
}

#[test]
fn a_fill_that_only_reduces_is_never_refused_by_a_cap() {
    let (mut h, client) = ready(capped(|e| e.max_strike_payout_usdc = f("100")));
    let (below, _) = straddling(&h);
    buy(&mut h, &client, below, "100");
    // The ceiling is reached; selling back some is allowed, and the next buy up to it again.
    assert!(sell(&mut h, &client, below, "40").iter().any(|e| matches!(e, Event::BinaryFilled(_))));
    assert!(buy(&mut h, &client, below, "40").iter().any(|e| matches!(e, Event::BinaryFilled(_))));
    assert!(refusal(&buy(&mut h, &client, below, "1")).contains("ceiling"));
    assert_eq!(filled(&sell(&mut h, &client, below, "100")).held, Fixed::ZERO);
    let _ = expiry_of;
}

#[test]
fn a_reduce_only_market_takes_only_reductions() {
    let (mut h, client) = ready(params());
    let (below, _) = straddling(&h);
    buy(&mut h, &client, below, "10");
    h.operator_admin(AdminCommand::SetReduceOnly { market: Some(below), reduce_only: true });
    assert!(refusal(&buy(&mut h, &client, below, "1")).contains("reduction"));
    assert!(sell(&mut h, &client, below, "10").iter().any(|e| matches!(e, Event::BinaryFilled(_))));
}

#[test]
fn nothing_trades_from_the_cut_off_until_settlement_and_a_buy_needs_cash() {
    let (mut h, client) = ready(params());
    let (below, _) = straddling(&h);
    let poor = Client { expires_at: h.ts + 60_000, ..Client::new(0x31) };
    common::close_spread::attest(&mut h, &poor);
    common::close_spread::fund(&mut h, &poor, "10");
    let events = buy(&mut h, &poor, below, "100");
    assert!(refusal(&events).contains("withdrawable cash"), "{events:?}");
    buy(&mut h, &client, below, "10");
    // Forty-four minutes before expiry, one minute before the cut-off, still trades; at it nothing does.
    let expiry = expiry_of(&h, below);
    h.advance_to(expiry - 46 * 60_000);
    h.price(BTC, "100000");
    set_level(&mut h, LEVEL + 40);
    assert!(sell(&mut h, &client, below, "5").iter().any(|e| matches!(e, Event::BinaryFilled(_))));
    h.advance_to(expiry - 45 * 60_000);
    h.price(BTC, "100000");
    set_level(&mut h, LEVEL + 40);
    assert!(refusal(&sell(&mut h, &client, below, "5")).contains("cut-off"));
    assert!(refusal(&buy(&mut h, &client, below, "5")).contains("cut-off"));
}
