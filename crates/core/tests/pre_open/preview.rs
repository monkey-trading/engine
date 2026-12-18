//! An order's preview in a pre-open window answers as the order does: a market order waits, with the window's end and
//! no fill, and what the order refuses in the window the preview refuses, a multi-leg order's legs included.

use engine_core::ReopeningWait;
use engine_core::command::{AdminCommand, Command, OrderKind};
use engine_core::event::{Event, Reject};
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::params::ProtocolParams;
use engine_core::types::{Millis, Side};

use crate::common::batch::{legs, multi_order};
use crate::common::close_spread::{reduce, rest, trade};
use crate::common::events::{only_fill, rejection};
use crate::common::knock_out::{BULL, funded as knock_outs};
use crate::common::levels::{guaranteed, levels, open_with, order_with};
use crate::common::pre_open::{
    ROLLBACK_MS, accepted, genesis, genesis_from, market_kind, resume, rollback, tuesday, windows,
};
use crate::common::toxicity::v54_params;
use crate::common::weekend::{GOLD, OIL};
use crate::common::{Client, Harness, f};

#[test]
fn a_market_order_in_the_window_waits_in_the_preview_as_it_does_on_the_route() {
    let (mut h, a, b) = genesis();
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    only_fill(&trade(&mut h, &a, OIL, Side::Buy, "1000", "70"));
    // Before the window the market is shut, and the preview and the order both refuse it.
    h.advance_to(tuesday(16, 30));
    h.cmd(Command::Tick);
    let preview = h.engine.preview_order(b.account, OIL, Side::Sell, f("100"), false).expect("credited");
    assert_eq!((preview.refused, preview.waits_for_reopening), (Some(Reject::MarketClosed), None));
    assert_eq!(rejection(&trade(&mut h, &b, OIL, Side::Sell, "100", "70")), &Reject::MarketClosed);

    // In the window the preview waits, ending at the open, and prices nothing; the account is as it is.
    h.advance_to(tuesday(16, 56));
    h.cmd(Command::Tick);
    let standing = h.engine.margin_standing(b.account).expect("credited");
    for (side, reduce_only, who) in [(Side::Sell, false, &b), (Side::Sell, true, &a)] {
        let preview = h.engine.preview_order(who.account, OIL, side, f("100"), reduce_only).expect("credited");
        assert_eq!(preview.waits_for_reopening, Some(ReopeningWait { until: tuesday(17, 0) }), "{preview:?}");
        assert_eq!((&preview.fill, &preview.refused), (&None, &None), "{preview:?}");
    }
    let preview = h.engine.preview_order(b.account, OIL, Side::Sell, f("100"), false).expect("credited");
    assert_eq!(
        (preview.initial_margin, preview.maintenance_margin),
        (standing.initial_margin, standing.maintenance_margin)
    );
    // The orders the previews describe are taken to wait.
    assert_eq!(accepted(&trade(&mut h, &b, OIL, Side::Sell, "100", "70")).len(), 1);
    assert_eq!(accepted(&reduce(&mut h, &a, OIL, Side::Sell, "100", "70")).len(), 1);

    // At the open the market takes its price, and the preview prices as it did before the window.
    h.advance_to(tuesday(17, 0));
    h.price(OIL, "68");
    let preview = h.engine.preview_order(b.account, OIL, Side::Buy, f("100"), false).expect("credited");
    assert_eq!(preview.waits_for_reopening, None);
    assert_eq!(preview.fill.expect("priced").mid, f("68"));
}

#[test]
fn a_market_past_its_window_that_awaits_its_index_still_waits_in_the_preview() {
    let (mut h, a, _) = genesis();
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    h.advance_to(tuesday(17, 0));
    h.cmd(Command::Tick);
    assert!(h.engine.awaits_reopening(OIL), "in its session, past its window, with no index yet");
    let preview = h.engine.preview_order(a.account, OIL, Side::Buy, f("100"), false).expect("credited");
    assert_eq!(preview.waits_for_reopening, Some(ReopeningWait { until: tuesday(17, 0) }), "{preview:?}");
    assert_eq!(accepted(&trade(&mut h, &a, OIL, Side::Buy, "100", "70")).len(), 1);
}

#[test]
fn a_full_account_is_refused_in_the_preview_as_on_the_route() {
    let (mut h, a, _) = genesis_from(ProtocolParams { max_resting_orders: 2, ..v54_params() });
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    accepted(&rest(&mut h, &a, OIL, Side::Buy, "100", OrderKind::Limit { price: f("65") }));
    h.advance_to(tuesday(16, 56));
    h.cmd(Command::Tick);
    let free = h.engine.preview_order(a.account, OIL, Side::Buy, f("100"), false).expect("credited");
    assert_eq!((free.waits_for_reopening.is_some(), free.refused), (true, None));
    accepted(&trade(&mut h, &a, OIL, Side::Buy, "100", "70"));
    let full = h.engine.preview_order(a.account, OIL, Side::Buy, f("100"), false).expect("credited");
    assert_eq!(full.refused, Some(Reject::TooManyOrders { max: 2 }), "{full:?}");
    assert_eq!(full.waits_for_reopening, free.waits_for_reopening);
    assert_eq!(rejection(&trade(&mut h, &a, OIL, Side::Buy, "100", "70")), &Reject::TooManyOrders { max: 2 });
}

