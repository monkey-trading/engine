//! Under a grid, an accepted order's account is checked for close-out once the command's fills are done, before
//! `V117` and from it alike, though from it the legs settle no debt: a reduce-only pair that lowers the requirement
//! passes the order's margin check with no equity test, and when the close's profit fee takes more than it releases,
//! the check after the fills closes the account out in the same command.

use super::*;
use common::portfolio::{group, member};
use common::weekend::{GOLD, OIL};
use engine_core::Fixed;
use engine_core::portfolio::PortfolioGrid;
use engine_core::types::MarketId;

/// A `version` log with BTC and ETH in no group, under a grid of oil and gold: client 1 holds $100k, 10 BTC bought
/// at 40,000 now worth 100,000, and 100 ETH short, ETH marked where the account is $5k above its close-out level.
fn gaining(version: ProtocolVersion) -> (Harness, Client) {
    let commodities = PortfolioGrid {
        groups: vec![group("commodities", 5_000, vec![member(OIL, "1", 20), member(GOLD, "0.9", 20)])],
    };
    let mut h = genesis_with_grid(version, commodities, 750, 0);
    let a = client(&mut h, 1, "100000");
    h.price(BTC, "40000");
    h.price(ETH, "4000");
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "10", "40000"));
    only_fill(&trade(&mut h, &a, ETH, Side::Sell, "100", "4000"));
    h.price(BTC, "100000");
    // Each dollar on ETH costs the account $100 of equity and $5 more of level.
    let (equity, level) = standing(&h, &a);
    let eth = f("4000") + (equity - level - f("5000")).div_int(105);
    assert!(fills(&h.price(ETH, &eth.to_string())).is_empty());
    let (equity, level) = standing(&h, &a);
    assert!(equity > level && equity - level < f("10000"), "{equity} against {level}");
    (h, a)
}

/// The account's equity and its close-out level, half its portfolio requirement.
fn standing(h: &Harness, a: &Client) -> (Fixed, Fixed) {
    let (equity, requirement) = h.engine.equity_and_closeout_requirement(&h.engine.accounts()[&a.account]);
    (equity, requirement.mul_bps(5_000))
}

/// The order: the BTC long closed, whose $600k gain pays a $60k fee, more than the half of its bands it releases,
/// and one ETH bought back.
fn closing_order(h: &Harness, a: &Client) -> engine_core::command::Command {
    let eth = h.engine.markets()[&ETH].mark.expect("ETH is marked").to_string();
    let specs = legs(&[(BTC, Side::Sell, "10", "100000"), (ETH, Side::Buy, "1", &eth)]);
    multi_order(h, a, a.account, nonce(h, a.account), specs, true, Some(10_000))
}

/// The markets the fills among `events` close, each with whether it is a close-out's.
fn closed(events: &[Event]) -> Vec<(MarketId, bool)> {
    fills(events).into_iter().map(|fill| (fill.market, fill.liquidation)).collect()
}

#[test]
fn an_accepted_order_is_followed_by_its_accounts_close_out_before_v117_and_from_it() {
    for version in [V101, super::binaries::V117] {
        let (mut h, a) = gaining(version);
        let events = h.cmd(closing_order(&h, &a));
        assert!(matches!(events.first(), Some(Event::MultiOrderAccepted { .. })), "{version:?}: {events:?}");
        assert_eq!(closed(&events), [(BTC, false), (ETH, false), (ETH, true)], "{version:?}: {events:?}");
        assert!(h.engine.accounts()[&a.account].positions.is_empty(), "{version:?}");
    }
}

#[test]
fn from_v117_the_close_out_after_an_order_is_the_same_unit_by_unit() {
    let (mut h, a) = gaining(super::binaries::V117);
    let cmd = closing_order(&h, &a);
    let (events, _) = common::micro::apply_both_ways(&mut h.engine, h.ts, cmd, true);
    assert_eq!(closed(&events), [(BTC, false), (ETH, false), (ETH, true)], "{events:?}");
}
