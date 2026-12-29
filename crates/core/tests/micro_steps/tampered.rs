//! Continuations whose walks carry what no unit takes: each is refused as malformed before it changes anything, and
//! the continuation it was taken from resumes.

use engine_core::awards::{AwardApproval, Severity};
use engine_core::command::{AdminCommand, Command, OrderKind, Sequenced};
use engine_core::governance::VotedChange;
use engine_core::machine::{CommandInput, Continuation, Phase, StepError};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, OrderId, Side};
use engine_core::{Engine, Fixed};

use crate::common::batch::{legs, multi_order};
use crate::common::close_spread::trade;
use crate::common::events::only_fill;
use crate::common::levels::{levels, open_with, order_with};
use crate::common::micro::{at_phase, copy, replayed};
use crate::common::notes::{governed, pass, vote_in};
use crate::common::oco::{limit, oco, stop};
use crate::common::portfolio::{genesis_with_grid, pairs};
use crate::common::pre_open::{accepted, genesis, tuesday};
use crate::common::weekend::{OIL, client};
use crate::common::{AAPL, BTC, Client, ETH, Harness, f};
use crate::walks::{latest, mid_walk, ten_markets};

/// A suspended walk whose place its child's outcome would move past what it holds, a fill booked at values no fill
/// prices at or against a position the account does not hold, and a multi-order's walk that is not its command's
/// are each refused before they change anything; a booking of more units than the input bound that the account's
/// position accounts for resumes.
#[test]
fn a_continuation_whose_walks_carry_places_or_values_no_unit_takes_is_refused() {
    // A fill closing ten tiny legs, mid-booking.
    let (mut h, a) = latest();
    let buy = OrderKind::Market { quoted: f("100000"), max_slippage_bps: None };
    for _ in 0..10 {
        order_with(&mut h, &a, BTC, Side::Buy, "0.01", buy, false, levels(None, None));
    }
    open_with(&mut h, &a, BTC, Side::Sell, "0.1", "100000", levels(None, None));
    let level = h.engine.params().expect("set").closeout_level_bps;
    let (mut booking, input, taken) = mid_walk(&h.log, "book");
    let account = serde_json::to_value(a.account).unwrap();
    let pair = serde_json::json!([{ "oco": { "account": account, "ids": [1, 2], "mid": "100000", "at": 0 } }]);
    let book_cases: [Case; 8] = [
        ("an FX index on a USD market's fill", &|value| {
            value["program"]["work"][2]["book"]["priced"]["fx"] = "1".into()
        }),
        ("a notional past the bound", &|value| {
            value["program"]["work"][2]["book"]["priced"]["qty"] = "100000000000000000000".into()
        }),
        ("matching past the fill's quantity", &|value| {
            value["program"]["work"][2]["book"]["booked"]["marking"]["left"] = "1000".into()
        }),
        ("matching whose left and matched quantities pass the closing part together", &|value| {
            let marking = &mut value["program"]["work"][2]["book"]["booked"]["marking"];
            marking["left"] = "0.1".into();
            marking["matched"] = "0.1".into();
        }),
        ("a booked position the account does not hold", &|value| {
            value["program"]["work"][2]["book"]["booked"]["position"] = "5".into()
        }),
        ("a fill on the side its quantity does not take", &|value| {
            value["program"]["work"][2]["book"]["exec"]["side"] = "buy".into()
        }),
        ("a check waiting on a close-out past its accounts", &|value| {
            value["program"]["frames"][0]["phase"] = "filled_check".into();
            let root = format!("0x{}", "01".repeat(32));
            value["filled_accounts"] = serde_json::json!({ "checking": { "root": root, "count": 1 } });
            value["program"]["work"] = serde_json::json!([
                { "filled_check": { "count": 1, "at": u64::MAX, "after": account, "level_bps": level } },
                { "close_out": { "account": account, "context": { "price": { "level_bps": level } } } },
            ]);
        }),
        ("a pair's walk under an order's command", &|value| value["program"]["work"] = pair.clone()),
    ];
    refused(&mut booking, &input, &taken, &book_cases);
    // The account sold 0.1 of 0.1 it held: a booking of 1.2bn units it held and sold all of fits the position.
    let mut large = taken.clone();
    let book = &mut large["program"]["work"][2]["book"];
    book["priced"]["qty"] = "1200000000".into();
    book["priced"]["delta"] = "-1200000000".into();
    book["booked"]["held"] = "1200000000".into();
    let continuation = Continuation::decode(&serde_json::to_vec(&large).unwrap()).expect("it decodes");
    booking.step(continuation, &input).expect("a booking its position accounts for resumes");

    // A multi-order closing ten tiny legs, mid-legs.
    let (mut h, a, _) = ten_markets();
    for _ in 0..10 {
        open_with(&mut h, &a, BTC, Side::Buy, "0.01", "100", levels(None, None));
    }
    let specs = [(BTC, Side::Sell, "0.1", "100"), (ETH, Side::Buy, "0.01", "100")];
    let nonce = h.engine.next_request_nonce(a.account);
    h.cmd(multi_order(&h, &a, a.account, nonce, legs(&specs), false, None));
    let (mut multi, input, taken) = mid_walk(&h.log, "multi");
    let multi_cases: [Case; 3] = [
        ("a multi-order's legs other than its command's", &|value| {
            value["program"]["work"][0]["multi"]["req"]["legs"][1]["market"] = 11.into()
        }),
        ("an overlay row past the queue", &|value| {
            let row = serde_json::json!({ "due": 0, "account": value["program"]["work"][0]["multi"]["req"]["account"],
                "market": 1, "side": "buy", "price": "100" });
            value["program"]["work"][0]["multi"]["overlay"]["matched"] = serde_json::json!({ "999999": row })
        }),
        ("a priced leg in another market than its leg's", &|value| {
            value["program"]["work"][0]["multi"]["priced"][0][1]["market"] = 11.into()
        }),
    ];
    refused(&mut multi, &input, &taken, &multi_cases);
}

