//! The first unit of each kind of micro-step of the commands that reach the costly phases, on the launch book: an
//! order, a price that closes accounts out, the ends of an emission period and of a staking epoch, and a daily
//! rollover. Each case runs on a book of its own, as the mass events' do, and everything before its command is applied
//! whole; only the command is run unit by unit, for the input of each kind's first unit (`Selection::EachKind`).
//!
//! A binary expiry's settlement is left out: its units are the cheapest of the kinds, and its book needs days of
//! sequenced time on 360,000 holdings.

use alloy_primitives::B256;
use engine_core::Engine;
use engine_core::command::{Command, Sequenced};
use engine_core::guest::{Binding, Inputs, Selection};
use engine_core::machine::CommandInput;
use engine_core::types::{MarketId, Side};

use crate::common::close_spread::order_command;
use crate::common::launch_book::{
    Book, Mix, NamedCounts, Origin, Weak, WeakKind, benchmark_batch, build, price_command,
};
use crate::common::witness::copy;
use crate::common::{BTC, f};
use crate::write::save;

const NAMED: NamedCounts = NamedCounts { adders: 1, openers: 0, closeouts: 0 };
/// Where a case's emission period and staking epoch end, in milliseconds after the book's clock, as the mass events'.
const START_AFTER_MS: i64 = 15 * 60_000;
const EPOCH_MS: i64 = 25 * 60_000;
/// The price BTC-USD falls to, a tenth below the book's mark.
const CRASH_MID: &str = "90";

/// Every case on a book of `accounts`.
pub fn write_all(accounts: usize) {
    order(accounts);
    crash(accounts);
    period_close(accounts);
    epoch_close(accounts);
    rollover(accounts);
}

/// A market order of a named account, which opens the order's phases, the account's checks and a fill.
fn order(accounts: usize) {
    let mut book = build(&Mix::proposal(accounts), NAMED);
    let price = price_command(&book.h, BTC, "100", book.h.ts);
    book.apply(price);
    let client = &book.named.adders[0];
    let cmd = order_command(&book.h.engine, book.h.ts, client, (BTC, Side::Buy, "1", "100"), false);
    kinds("order", book, cmd);
}

/// A price of BTC-USD a tenth down that closes out a fifth of the accounts holding it.
fn crash(accounts: usize) {
    let weak = Some(Weak { market: BTC, share: 20, kind: WeakKind::FallsBelowAt(f(CRASH_MID)) });
    let mut book = build(&Mix { weak, ..Mix::proposal(accounts) }, NAMED);
    book.h.advance(70_000);
    let others: Vec<MarketId> = book.h.engine.markets().keys().copied().filter(|id| *id != BTC).collect();
    for id in others {
        let cmd = price_command(&book.h, id, "100", book.h.ts);
        book.apply(cmd);
    }
    let cmd = price_command(&book.h, BTC, CRASH_MID, book.h.ts);
    kinds("crash", book, cmd);
}

/// The close of emission period 0, with every account having lost in it.
fn period_close(accounts: usize) {
    let origin = Some(Origin { start_after: START_AFTER_MS, epoch_ms: 24 * 3_600_000 });
    let mut book = build(&Mix { origin, period_losses: true, ..Mix::proposal(accounts) }, NAMED);
    let end = book.h.engine.emissions().expect("emissions are initialised").schedule.period_end(0);
    book.h.advance_to(end - 1);
    book.apply(Command::Tick);
    book.h.advance_to(end);
    kinds("period_close", book, Command::Tick);
}

/// The close of staking epoch 0 with a tenth of the accounts staking, the house above its floor.
fn epoch_close(accounts: usize) {
    let stakers = 10_000.min(accounts / 10);
    let origin = Some(Origin { start_after: START_AFTER_MS, epoch_ms: EPOCH_MS });
    let mix = Mix { origin, stakers, house_capital: 200_000_000, ..Mix::proposal(accounts) };
    let mut book = build(&mix, NAMED);
    let end = book.h.engine.staking().expect("staking is initialised").config.epoch_end(0);
    book.h.advance_to(end - 1);
    book.apply(Command::Tick);
    let frontier = Command::StakingProgress {
        block: 1,
        block_hash: B256::repeat_byte(1),
        block_time: Some(end),
        named_turn: None,
    };
    book.apply(frontier);
    book.h.advance_to(end);
    kinds("epoch_close", book, Command::Tick);
}

/// The first daily rollover, with the benchmark rates published, which finances and checks every position.
fn rollover(accounts: usize) {
    let mut book = build(&Mix::proposal(accounts), NAMED);
    let due = book.h.engine.next_rollover().expect("a rollover is due");
    book.h.advance_to(due - 1);
    let batch = benchmark_batch(&book.h);
    book.operate(batch);
    book.h.advance_to(due);
    kinds("rollover", book, Command::Tick);
}

/// Runs `cmd`, the next command of `book` at its clock, unit by unit from the book's state, and writes the input of the
/// first unit of each kind under `kinds/<case>/`.
fn kinds(case: &str, mut book: Book, cmd: Command) {
    let ts = book.h.ts;
    let mut engine = std::mem::replace(&mut book.h.engine, Engine::new());
    drop(book);
    engine.state_root();
    let lead = copy(&engine);
    let seq = engine.last_seq().map_or(0, |seq| seq + 1);
    let input = CommandInput::new(Sequenced { seq, ts, cmd }, None);
    let mut inputs = Inputs::from_engines(lead, engine, Selection::EachKind);
    let steps = inputs.command(&input, true, Binding::default()).unwrap_or_else(|e| panic!("{case}: {e}"));
    assert!(!steps.is_empty(), "{case}: no unit of a kind");
    for step in &steps {
        save(&format!("kinds/{case}"), step.name().trim_end_matches(".input"), &step.input, &step.statement);
    }
    println!("GUEST case {case}: {} kinds", steps.len());
}
