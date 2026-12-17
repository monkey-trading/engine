//! Captures one command of each kind a checkpoint interval holds, on a launch book (engine-core's
//! `tests/common/launch_book`) of `ZKREPLAY_ACCOUNTS` accounts, 100k by default, at the latest
//! protocol version: market orders opening a position and adding to an account that holds every
//! market, a limit order, its cancel, a deposit, a withdrawal, a price that moves nothing, a price
//! that closes out an account holding every market, the operator's signed benchmark rates, a tick
//! with nothing due and the daily rollover. Each capture lands under `$CAPTURE_DIR` (`capture.rs`).
//!
//! `CAPTURE_DIR=<dir> cargo test --release --test commands -- --ignored --nocapture`

#[path = "../capture/capture.rs"]
mod capture;
#[path = "../build/core-tests/common/mod.rs"]
#[allow(dead_code, unused_imports)]
mod common;

use common::close_spread::evidence;
use common::launch_book::{
    Book, CLOSEOUT_MARKET, MARK, Mix, NamedCounts, benchmark_batch, build, closeout_mark, price_command,
};
use common::session_keys::trade_cmd;
use common::{BTC, Client, f};
use engine_core::access::AccessDeposit;
use engine_core::command::{Command, OrderKind, OrderRequest, WithdrawalRequest};
use engine_core::eip712;
use engine_core::event::Event;
use engine_core::types::{MarketId, Side};

const NAMED: NamedCounts = NamedCounts { adders: 4, openers: 4, closeouts: 2 };

fn accounts() -> usize {
    std::env::var("ZKREPLAY_ACCOUNTS").ok().map_or(100_000, |n| n.parse().expect("a count"))
}

/// Applies `cmd`, capturing it as `case` when `CAPTURE_DIR` is set, and prints what the close-out index
/// did for it: the keys it made, the key ends a price crossed and the accounts whose headroom moved. A
/// capture takes the post-state root itself, so only a run without `CAPTURE_DIR` also prints what that
/// root rehashed and how long it took (`results/root_work_100k.txt`).
fn capture(book: &mut Book, case: &str, cmd: Command) -> Vec<Event> {
    book.h.engine.state_root();
    let before = book.h.engine.closeout_coverage();
    capture::arm();
    let events = book.apply(cmd);
    capture::disarm();
    capture::name(case);
    let after = book.h.engine.closeout_coverage();
    let root = if std::env::var_os("CAPTURE_DIR").is_some() {
        "root=taken_by_the_capture".to_string()
    } else {
        let began = std::time::Instant::now();
        book.h.engine.state_root();
        let root_us = began.elapsed().as_micros();
        let work = book.h.engine.last_root_work().unwrap_or_default();
        format!("root_leaves={} root_nodes={} root_us={root_us}", work.leaves, work.nodes)
    };
    println!(
        "CAPTURED {case} events={} {root} keys={} price_crossings={} headroom_moves={}",
        events.len(),
        after.keys - before.keys,
        after.price_crossings - before.price_crossings,
        after.headroom_moves - before.headroom_moves,
    );
    events
}

fn request(client: &Client, kind: OrderKind) -> OrderRequest {
    OrderRequest {
        account: client.account,
        client_id: 7,
        market: BTC,
        side: Side::Buy,
        qty: f("50"),
        kind,
        reduce_only: false,
        auth: None,
        take_profit: None,
        stop_loss: None,
        trail_bps: None,
        guaranteed_stop: false,
    }
}

fn signed(book: &Book, client: &Client, request: OrderRequest) -> Command {
    trade_cmd(&book.h, client, book.h.engine.next_request_nonce(client.account), request)
}

/// A client for `client`'s account whose requests expire a minute after the book's clock.
fn fresh(book: &Book, client: &Client) -> Client {
    Client {
        key: client.key.clone(),
        account: client.account,
        domain: client.domain.clone(),
        expires_at: book.h.ts + 60_000,
    }
}