/// A triggered order's fill that leaves its levels when its caller fires them at once, or checks them when a reopening
/// would leave them, is refused.
#[test]
fn a_continuation_whose_trigger_leaves_levels_its_caller_does_not_is_refused() {
    // A long of 0.1 bought at 100000, then a sell limit below the price, which triggers as it rests: its close matches
    // the buy at its index, so its booking yields under the trigger.
    let (mut h, a) = latest();
    open_with(&mut h, &a, BTC, Side::Buy, "0.1", "100000", levels(None, None));
    let limit = OrderKind::Limit { price: f("99000") };
    order_with(&mut h, &a, BTC, Side::Sell, "0.1", limit, false, levels(None, None));
    let (mut engine, input, taken) = boundary(&h.log, |top| top.get("book").is_some());
    let cases: [Case; 1] = [("a trigger outside a reopening leaving its fill's levels", &|value| {
        let work = value["program"]["work"].as_array_mut().expect("walks");
        let trigger = work.iter_mut().find(|task| task.get("trigger").is_some()).expect("a trigger");
        trigger["trigger"]["leaves_levels"] = true.into();
    })];
    refused(&mut engine, &input, &taken, &cases);
}

/// A multi-order's overlay whose order counter, cash, bets, open times, stress, volume book, matched markout or queued
/// markout its priced legs do not leave is refused.
#[test]
fn a_continuation_whose_multi_order_overlay_its_legs_do_not_leave_is_refused() {
    // A multi-order selling the 0.1 BTC ten buys of 0.01 left, beside a buy of ETH, where the account holds 0.01: its
    // first leg matches each buy.
    let (mut h, a, _) = ten_markets();
    for _ in 0..10 {
        open_with(&mut h, &a, BTC, Side::Buy, "0.01", "100", levels(None, None));
    }
    open_with(&mut h, &a, ETH, Side::Buy, "0.01", "100", levels(None, None));
    let specs = [(BTC, Side::Sell, "0.1", "100"), (ETH, Side::Buy, "0.01", "100")];
    let nonce = h.engine.next_request_nonce(a.account);
    h.cmd(multi_order(&h, &a, a.account, nonce, legs(&specs), false, None));
    let (mut matching, input, taken) =
        boundary(&h.log, |top| top["multi"]["overlay"]["matched"].as_object().is_some_and(|rows| !rows.is_empty()));
    let at =
        taken["program"]["work"][0]["multi"]["overlay"]["matched"].as_object().expect("rows").keys().next().cloned();
    let at = at.expect("a matched row");
    let volume = |value: &mut serde_json::Value, book: serde_json::Value| overlay(value)["parts"]["volume"] = book;
    let matching_cases: [Case; 11] = [
        ("an accepted order with a leg still booking", &|value| {
            value["program"]["work"][0]["multi"]["accepted"] = true.into();
            value["stream"]["earlier"]["group"] = serde_json::Value::Null;
        }),
        ("an order counter past the legs priced", &|value| overlay(value)["parts"]["next_order_id"] = u64::MAX.into()),
        ("cash the account gains and the house does not lose", &|value| {
            overlay(value)["parts"]["acct"]["balance"] = "1000000000000".into()
        }),
        ("a stress level past the stress table", &|value| {
            overlay(value)["parts"]["markets"][0]["stress"]["level"] = 99.into()
        }),
        ("a matched markout matched past what its leg took", &|value| {
            overlay(value)["matched"][&at]["matched"] = "1000000000000".into()
        }),
        ("a matched markout of another account", &|value| {
            overlay(value)["matched"][&at]["account"] = serde_json::to_value(AccountId([9; 20])).unwrap()
        }),
        ("a bet the account does not hold", &|value| {
            overlay(value)["parts"]["acct"]["binaries"] = serde_json::json!({ "11": { "qty": "1", "entry": "1" } })
        }),
        ("no open time for a position the legs have not traded", &|value| {
            overlay(value)["parts"]["acct"]["opened_at"].as_object_mut().expect("open times").remove(&ETH.to_string());
        }),
        ("a stress clock before the epoch", &|value| {
            overlay(value)["parts"]["markets"][0]["stress"]["auto_since"] = i64::MIN.into()
        }),
        ("a volume day before the epoch", &|value| {
            volume(value, serde_json::json!({ "days": [{ "day": i64::MIN, "volume": "0" }] }))
        }),
        ("a closing lot whose matured units pass its quantity", &|value| {
            let lot = serde_json::json!({ "market": BTC, "side": "sell", "index": "100", "closed_at": 0, "leg": "0.01",
                "matured_leg": "0.01", "qty": "0", "notional": "0" });
            volume(value, serde_json::json!({ "closing": [lot] }))
        }),
    ];
    refused(&mut matching, &input, &taken, &matching_cases);
    let (mut queued, input, taken) =
        boundary(&h.log, |top| top["multi"]["overlay"]["queued"].as_array().is_some_and(|rows| !rows.is_empty()));
    let queued_cases: [Case; 3] = [
        ("a queued markout of more than its leg", &|value| overlay(value)["queued"][0]["qty"] = "1000".into()),
        ("a queued markout no leg priced at", &|value| overlay(value)["queued"][0]["price"] = "7".into()),
        ("a queued markout with a part below zero that keeps its sum", &|value| {
            let row = &mut overlay(value)["queued"][0];
            let open = row["open"].as_str().map_or(Fixed::ZERO, f);
            row["matched"] = (row["matched"].as_str().map_or(Fixed::ZERO, f) - f("1")).to_string().into();
            row["open"] = (open + f("1")).to_string().into();
        }),
    ];
    refused(&mut queued, &input, &taken, &queued_cases);
}