#[test]
fn a_multi_leg_order_is_refused_in_the_window_in_the_preview_as_on_the_route() {
    let (mut h, a, _) = genesis();
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    h.price(GOLD, "2000");
    h.advance_to(tuesday(16, 56));
    h.cmd(Command::Tick);
    let order = [(OIL, Side::Buy, f("10")), (GOLD, Side::Buy, f("1"))];
    let preview = h.engine.preview_multi_order(a.account, &order, false).expect("credited");
    let refusal = preview.refused.as_ref().expect("refused");
    assert_eq!((refusal.leg, refusal.reason.clone()), (Some(0), Reject::MarketClosed), "{preview:?}");
    let signer = Client { expires_at: h.ts + 60_000, ..Client::new(1) };
    let nonce = h.engine.next_request_nonce(a.account);
    let spec = legs(&[(OIL, Side::Buy, "10", "70"), (GOLD, Side::Buy, "1", "2000")]);
    let events = h.cmd(multi_order(&h, &signer, a.account, nonce, spec, false, None));
    let rejected = Event::MultiOrderRejected { account: a.account, leg: Some(0), reason: Reject::MarketClosed };
    assert!(events.contains(&rejected), "{events:?}");
    assert!(h.engine.accounts()[&a.account].orders.is_empty());
}

#[test]
fn a_knock_out_buy_is_refused_in_the_window_in_the_preview_as_on_the_route() {
    let (mut h, a) = knock_outs();
    let now = in_the_window(&mut h);

    let preview = h.engine.preview_knock_out(a.account, BULL, Side::Buy, f("1"), Some(f("90000"))).expect("credited");
    assert!(matches!(preview.refused, Some(Reject::GuaranteedStopUnavailable { .. })), "{preview:?}");
    assert_eq!(preview.waits_for_reopening, Some(ReopeningWait { until: now + ROLLBACK_MS }), "{preview:?}");
    assert!(preview.fill.is_none() && preview.knock_out.is_none());
    let events = open_with(&mut h, &a, BULL, Side::Buy, "1", "100000", guaranteed("90000"));
    assert_eq!(rejection(&events), preview.refused.as_ref().unwrap(), "{events:?}");
}

/// An order refused for its form or its size in the window is refused in the preview, which then says nothing of waiting.
#[test]
fn an_order_refused_before_it_could_wait_is_refused_in_the_preview_as_on_the_route() {
    let (mut h, a, _) = genesis();
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    h.advance_to(tuesday(16, 56));
    h.cmd(Command::Tick);
    let preview = h.engine.preview_order(a.account, OIL, Side::Buy, f("0"), false).expect("credited");
    assert_eq!((preview.waits_for_reopening, preview.fill.is_none()), (None, true));
    assert!(matches!(preview.refused, Some(Reject::InvalidOrder { .. })), "{preview:?}");
    let events = trade(&mut h, &a, OIL, Side::Buy, "0", "70");
    assert_eq!(rejection(&events), preview.refused.as_ref().unwrap(), "{events:?}");
}

#[test]
fn a_knock_out_sell_with_nothing_to_reduce_is_refused_in_the_window_in_the_preview_as_on_the_route() {
    let (mut h, a) = knock_outs();
    in_the_window(&mut h);
    let preview = h.engine.preview_knock_out(a.account, BULL, Side::Sell, f("1"), None).expect("credited");
    assert!(matches!(preview.refused, Some(Reject::KnockOutUnavailable { .. })), "{preview:?}");
    assert_eq!(preview.waits_for_reopening, None, "{preview:?}");
    let events = order_with(&mut h, &a, BULL, Side::Sell, "1", market_kind("100000"), false, levels(None, None));
    assert_eq!(rejection(&events), preview.refused.as_ref().unwrap(), "{events:?}");
}

/// Names the pre-open windows by notice, as after launch, and resumes the knock-out harness from a rollback, which
/// puts every market in its window; the time it did.
fn in_the_window(h: &mut Harness) -> Millis {
    let due = h.ts + NOTICE_MS;
    let notice = ParamsNotice { pre_open: Some(windows()), effective_at: due, ..ParamsNotice::default() };
    assert_eq!(h.operate(AdminCommand::AnnounceParams(notice)).last(), Some(&Event::AdminApplied));
    h.advance_to(due);
    let params = ProtocolParams { pre_open: Some(windows()), ..h.engine.params().unwrap().clone() };
    assert_eq!(h.operate(AdminCommand::SetParams(params)).last(), Some(&Event::AdminApplied));
    h.price(crate::common::BTC, "100000");
    let (checkpoint, now) = (h.log.len() as u64 - 1, h.ts);
    resume(h, rollback(checkpoint, now, now));
    now
}
