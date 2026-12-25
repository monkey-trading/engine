//! A refused order leaves the account, the markets and the house as a command that spent only its nonce would.
//! Each case runs the order on a log, and a cancel-all of an account with nothing resting, on the same nonce at
//! the same seq and time, on a copy of it: the two engines must encode the same state, hold the same root, and
//! keep the same derived indexes, after legs that filled, closed, matched round trips and queued markouts
//! before the refusal.

use super::*;
use engine_core::Engine;
use engine_core::command::{AdminCommand, Sequenced};
use engine_core::emissions::{EmissionSchedule, TokenUnits};
use engine_core::{CloseoutOracle, Fixed};

use common::batch::cancel_all;
use common::levels::{levels, open_with, trailing};

/// Sends `specs`, which must be refused, and checks the engine is that of a command that only used the nonce.
pub(super) fn refused_as_if_not_run(
    h: &mut Harness,
    a: &Client,
    specs: Vec<MultiLeg>,
    reduce_only: bool,
) -> (Option<u32>, Reject) {
    refused_with_control(h, a, specs, reduce_only).0
}

/// `refused_as_if_not_run`, also returning the control engine, which later commands can be sent to beside `h`.
fn refused_with_control(
    h: &mut Harness,
    a: &Client,
    specs: Vec<MultiLeg>,
    reduce_only: bool,
) -> ((Option<u32>, Reject), Engine) {
    let n = nonce(h, a.account);
    let cmd = multi_order(h, a, a.account, n, specs, reduce_only, None);
    refused_command(h, (a, a.account), cmd)
}

/// Sequences `cmd`, a multi-leg order `signer` signed for `account`, which must be refused, and checks the engine
/// is that of a cancel-all of the same account on the same nonce.
pub(super) fn refused_command(
    h: &mut Harness,
    (signer, account): (&Client, AccountId),
    cmd: engine_core::command::Command,
) -> ((Option<u32>, Reject), Engine) {
    let mut control = replayed(h);
    let (seq, ts, n) = (h.log.len() as u64, h.ts, nonce(h, account));
    let events = h.cmd(cmd);
    let (leg, reason) = rejected(&events);
    let refusal = (leg, reason.clone());
    control.apply(&Sequenced { seq, ts, cmd: cancel_all(signer, account, n) }).expect("in sequence");
    assert_same(&mut h.engine, &mut control);
    (refusal, control)
}

fn assert_same(engine: &mut Engine, control: &mut Engine) {
    let encoded = |engine: &Engine| serde_json::to_value(engine).expect("an engine encodes");
    assert_eq!(encoded(engine), encoded(control), "the encoded state");
    assert_eq!(engine.state_root(), control.state_root(), "the state root");
    assert!(engine.indexes_match_restore(), "the derived indexes equal what a rebuild gives");
    assert!(engine.trails_match_rebuild(), "the trail index is what a rebuild gives");
    assert!(engine.level_schedules_are_current(), "the levels index schedules what the restored books say");
    assert_eq!(engine.accounts(), control.accounts());
    assert!(engine.guaranteed_notional_matches(), "every market's guaranteed notional is its accounts' sum");
    assert!(engine.binary_holders_match_holdings(), "each binary market's holders are the accounts holding it");
    assert!(engine.strike_books_match_holdings(), "each strike's book is its holdings' sum");
    assert_eq!(engine.fill_times(), control.fill_times(), "the command booked no fill");
}

/// A `V101` book with MONKEY emissions started, so fills accumulate period results.
fn emitting(amount: &str) -> (Harness, Client) {
    let (mut h, a) = book(V101, amount);
    let schedule = EmissionSchedule { start_ms: h.ts, period_budget: TokenUnits(1_000_000_000_000_000_000_000) };
    h.operator_admin(AdminCommand::InitEmissions(schedule));
    h.engine.set_closeout_oracle(CloseoutOracle { verify: true, ..CloseoutOracle::default() });
    (h, a)
}

#[test]
fn a_leg_over_its_slippage_bound_undoes_the_legs_before_it() {
    let (mut h, a) = emitting("500000");
    // The ETH sell quotes far above its price, so it slips after the BTC buy has filled.
    let specs = legs(&[PAIR[0], (ETH, Side::Sell, "100", "5000")]);
    let (leg, reason) = refused_as_if_not_run(&mut h, &a, specs, false);
    assert_eq!(leg, Some(1));
    assert!(matches!(reason, Reject::Slippage { .. }), "{reason:?}");
}

#[test]
fn the_client_may_tighten_the_slippage_bound_and_the_markets_own_caps_it() {
    let (mut h, a) = emitting("500000");
    // 75 bps adverse is past the market's own bound whatever the client asks for.
    let far = legs(&[PAIR[0], (ETH, Side::Sell, "100", "4030")]);
    let events = send(&mut h, &a, far, false, Some(1_000_000));
    assert!(
        matches!(rejected(&events), (Some(1), Reject::Slippage { .. })),
        "the market's bound caps the client's: {events:?}"
    );
    // About 11 bps adverse is inside the market's bound and outside a client's 5 bp: refused with it, filled without.
    let near = legs(&[PAIR[0], (ETH, Side::Sell, "100", "4004")]);
    let events = send(&mut h, &a, near, false, Some(5));
    assert!(matches!(rejected(&events), (Some(1), Reject::Slippage { .. })), "{events:?}");
    let near = legs(&[PAIR[0], (ETH, Side::Sell, "100", "4004")]);
    assert_eq!(fills(&send(&mut h, &a, near, false, None)).len(), 2);
}