/// A level's firing at a price past the bound, or carrying a guaranteed close its position does not give, is refused.
#[test]
fn a_continuation_firing_a_level_at_values_its_position_does_not_give_is_refused() {
    // A long of 0.05 bought at 98000 and 0.05 at 100000 with a stop loss at 99000, which 98000 fires: the stop's
    // close matches the buy at its index, so its booking yields under the firing.
    let (mut h, _) = latest();
    let holder = client(&mut h, 10, "100000");
    h.price(BTC, "98000");
    open_with(&mut h, &holder, BTC, Side::Buy, "0.05", "98000", levels(None, None));
    h.price(BTC, "100000");
    open_with(&mut h, &holder, BTC, Side::Buy, "0.05", "100000", levels(None, Some("99000")));
    h.price(BTC, "98000");
    let (mut engine, input, taken) = mid_walk(&h.log, "book");
    assert!(taken["program"]["work"][2]["level_fire"]["firing"].is_object(), "{taken}");
    let cases: [Case; 2] = [
        ("a firing at a price past the bound", &|value| {
            value["program"]["work"][2]["level_fire"]["firing"]["price"] = "100000000000000".into()
        }),
        ("a guaranteed close of more units than the position", &|value| {
            value["program"]["work"][2]["level_fire"]["firing"]["close"] = serde_json::json!({
                "qty": "1000000000000000", "level": "99000", "closing_price": "1", "premium": "0" });
        }),
    ];
    refused(&mut engine, &input, &taken, &cases);
}

