//! What listed binary ladders add to a price command on a launch-scale book: 100k accounts on the production genesis's
//! 34 markets (`common::launch_book`), BTC-USD's and ETH-USD's daily and weekly ladders listed by the operator's level
//! and held by accounts that bought contracts, so every BTC price re-marks every listed BTC strike and every strike
//! has holders for settlement. Each BTC price command is timed on the book before the ladders list and again after
//! them, and the state root a checkpoint builds is timed after every `PRICES_PER_ROOT` prices, with the strikes'
//! marks among what it hashes. Run with `cargo test -p engine-core --test binaries_benchmark
//! --locked -- --ignored --nocapture --test-threads=1`; `LAUNCH_BOOK_ACCOUNTS` runs a smaller book and
//! `BINARY_HOLDERS` sets the accounts that hold contracts.
//!
//! The bars, scaled to the runner as the other 100k-account benchmarks are (`ENGINE_BENCH_SCALE_TO_RUNNER`) and run
//! again once on a miss:
//! - the price with ladders listed: p99 200 us, what `hot_path_benchmark` holds a price in a market with a book of its
//!   own to (the index keeps BTC-USD's price off its holders, so the launch book meets it with no ladders: p50 23 us);
//! - the root after every ten prices with ladders listed: p99 25 ms, the bound a checkpoint's commit is held to
//!   (`launch_book_benchmark`'s `ROOT_COMMIT`).
//!
//! The ladders' added median is printed against the 200 us `hot_path_benchmark` allows a later version.

#[path = "launch_book_benchmark/report.rs"]
mod report;

mod common;

use common::close_spread::evidence;
use common::launch_book::{Book, Mix, NamedCounts, build, price_command};
use common::rerun::rerun_once;
use common::{BTC, ETH};
use engine_core::Fixed;
use engine_core::auth::RequestAuth;
use engine_core::binary::{ExpiryKind, VolChange};
use engine_core::command::{AdminCommand, Command, OrderKind, OrderRequest};
use engine_core::eip712;
use engine_core::event::Event;
use engine_core::types::{MarketId, Side};
use report::{exceeded, noted, report, timed, within};

/// The proposal's book size; `LAUNCH_BOOK_ACCOUNTS` runs a smaller one.
const ACCOUNTS: usize = 100_000;
/// Accounts that buy contracts, one strike each; `BINARY_HOLDERS` sets them.
const HOLDERS: usize = 10_000;
const PRICES: usize = 300;
const HOUSE_CAPITAL_USD: i64 = 100_000_000;
/// A checkpoint comes after this many prices.
const PRICES_PER_ROOT: usize = 10;
const LEVEL_BPS: i64 = 4500;
/// `hot_path_benchmark`'s p99 for a price in a market with a book of its own.
const PRICE_P99_US: u128 = 200;
/// What the ladders may add to the median price, noted.
const ADDED_P50_US: u128 = 200;
/// A checkpoint's root over the prices' changes with ladders listed, as `launch_book_benchmark` bounds its commit.
const ROOT_P99_US: u128 = 25_000;

fn count(name: &str, default: usize) -> usize {
    std::env::var(name).ok().map_or(default, |n| n.parse().expect("a count"))
}

fn is_trade(events: &[Event]) -> bool {
    events.iter().any(|e| matches!(e, Event::Fill(_) | Event::OrderCancelled { .. } | Event::CloseOut { .. }))
}

/// `PRICES` BTC prices moving the index 5 bps either way, so every strike's mid moves a tick or more, and a root
/// after every `PRICES_PER_ROOT`: the prices' and the roots' microseconds.
fn prices(book: &mut Book, name: &str) -> (Vec<u128>, Vec<u128>) {
    let (mut times, mut roots) = (Vec::with_capacity(PRICES), Vec::new());
    for sample in 0..PRICES {
        book.h.advance(1);
        let mid = if sample % 2 == 0 { "100.05" } else { "100" };
        let cmd = price_command(&book.h, BTC, mid, book.h.ts);
        let (events, us) = timed(|| book.apply(cmd));
        assert!(!is_trade(&events), "{name}: a price that only moves the marks trades: {events:?}");
        times.push(us);
        if (sample + 1) % PRICES_PER_ROOT == 0 {
            roots.push(timed(|| book.h.engine.state_root()).1);
        }
    }
    (times, roots)
}

/// The listed strikes of `kind` nearest the index first.
fn nearest(book: &Book, kind: ExpiryKind) -> Vec<MarketId> {
    let mut found: Vec<(Fixed, MarketId)> = book
        .h
        .engine
        .markets()
        .values()
        .filter_map(|m| {
            m.spec
                .binary
                .as_ref()
                .filter(|b| b.kind == kind)
                .map(|b| ((b.strike - Fixed::from_int(100)).abs(), m.spec.id))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, id)| id).collect()
}