#[test]
#[ignore = "writes captures for the witness builder"]
fn commands() {
    let mut book = build(&Mix::proposal(accounts()), NAMED);
    book.h.engine.state_root();
    let quoted = || OrderKind::Market { quoted: f(&MARK.to_string()), max_slippage_bps: None };

    book.h.advance(1);
    let opener = fresh(&book, &book.named.openers[0]);
    let cmd = signed(&book, &opener, request(&opener, quoted()));
    assert!(capture(&mut book, "order_open", cmd).iter().any(|e| matches!(e, Event::Fill(_))));

    book.h.advance(1);
    let adder = fresh(&book, &book.named.adders[0]);
    let cmd = signed(&book, &adder, request(&adder, quoted()));
    assert!(capture(&mut book, "order_add_all_markets", cmd).iter().any(|e| matches!(e, Event::Fill(_))));

    book.h.advance(1);
    let resting = fresh(&book, &book.named.openers[1]);
    let cmd = signed(&book, &resting, request(&resting, OrderKind::Limit { price: f("50") }));
    let events = capture(&mut book, "limit_order", cmd);
    let order_id = events
        .iter()
        .find_map(|e| if let Event::OrderAccepted { order_id, .. } = e { Some(*order_id) } else { None })
        .expect("the limit rests");

    book.h.advance(1);
    let cmd = resting.cancel(book.h.engine.next_request_nonce(resting.account), order_id);
    assert!(capture(&mut book, "cancel", cmd).iter().any(|e| matches!(e, Event::OrderCancelled { .. })));

    book.h.advance(1);
    let account = book.named.openers[2].account;
    let deposit = AccessDeposit {
        account: Some(account),
        payer: Some(account),
        amount: f("100"),
        chain_ref: "0xzkreplay:1".into(),
    };
    let ev = evidence(&book.h, eip712::deposit_screening_hash(&deposit), Some(account), Some(account));
    let events = capture(&mut book, "deposit", Command::AccessDeposit { deposit, evidence: ev });
    assert!(matches!(events[..], [Event::Deposited { .. }]), "{events:?}");

    book.h.advance(1);
    let client = fresh(&book, &book.named.openers[3]);
    let Command::Withdraw { account, amount, auth } =
        client.withdraw(book.h.engine.next_request_nonce(client.account), "10")
    else {
        unreachable!("a withdrawal")
    };
    let signed_auth = auth.as_ref().expect("signed");
    let hash = eip712::withdrawal_hash(&client.domain, account, amount, signed_auth.nonce, signed_auth.expires_at);
    let ev = evidence(&book.h, hash, Some(account), None);
    let request = WithdrawalRequest { account, amount, auth };
    capture(&mut book, "withdrawal", Command::AccessWithdraw { request, evidence: ev, payout_available: true });

    book.h.advance(1);
    let cmd = price_command(&book.h, BTC, &MARK.to_string(), book.h.ts);
    capture(&mut book, "price_quiet", cmd);

    // A new move window, every other market quoted at its mark, then the step that closes out the first
    // account holding every market, as `launch_book_benchmark`'s close-out case does.
    book.h.advance(70_000);
    let others: Vec<MarketId> = book.h.engine.markets().keys().copied().filter(|id| *id != CLOSEOUT_MARKET).collect();
    for id in others {
        let cmd = price_command(&book.h, id, "100", book.h.ts);
        book.apply(cmd);
    }
    let cmd = price_command(&book.h, CLOSEOUT_MARKET, &closeout_mark(1), book.h.ts);
    let events = capture(&mut book, "price_closeout", cmd);
    assert!(events.iter().any(|e| matches!(e, Event::CloseOut { .. })), "{events:?}");

    book.h.advance(1);
    capture(&mut book, "tick", Command::Tick);

    // The daily rollover, its benchmark rates signed by the operator first.
    let due = book.h.engine.next_rollover().expect("a rollover is due");
    book.h.advance_to(due - 1);
    let batch = benchmark_batch(&book.h);
    let operator = Client { expires_at: book.h.ts + 60_000, ..Client::operator() };
    let cmd = operator.admin_for(&book.h.engine, book.h.engine.next_request_nonce(operator.account), batch);
    assert!(capture(&mut book, "admin_benchmark_rates", cmd).contains(&Event::AdminApplied));
    book.h.advance_to(due);
    capture(&mut book, "rollover", Command::Tick);
}