/// A portfolio close-out's member the account does not hold as the step took it is refused.
#[test]
fn a_continuation_closing_out_a_member_the_account_does_not_hold_is_refused() {
    let mut h = genesis_with_grid(ProtocolVersion::V81, pairs(5_000), 750, 0);
    let a = client(&mut h, 1, "241000");
    h.price(BTC, "100000");
    h.price(ETH, "4000");
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "10", "100000"));
    only_fill(&trade(&mut h, &a, ETH, Side::Sell, "250", "4000"));
    h.price(AAPL, "200");
    only_fill(&trade(&mut h, &a, AAPL, Side::Buy, "1000", "200"));
    // AAPL closes first, then the pair whole, BTC before ETH.
    h.price(ETH, "5200");
    let (mut engine, input, taken) =
        boundary(&h.log, |top| top["close_out"]["members"].as_array().is_some_and(|members| !members.is_empty()));
    let cases: [Case; 2] = [
        ("a member of no units", &|value| top(value)["close_out"]["members"][0][1]["qty"] = "0".into()),
        ("a close-out at another level than the parameters'", &|value| {
            top(value)["close_out"]["context"]["price"]["level_bps"] = 1.into()
        }),
    ];
    refused(&mut engine, &input, &taken, &cases);
}

/// A pair's leg left to check that names a market order waiting for its market's reopening is refused.
#[test]
fn a_continuation_triggering_a_waiting_market_order_as_a_pair_leg_is_refused() {
    let (mut h, a, _) = genesis();
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    h.price(BTC, "100000");
    // Oil enters its window before the open, where A's market order waits.
    h.advance_to(tuesday(16, 55));
    h.cmd(Command::Tick);
    h.advance(60_000);
    let waiting = trade_waiting(&mut h, &a);
    h.price(BTC, "100000");
    // A pair whose first leg, a buy limit above the price, fills as it rests and cancels the second.
    let legs = [limit(1, BTC, Side::Buy, "0.1", "101000"), stop(2, BTC, Side::Sell, "0.1", "90000")];
    oco(&mut h, &a, legs);
    let (mut engine, input, taken) = boundary(&h.log, |top| top["oco"]["at"] == 1);
    let cases: [Case; 1] = [("a waiting market order as the leg left", &|value| {
        value["program"]["work"][0]["oco"]["ids"][1] = waiting.into()
    })];
    refused(&mut engine, &input, &taken, &cases);
}

/// A passed change's own walk under way beside walks its action would set off is refused, while the walk alone
/// resumes.
#[test]
fn a_continuation_running_walks_beside_a_passed_change_s_own_walk_is_refused() {
    let mut h = governed(ProtocolVersion::LATEST, "90000000");
    let award = |advisory: &str| {
        AdminCommand::ApproveAward(AwardApproval {
            recipient: AccountId([0x7e; 20]),
            severity: Severity::Low,
            advisory: advisory.into(),
            amount: Severity::Low.amount(),
        })
    };
    // An award queued before, which the next approval's search compares in a unit of its own.
    vote_in(&mut h, 6, &award("GHSA-cccc-0001"));
    let command = award("GHSA-cccc-0002");
    pass(&mut h, 7, false, &command);
    h.advance(NOTICE_MS);
    while h.engine.catch_up_pending(h.ts) {
        h.cmd(Command::Tick);
    }
    let voted = Command::ApplyProposal(Box::new(VotedChange { proposal: 7, command }));
    let mut engine = copy(&h.engine);
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: voted }, None);
    let dispatch = at_phase(&mut engine, &input, Phase::Dispatch);
    let searching = engine.step(dispatch, &input).expect("the award's first unit").0;
    let taken: serde_json::Value = serde_json::from_slice(&searching.encode()).expect("an encoding");
    assert_eq!(taken["program"]["locals"]["voted"], serde_json::json!({ "award": { "next": 1 } }), "{taken}");
    let cases: [Case; 1] = [("a close-out check beside the award's search", &|value| {
        value["program"]["work"] =
            serde_json::json!([{ "admin": { "walks": [{ "closeouts": "all" }], "applied": true } }])
    })];
    refused(&mut engine, &input, &taken, &cases);
}