/// The `index`th holder's signed, screened market buy of `qty` contracts of `market` at the ask now.
fn buy(book: &Book, index: usize, market: MarketId, qty: &str) -> Command {
    let client = &book.named.openers[index];
    let ask = book.h.engine.binary_quote(market).expect("quoted").ask;
    let mut request = OrderRequest {
        account: client.account,
        client_id: 7,
        market,
        side: Side::Buy,
        qty: qty.parse().unwrap(),
        kind: OrderKind::Market { quoted: ask, max_slippage_bps: None },
        reduce_only: false,
        auth: None,
        take_profit: None,
        stop_loss: None,
        trail_bps: None,
        guaranteed_stop: false,
    };
    let nonce = book.h.engine.next_request_nonce(client.account);
    let expires_at = book.h.ts + 60_000;
    let hash = eip712::order_hash(&client.domain, &request, nonce, expires_at);
    request.auth = Some(RequestAuth { nonce, expires_at, signature: eip712::sign(&client.key, &hash), pq: None });
    let ev = evidence(&book.h, hash, Some(client.account), None);
    Command::AccessOrder { request, evidence: ev }
}

#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn listed_ladders_added_to_a_price() {
    rerun_once("binaries_price", measured);
}

fn measured() {
    let accounts = count("LAUNCH_BOOK_ACCOUNTS", ACCOUNTS);
    let holders = count("BINARY_HOLDERS", HOLDERS);
    // Resting orders away from the price, so the prices move the marks and trade nothing, and house capital for the
    // caps' shares of it to take bets.
    let mix = Mix { in_band: 0, binaries: true, house_capital: HOUSE_CAPITAL_USD, ..Mix::proposal(accounts) };
    let mut book = build(&mix, NamedCounts { adders: 1, openers: holders, closeouts: 0 });
    assert!(book.h.engine.params().is_some_and(|p| p.binaries.is_some()), "the production genesis names binaries");
    let _ = timed(|| book.h.engine.state_root());

    let (mut bare, mut bare_roots) = prices(&mut book, "bare");

    for underlying in [BTC, ETH] {
        let events = book.operate(AdminCommand::SetBinaryVol(VolChange { underlying, level_bps: LEVEL_BPS }));
        assert!(events.contains(&Event::AdminApplied), "{events:?}");
    }
    let strikes = book.h.engine.markets().values().filter(|m| m.spec.binary.is_some()).count();
    assert!(strikes > 60, "{strikes} binaries listed");
    // Each holder buys one of the three strikes of the daily and of the weekly nearest the index.
    let near: Vec<MarketId> = [ExpiryKind::Daily, ExpiryKind::Weekly]
        .into_iter()
        .flat_map(|kind| nearest(&book, kind).into_iter().take(3))
        .collect();
    let mut held = 0;
    for i in 0..holders {
        let market = near[i % near.len()];
        let cmd = buy(&book, i, market, "5");
        let events = book.apply(cmd);
        assert!(i > 0 || events.iter().any(|e| matches!(e, Event::BinaryFilled(_))), "the first buy: {events:?}");
        held += events.iter().filter(|e| matches!(e, Event::BinaryFilled(_))).count();
    }
    assert!(held * 10 >= holders * 9, "{held} of {holders} holders filled");
    let _ = timed(|| book.h.engine.state_root());

    let (mut listed, mut listed_roots) = prices(&mut book, "listed");
    let (bare_p50, bare_p99, _) = report("binaries_price_bare", &mut bare, "");
    let (p50, p99, _) = report("binaries_price_listed", &mut listed, &format!("strikes={strikes} holdings={held}"));
    let (bare_root_p50, ..) = report("binaries_root_bare", &mut bare_roots, "");
    let (root_p50, root_p99, _) =
        report("binaries_root_listed", &mut listed_roots, &format!("every={PRICES_PER_ROOT}"));
    let added = p50.saturating_sub(bare_p50);
    println!(
        "LAUNCH binaries accounts={accounts} strikes={strikes} holders={held} bare_p50_us={bare_p50} bare_p99_us={bare_p99} \
         listed_p50_us={p50} listed_p99_us={p99} added_p50_us={added} bare_root_p50_us={bare_root_p50} \
         listed_root_p50_us={root_p50} listed_root_p99_us={root_p99}"
    );
    within("binaries_price_listed_p99", p99, PRICE_P99_US);
    noted("binaries_added_p50", added, ADDED_P50_US);
    within("binaries_root_listed_p99", root_p99, ROOT_P99_US);
    noted("binaries_price_bare_p99", bare_p99, PRICE_P99_US);
    let over = exceeded();
    assert!(over.is_empty(), "over budget: {over:?}");
}