#[test]
fn a_leg_over_the_houses_capacity_undoes_the_legs_before_it() {
    let (mut h, a) = emitting("500000");
    let specs = legs(&[PAIR[0], (ETH, Side::Sell, "100000000", "4000")]);
    let (leg, reason) = refused_as_if_not_run(&mut h, &a, specs, false);
    assert_eq!((leg, reason), (Some(1), Reject::HouseCapacity));
}

#[test]
fn an_order_over_its_combined_margin_undoes_every_leg() {
    let (mut h, a) = emitting("60000");
    let specs = legs(&[(BTC, Side::Buy, "10", "100000"), (ETH, Side::Sell, "500", "4000")]);
    let (leg, reason) = refused_as_if_not_run(&mut h, &a, specs, false);
    assert!(leg.is_none() && matches!(reason, Reject::InsufficientMargin { .. }), "{reason:?}");
}

#[test]
fn a_refusal_restores_a_close_that_realised_profit_and_matched_round_trips() {
    let (mut h, a) = emitting("500000");
    // A BTC long opened at 100,000 and a pending BTC buy, then a gain: the order's BTC sell closes it at a
    // profit, matches the buy's markout as a round trip and pays the profit fee, and its ETH leg slips.
    assert_eq!(fills(&send(&mut h, &a, legs(&[PAIR[0], (ETH, Side::Buy, "1", "4000")]), false, None)).len(), 2);
    h.advance(10_000);
    h.price(BTC, "102000");
    h.price(ETH, "4000");
    assert_eq!(only_fill(&trade(&mut h, &a, BTC, Side::Buy, "1", "102000")).market, BTC);
    let specs = legs(&[(BTC, Side::Sell, "2", "102000"), (ETH, Side::Buy, "1", "3000")]);
    let (leg, reason) = refused_as_if_not_run(&mut h, &a, specs, false);
    assert!(leg == Some(1) && matches!(reason, Reject::Slippage { .. }), "{reason:?}");
}

#[test]
fn a_refusal_restores_a_flip_a_full_close_and_the_house() {
    let (mut h, a) = emitting("500000");
    assert_eq!(fills(&send(&mut h, &a, legs(&PAIR), false, None)).len(), 2);
    let before: Fixed = h.engine.house_nav();
    // BTC flips from long 4 to short 2 and ETH closes out entirely, then a reduce-only-free third market leg
    // is refused as unlisted-by-price: AAPL has no price.
    let specs =
        legs(&[(BTC, Side::Sell, "6", "100000"), (ETH, Side::Buy, "100", "4000"), (AAPL, Side::Buy, "1", "200")]);
    let (leg, reason) = refused_as_if_not_run(&mut h, &a, specs, false);
    assert_eq!(leg, Some(2));
    assert!(matches!(reason, Reject::NoPrice { .. } | Reject::MarketClosed), "{reason:?}");
    assert_eq!(h.engine.house_nav(), before);
}

#[test]
fn a_reduce_only_leg_with_nothing_to_reduce_undoes_the_leg_before_it() {
    let (mut h, a) = emitting("500000");
    assert_eq!(fills(&trade(&mut h, &a, BTC, Side::Buy, "4", "100000")).len(), 1);
    let specs = legs(&[(BTC, Side::Sell, "4", "100000"), (ETH, Side::Buy, "100", "4000")]);
    let (leg, reason) = refused_as_if_not_run(&mut h, &a, specs, true);
    assert_eq!((leg, reason), (Some(1), Reject::ReduceOnly));
}

/// Two venues' quotes of `mid` for `market`, stamped `ts`.
fn quote_command(ts: i64, market: u32, mid: &str) -> engine_core::command::Command {
    let quotes = ["venue0", "venue1"].map(|source| common::quote(source, mid, ts)).to_vec();
    engine_core::command::Command::Prices { market, quotes }
}

/// Sends `command` to `h` and, as sequenced there, to `control`; the events they share.
fn both(h: &mut Harness, control: &mut Engine, command: engine_core::command::Command) -> Vec<Event> {
    let events = h.cmd(command);
    let again = control.apply(h.log.last().expect("just sequenced")).expect("in sequence");
    assert_eq!(events, again, "the two engines answer alike");
    events
}