/// A step refused before its unit runs leaves the engine's clock as it found it: a continuation of a command stamped a
/// day on, refused as malformed, matures none of an account's pending volume.
#[test]
fn a_refused_step_leaves_the_clock_as_it_was() {
    let (mut h, a) = latest();
    open_with(&mut h, &a, BTC, Side::Buy, "0.1", "100000", levels(None, None));
    let standing = h.engine.volume_standing(a.account);
    let ts = h.ts + 24 * 60 * 60 * 1000;
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts, cmd: Command::Tick }, None);
    let continuation = Continuation::init(input.sequenced().seq, ts, input.commitment(), true);
    let mut value: serde_json::Value = serde_json::from_slice(&continuation.encode()).expect("an encoding");
    value["units"] = (u64::MAX - 1).into();
    let malformed = Continuation::decode(&serde_json::to_vec(&value).unwrap()).expect("it decodes");
    let refused = h.engine.step(malformed, &input).map(|(_, report)| report);
    assert_eq!(refused, Err(StepError::Malformed));
    assert_eq!(h.engine.volume_standing(a.account), standing, "the refused step moved the clock");
}

// ── Helpers ──

/// The walk on top of a continuation's encoding.
fn top(value: &mut serde_json::Value) -> &mut serde_json::Value {
    value["program"]["work"].as_array_mut().and_then(|work| work.last_mut()).expect("a walk")
}

/// The overlay of the multi-order on top of a continuation's encoding.
fn overlay(value: &mut serde_json::Value) -> &mut serde_json::Value {
    &mut top(value)["multi"]["overlay"]
}

/// A tampering: what it does, and its edit of a continuation's encoding.
pub(crate) type Case<'a> = (&'a str, &'a dyn Fn(&mut serde_json::Value));

/// A's market order for 100 oil, waiting in oil's window: its id.
fn trade_waiting(h: &mut Harness, a: &Client) -> OrderId {
    let events = trade(h, a, OIL, Side::Buy, "100", "70");
    accepted(&events)[0]
}

/// Steps `engine` from each case's edit of `taken`, checking each is refused as malformed with nothing changed, then
/// from `taken` itself.
pub(crate) fn refused(engine: &mut Engine, input: &CommandInput, taken: &serde_json::Value, cases: &[Case]) {
    let root = engine.state_root();
    for (case, edit) in cases {
        let mut value = taken.clone();
        edit(&mut value);
        let refused = Continuation::decode(&serde_json::to_vec(&value).unwrap())
            .map_err(|_| StepError::Malformed)
            .and_then(|continuation| engine.step(continuation, input).map(|(_, report)| report));
        assert_eq!(refused, Err(StepError::Malformed), "{case}");
        assert_eq!(engine.state_root(), root, "{case} changed nothing");
    }
    let continuation = Continuation::decode(&serde_json::to_vec(taken).unwrap()).expect("it decodes");
    engine.step(continuation, input).expect("the continuation as taken resumes");
}

/// The engine, the input and the continuation's encoding at the first unit boundary of the last command of `log`
/// whose walk on top `top` picks.
fn boundary(log: &[Sequenced], top: impl Fn(&serde_json::Value) -> bool) -> (Engine, CommandInput, serde_json::Value) {
    let (last, before) = log.split_last().expect("commands");
    let mut engine = replayed(before);
    let input = CommandInput::new(last.clone(), None);
    let mut continuation = Continuation::init(last.seq, last.ts, input.commitment(), true);
    loop {
        continuation = engine.step(continuation, &input).expect("a unit").0;
        let value: serde_json::Value = serde_json::from_slice(&continuation.encode()).expect("an encoding");
        if value["program"]["work"].as_array().and_then(|work| work.last()).is_some_and(&top) {
            return (engine, input, value);
        }
        assert!(continuation.halted().is_none(), "the command has no such walk");
    }
}
