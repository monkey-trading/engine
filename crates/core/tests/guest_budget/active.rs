//! The active units of the capped state: the work a step does for an account that holds every market, on top of the
//! fixed part every step pays. A launch-book unit says nothing of these, since margin checks and portfolio close-outs
//! do more as an account's positions grow. Each case runs on a family account of `families`, which holds a position in
//! every open market, hedged within each offset group, and a resting order or level in each of its 250 slots:
//!
//! - `order`: a market order, whose risk check reads the account's whole portfolio;
//! - `crash`: a price that takes the account below its close-out level, whose close-out steps through its groups;
//! - `rollover`: the daily rollover, which finances and checks the account with every other.
//!
//! Each case writes the first unit of each kind and the unit of each kind that reads the most entries.

use engine_core::command::{Command, Sequenced};
use engine_core::types::{AccountId, Side};
use engine_core::{Engine, Fixed};

use crate::common::launch_book::publish_benchmarks;
use crate::common::sub_accounts::order_as;
use crate::common::witness::copy;
use crate::common::{BTC, Harness, f};
use crate::families::Family;
use crate::kinds::units;
use crate::state::{MID, State, quote_command};

/// The price BTC-USD falls to: a tenth below the index, as the launch book's crash.
const CRASH_MID: &str = "90";

/// Every case, on the first family's last sub-account, which the crash weakens. The state's clock ends at the
/// rollover.
pub fn write_all(state: &mut State, family: &Family) {
    let account = *family.subs.last().expect("a family has a sub-account");
    let order = capture(&mut state.h, |h| {
        order_as(h, &family.owner, family.subs[0], BTC, Side::Buy, "1", MID, family.owner.account);
    });
    units("active/order", copy(&state.h.engine), state.h.ts, order);

    let weak = weaken(&state.h.engine, account);
    let crash = quote_command(BTC, CRASH_MID, state.h.ts, None);
    let closed =
        copy(&weak).apply(&Sequenced { seq: weak.last_seq().map_or(0, |s| s + 1), ts: state.h.ts, cmd: crash.clone() });
    let closed = closed
        .expect("in sequence")
        .iter()
        .any(|e| matches!(e, engine_core::event::Event::CloseOut { account: a, .. } if *a == account));
    assert!(closed, "the crash closes the weakened account out");
    units("active/crash", weak, state.h.ts, crash);

    let h = &mut state.h;
    let due = h.engine.next_rollover().expect("a rollover is due");
    h.advance_to(due - 1);
    publish_benchmarks(h);
    h.advance_to(due);
    units("active/rollover", copy(&h.engine), due, Command::Tick);
}

/// The command `send` applies to `h`, with `h` left as it was.
fn capture(h: &mut Harness, send: impl FnOnce(&mut Harness)) -> Command {
    let before = copy(&h.engine);
    send(h);
    let cmd = h.log.pop().expect("send applied a command").cmd;
    h.engine = before;
    cmd
}

/// `engine` with `account`'s cash set to what leaves it one dollar below its close-out level once BTC-USD is at
/// `CRASH_MID`, as the launch book's weak accounts are: the level reads the portfolio requirement, which no move of an
/// ungrouped market changes the credit of.
fn weaken(engine: &Engine, account: AccountId) -> Engine {
    let mut bare = engine.accounts()[&account].clone();
    bare.balance = Fixed::ZERO;
    let level = engine.params().expect("parameters").closeout_level_bps;
    let (equity, margin) = engine.equity_and_margin(&bare, Some((BTC, f(CRASH_MID), None)));
    let grid = engine.portfolio_rules().expect("the capped state names a grid");
    let credit = engine.equity_and_margin(&bare, None).1 - engine.portfolio_margin(&bare, grid);
    let cash = (margin - credit).mul_bps(level) - equity - Fixed::ONE;
    let mut state = serde_json::to_value(engine).expect("the engine encodes");
    let key = serde_json::to_value(account).expect("an address encodes").as_str().expect("a string").to_owned();
    state["accounts"][key]["balance"] = serde_json::to_value(cash).expect("cash encodes");
    copy_of(state)
}

/// The engine `state` encodes, with its indexes built.
fn copy_of(state: serde_json::Value) -> Engine {
    let engine: Engine = serde_json::from_value(state).expect("the engine decodes");
    copy(&engine)
}