#[test]
fn a_refusal_restores_the_levels_a_leg_removed_so_a_later_price_fires_them() {
    let (mut h, a) = emitting("500000");
    let opened = open_with(&mut h, &a, BTC, Side::Buy, "4", "100000", levels(None, Some("90000")));
    assert_eq!(fills(&opened).len(), 1, "{opened:?}");
    // The BTC leg closes the position and removes its stop; the ETH leg slips.
    let specs = legs(&[(BTC, Side::Sell, "4", "100000"), (ETH, Side::Sell, "1", "9000")]);
    let ((leg, reason), mut control) = refused_with_control(&mut h, &a, specs, false);
    assert!(leg == Some(1) && matches!(reason, Reject::Slippage { .. }), "{reason:?}");
    // BTC falls through the stop: it fires on both engines, from the index the rollback put back.
    h.advance(1_000);
    let ts = h.ts;
    let events = both(&mut h, &mut control, quote_command(ts, BTC, "89000"));
    assert!(events.iter().any(|event| matches!(event, Event::PositionLevelTriggered { .. })), "{events:?}");
    assert_same(&mut h.engine, &mut control);
}

#[test]
fn a_reducing_order_that_raises_the_requirement_past_equity_is_refused_whole() {
    let (mut h, a) = book(V101, "60000");
    assert_eq!(
        fills(&send(
            &mut h,
            &a,
            legs(&[(BTC, Side::Buy, "10", "100000"), (ETH, Side::Sell, "250", "4000")]),
            false,
            None
        ))
        .len(),
        2
    );
    // Closing the BTC leg and shaving the ETH one leaves a lone $1M short whose bands the equity cannot meet.
    let specs = legs(&[(BTC, Side::Sell, "10", "100000"), (ETH, Side::Buy, "1", "4000")]);
    let (leg, reason) = refused_as_if_not_run(&mut h, &a, specs, true);
    assert!(leg.is_none() && matches!(reason, Reject::InsufficientMargin { .. }), "{reason:?}");
    // Halving both legs lowers the requirement, so it is never checked.
    let half = legs(&[(BTC, Side::Sell, "5", "100000"), (ETH, Side::Buy, "125", "4000")]);
    assert_eq!(fills(&send(&mut h, &a, half, true, None)).len(), 2);
}

#[test]
fn a_refusal_restores_the_level_schedule_a_consumed_opening_lot_moved() {
    let (mut h, a) = emitting("500000");
    // A BTC opening lot waits to count its volume; a later ETH position, whose lot matures after it, keeps a stop.
    assert_eq!(fills(&trade(&mut h, &a, BTC, Side::Buy, "4", "100000")).len(), 1);
    h.advance(30_000);
    h.price(BTC, "100000");
    h.price(ETH, "4000");
    let eth = open_with(&mut h, &a, ETH, Side::Sell, "100", "4000", levels(None, Some("4400")));
    assert_eq!(fills(&eth).len(), 1, "{eth:?}");
    // The BTC leg closes that lot's position, which moves the account's next volume check; the ETH leg slips.
    let specs = legs(&[(BTC, Side::Sell, "4", "100000"), (ETH, Side::Buy, "1", "3000")]);
    let (leg, reason) = refused_as_if_not_run(&mut h, &a, specs, false);
    assert!(leg == Some(1) && matches!(reason, Reject::Slippage { .. }), "{reason:?}");
}

#[test]
fn a_refusal_restores_the_trailing_stop_a_leg_released_so_a_later_price_fires_it() {
    let (mut h, a) = emitting("500000");
    let opened = open_with(&mut h, &a, BTC, Side::Buy, "4", "100000", trailing(None, Some(200)));
    assert_eq!(fills(&opened).len(), 1, "{opened:?}");
    // The BTC leg closes the position and releases its trail; the ETH leg slips.
    let specs = legs(&[(BTC, Side::Sell, "4", "100000"), (ETH, Side::Sell, "1", "9000")]);
    let ((leg, reason), mut control) = refused_with_control(&mut h, &a, specs, false);
    assert!(leg == Some(1) && matches!(reason, Reject::Slippage { .. }), "{reason:?}");
    // BTC falls well through the trail: it fires on both engines, from the index the rollback put back.
    h.advance(1_000);
    let ts = h.ts;
    let events = both(&mut h, &mut control, quote_command(ts, BTC, "95000"));
    assert!(events.iter().any(|event| matches!(event, Event::PositionLevelTriggered { .. })), "{events:?}");
    assert_same(&mut h.engine, &mut control);
}

#[test]
fn a_refusal_restores_the_trails_a_leg_released_by_turning_a_position_and_one_it_only_reduced() {
    let (mut h, a) = emitting("500000");
    for (market, side, quoted) in [(BTC, Side::Buy, "100000"), (ETH, Side::Buy, "4000")] {
        let qty = if market == BTC { "4" } else { "100" };
        let opened = open_with(&mut h, &a, market, side, qty, quoted, trailing(None, Some(300)));
        assert_eq!(fills(&opened).len(), 1, "{opened:?}");
    }
    // The BTC leg turns the position over to a short, releasing its trail; the ETH leg only reduces its own; the
    // third market's leg slips. Both trails are checked against a rebuild, with a price past each.
    let specs = legs(&[(BTC, Side::Sell, "6", "100000"), (ETH, Side::Sell, "10", "4000"), (AAPL, Side::Buy, "1", "1")]);
    let (leg, reason) = refused_as_if_not_run(&mut h, &a, specs, false);
    assert!(leg == Some(2), "{reason:?}");
}
