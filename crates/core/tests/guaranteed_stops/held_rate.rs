//! A guaranteed stop already held keeps the rate it was set at, and the margin checks read that rate: a levels request
//! that moves it grows the premium held back by the new rate's less the held one's, and an order that adds to its
//! position counts the whole position's premium at the held rate. The account is tight: 9.4 BTC at 10% margin leave
//! a few thousand dollars of free cash over the premium held back.

use super::distances::{accepted, below, is_insufficient_margin, not_refused};
use crate::common::guaranteed::{SPEC_SLOPE, funded_at};
use crate::common::levels::{closing_price, guaranteed, held, levels, open_with, set};
use crate::common::{BTC, Client, Harness};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

/// 9.4 BTC with a guaranteed stop 300 bp away, which the spec's slope of 0.2 bp a bp prices at 420 tenths of a bp.
fn tight() -> (Harness, Client) {
    let (mut h, a, _) = funded_at(ProtocolVersion::V102, SPEC_SLOPE, 1_000);
    open_with(&mut h, &a, BTC, Side::Buy, "9.4", "100000", levels(None, None));
    let reference = closing_price(&h, &a, BTC);
    assert!(not_refused(&set(&mut h, &a, BTC, below(reference, 300))));
    rate_near(&h, &a, 420);
    (h, a)
}

/// The rate `held` records, which must be within a tenth or two of `expected`: the distance rounds up from a
/// closing price the 9.4 BTC position's spread moves a little.
fn rate_near(h: &Harness, a: &Client, expected: i64) {
    let rate = h.engine.accounts()[&a.account].levels[&BTC].premium_tenth_bps.expect("a rate is recorded");
    assert!((rate - expected).abs() <= 3, "{rate} against {expected}");
}

fn free_cash(h: &Harness, a: &Client) -> f64 {
    h.engine.margin_standing(a.account).unwrap().withdrawable.to_string().parse().unwrap()
}

#[test]
fn moving_a_held_stop_further_out_is_checked_against_the_growth_between_its_recorded_rate_and_the_new_one() {
    let (mut h, a) = tight();
    assert!(free_cash(&h, &a) > 1_500.0);
    // 350 bp is 520 tenths of a bp: the premium grows by about $900, which the free cash holds. Read at the base
    // rate the held premium would be a few hundred dollars and the growth over $4,000.
    let reference = closing_price(&h, &a, BTC);
    assert!(not_refused(&set(&mut h, &a, BTC, below(reference, 350))));
    rate_near(&h, &a, 520);
    // 600 bp is 1,020 tenths: about $5,000 more than the held 520, past the free cash. Read at the new rate the
    // held premium would cancel the growth and the check would pass.
    let before = held(&h, &a, BTC);
    let events = set(&mut h, &a, BTC, below(reference, 600));
    assert!(is_insufficient_margin(&events), "{events:?}");
    assert_eq!(held(&h, &a, BTC), before);
}

#[test]
fn moving_a_held_stop_nearer_releases_premium_at_the_rate_it_was_set_at() {
    let (mut h, a) = tight();
    let reference = closing_price(&h, &a, BTC);
    let before = free_cash(&h, &a);
    assert!(not_refused(&set(&mut h, &a, BTC, below(reference, 200))));
    rate_near(&h, &a, 220);
    assert!(free_cash(&h, &a) > before + 1_500.0);
}

#[test]
fn an_order_adding_to_a_position_counts_the_whole_premium_at_the_rate_its_held_stop_was_set_at() {
    let (mut h, a) = tight();
    let reference = closing_price(&h, &a, BTC);
    let stop = below(reference, 300).stop_loss.unwrap().to_string();
    // Each added BTC needs about $10,000 of margin and $400 of premium at 420 tenths; the account's free cash
    // holds a little over this much. At the base rate the premium on the whole position would be $3,700 less.
    let slack = free_cash(&h, &a);
    let qty = |share: f64| format!("{:.3}", slack / 10_400.0 * share);
    let too_much = open_with(&mut h, &a, BTC, Side::Buy, &qty(1.1), "100000", guaranteed(&stop));
    assert!(is_insufficient_margin(&too_much), "{too_much:?}");
    let fits = open_with(&mut h, &a, BTC, Side::Buy, &qty(0.9), "100000", guaranteed(&stop));
    assert!(accepted(&fits), "{fits:?}");
    rate_near(&h, &a, 420);
}
