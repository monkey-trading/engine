//! A binary expiry's settlement at 360k holdings, where one command paying them all would reach #904's 500 ms bar: the
//! book's accounts each hold contracts of three or four of a daily's strikes, yes or no. The `Tick`s from the expiry
//! pay `MAX_BINARY_PAYOUTS_PER_COMMAND` holders each, every one logging a `binary_settled` for each strike it paid
//! part of and deriving a row a holder, with a price between two of them; the slowest `Tick` is held to the bar.
//! The book is the binaries tests' (BTC-USD priced and its daily and weekly ladders listed) with `accounts()` accounts
//! written into its encoding around one that bought contracts, each holding them as that account holds them.
//! `MASS_BINARY_HOLDINGS` sets the holdings, 3.6 an account by default.

use engine_core::Fixed;
use engine_core::account::Position;
use engine_core::binary::{ExpiryKind, MAX_BINARY_PAYOUTS_PER_COMMAND, VolChange};
use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::machine::Phase;
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{MarketId, Millis, Side};

use crate::common::binaries::{params, write_holders};
use crate::common::close_spread::trade;
use crate::common::launch_book::{BOOK_TIME, Mix, NamedCounts, Origin, benchmark_batch, build, price_command};
use crate::common::micro::copy;
use crate::common::session_keys::funded_at;
use crate::common::{BTC, Client, Harness};
use crate::report::timed;
use crate::support::{accounts, bounded_apply, count, finish, held, report, report_held, unit_reads};

const INDEX: &str = "100000";
const MINUTE_MS: i64 = 60_000;
/// A quote prices for a second in the harness's markets, so the window is priced a second at a time.
const SECOND_MS: i64 = 1_000;
/// The node's tick interval.
const TICK_MS: i64 = 250;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// The holdings settled: `MASS_BINARY_HOLDINGS`, or 3.6 an account, 360k on the 100k-account book.
fn holdings(accounts: usize) -> usize {
    std::env::var("MASS_BINARY_HOLDINGS").ok().map_or(accounts * 18 / 5, |n| n.parse().expect("a count"))
}

/// The `Tick`s from a daily expiry, each paying the bound's holders, with a price between each two.
#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn mass_binary_settlement() {
    held("mass_binary_settlement", mass_binary_settlement_measured);
}

/// The first `Tick` from the expiry unit by unit, each unit reading no more than every market listed and `UNIT_READS`
/// entries.
#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn mass_binary_settlement_units() {
    let accounts = accounts();
    let (mut h, expiry, _) = priced_to_expiry(accounts, holdings(accounts));
    h.advance_to(expiry + TICK_MS);
    let stepped = unit_reads("mass_binary_settlement", copy(&h.engine), (h.ts, Command::Tick), Phase::Binaries);
    assert_eq!(stepped, h.cmd(Command::Tick), "its units release the events the whole command emits");
}

/// `book`, BTC priced every second through the daily's window to its expiry.
fn priced_to_expiry(accounts: usize, holdings: usize) -> (Harness, Millis, usize) {
    let (mut h, expiry, strikes) = book(accounts, holdings);
    h.advance_to(expiry - 31 * MINUTE_MS);
    h.price(BTC, INDEX);
    while h.ts < expiry {
        h.advance_to(h.ts + SECOND_MS);
        let events = h.price(BTC, INDEX);
        assert_eq!(count(&events, |e| matches!(e, Event::BinarySettled(_))), 0, "a price settles nothing");
    }
    (h, expiry, strikes)
}

pub(crate) fn mass_binary_settlement_measured() {
    let accounts = accounts();
    let holdings = holdings(accounts);
    let (mut h, expiry, strikes) = priced_to_expiry(accounts, holdings);
    // The tree as of the expiry, so the root after the first `Tick` times only what it changed.
    h.engine.state_root();
    let due = |h: &Harness| {
        h.engine.markets().values().any(|m| m.spec.binary.as_ref().is_some_and(|b| b.expiry_ms == expiry))
    };
    let (mut paid, mut settled, mut between, mut total) = (Vec::new(), 0, 0, 0);
    let (mut slowest, mut slowest_events, mut root_us) = (0, Vec::new(), None);
    while due(&h) {
        h.advance_to(h.ts + TICK_MS);
        let (events, us) = timed(|| h.cmd(Command::Tick));
        paid.push(h.engine.take_derived().binary_payouts.len());
        root_us = root_us.or_else(|| Some(timed(|| h.engine.state_root()).1));
        settled += count(&events, |e| matches!(e, Event::BinarySettled(s) if s.remaining == 0));
        assert_eq!(count(&events, |e| matches!(e, Event::BinarySettled(s) if s.void)), 0, "the window was priced");
        total += us;
        if us > slowest {
            (slowest, slowest_events) = (us, events);
        }
        // A price the settlement lets through between two `Tick`s.
        h.advance_to(h.ts + TICK_MS);
        let (events, us) = timed(|| h.price(BTC, INDEX));
        assert_eq!(count(&events, |e| matches!(e, Event::BinarySettled(_))), 0, "a price settles nothing");
        between = between.max(us);
    }
    let (last, full) = paid.split_last().expect("a tick settled");
    assert!(
        full.iter().all(|rows| *rows == MAX_BINARY_PAYOUTS_PER_COMMAND),
        "each but the last pays the bound: {paid:?}"
    );
    assert!(*last <= MAX_BINARY_PAYOUTS_PER_COMMAND);
    assert_eq!(paid.iter().sum::<usize>(), holdings + 2, "each holding is a row, the template's two included");
    assert!(settled >= strikes, "every strike of the daily settles: {settled} of {strikes}");
    let extra = format!(
        "holdings={} accounts={accounts} bound={MAX_BINARY_PAYOUTS_PER_COMMAND} commands={} total_us={total} \
         price_between_us={between} first_root_us={} strikes={settled}",
        holdings + 2,
        paid.len(),
        root_us.unwrap_or_default()
    );
    report_held("mass_binary_settlement", slowest, &slowest_events, &extra);
    finish();
}

/// The first `Tick` at 08:00 on the launch book, which every expiry is and every emission period ends at: the period
/// close with every account having lost in the period, the daily rollover moved to 08:00 UTC, financing and checking
/// every position, and the bound's payouts, all in one command, and the next `Tick`, which pays alone. Reported
/// against the bar, with the guard as CI's limit.
#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn mass_binary_settlement_at_a_period_close_and_rollover() {
    held("mass_binary_settlement_at_a_period_close_and_rollover", at_a_period_close_and_rollover_measured);
}

fn at_a_period_close_and_rollover_measured() {
    let day = BOOK_TIME.div_euclid(DAY_MS) + 1;
    let expiry = day * DAY_MS + 8 * HOUR_MS;
    let rollover = serde_json::from_value(serde_json::json!({ "tz": "UTC", "hour": 8, "minute": 0 })).expect("a time");
    let mix = Mix {
        at: expiry - 90 * MINUTE_MS,
        // Period 0 ends at the expiry; the staking epoch does not.
        origin: Some(Origin { start_after: 80 * MINUTE_MS, epoch_ms: DAY_MS }),
        period_losses: true,
        binaries: true,
        house_capital: 100_000_000,
        in_band: 0,
        rollover: Some(rollover),
        // The book is dealt at 06:30 UTC, when some markets' venues are shut.
        always_open: true,
        ..Mix::proposal(accounts())
    };
    let mut book = build(&mix, NamedCounts { adders: 1, openers: 1, closeouts: 0 });
    let period_end = book.h.engine.emissions().expect("emissions are initialised").schedule.period_end(0);
    assert_eq!((period_end, book.h.engine.next_rollover()), (expiry, Some(expiry)));
    let events = book.operate(AdminCommand::SetBinaryVol(VolChange { underlying: BTC, level_bps: 4_500 }));
    assert!(events.contains(&Event::AdminApplied), "{events:?}");
    let ids: Vec<MarketId> = book
        .h
        .engine
        .markets()
        .values()
        .filter(|m| m.spec.binary.as_ref().is_some_and(|b| b.kind == ExpiryKind::Daily && b.expiry_ms == expiry))
        .map(|m| m.spec.id)
        .collect();
    assert!(ids.len() > 2, "the daily expiring at 08:00 lists");
    // Twice the bound's holdings, two strikes an account, written in beside the book's accounts.
    let holding = Position { qty: Fixed::from_int(10), entry: Fixed::from_int(1).div_int(2) };
    let template = book.named.openers[0].account;
    let holders = MAX_BINARY_PAYOUTS_PER_COMMAND as u64;
    write_holders(&mut book.h, template, holders, |n| {
        let n = n as usize;
        vec![(ids[n % ids.len()], holding), (ids[(n + 1) % ids.len()], holding)]
    });
    book.h.advance_to(expiry - 31 * MINUTE_MS);
    while book.h.ts < expiry - SECOND_MS {
        book.h.advance_to(book.h.ts + SECOND_MS);
        let cmd = price_command(&book.h, BTC, "100", book.h.ts);
        book.apply(cmd);
    }
    book.h.advance_to(expiry - 1);
    let events = book.operate(benchmark_batch(&book.h));
    assert!(events.contains(&Event::AdminApplied), "{events:?}");
    book.h.engine.state_root();
    book.h.advance_to(expiry);
    let (first, first_us) = bounded_apply(&mut book, Command::Tick);
    let paid = book.h.engine.take_derived().binary_payouts.len();
    assert_eq!(paid, MAX_BINARY_PAYOUTS_PER_COMMAND, "the first tick pays the bound");
    let allocated = count(&first, |e| matches!(e, Event::EmissionAllocated { .. }));
    assert!(allocated > 0, "the period closes in the same tick");
    assert!(count(&first, |e| matches!(e, Event::FinancingApplied { .. })) > 0, "the rollover runs in the same tick");
    book.h.advance_to(expiry + TICK_MS);
    let (_, second_us) = bounded_apply(&mut book, Command::Tick);
    let rest = book.h.engine.take_derived().binary_payouts.len();
    assert_eq!(rest, MAX_BINARY_PAYOUTS_PER_COMMAND, "the next tick pays the rest");
    let extra = format!("allocated={allocated} paid={paid} next_tick_us={second_us} next_paid={rest}");
    report("mass_binary_settlement_at_a_period_close_and_rollover", first_us, &first, &extra);
    finish();
}

/// The book: the binaries tests' launch, BTC's ladders listed, one account holding yes in a daily strike below the
/// index and no in one above it, and `accounts` accounts written in holding `holdings` contracts of the daily's strikes
/// between them, the `j`th in strike `(j % accounts + j / accounts)` of the daily, yes in the first and every other
/// round and no in the rest, as the first account holds them; the daily's expiry and its strike count.
fn book(accounts: usize, holdings: usize) -> (Harness, Millis, usize) {
    let (mut h, client, _) = funded_at(ProtocolVersion::LATEST);
    let at = h.ts + NOTICE_MS;
    let binaries = params();
    h.operator_admin(AdminCommand::AnnounceParams(ParamsNotice {
        binaries: Some(Box::new(binaries.clone())),
        effective_at: at,
        ..ParamsNotice::default()
    }));
    h.advance_to(at);
    let named = ProtocolParams { binaries: Some(binaries).into(), ..h.engine.params().expect("params").clone() };
    h.operator_admin(AdminCommand::SetParams(named));
    h.price(BTC, INDEX);
    h.operator_admin(AdminCommand::SetBinaryVol(VolChange { underlying: BTC, level_bps: 4_500 }));
    let first = h.engine.markets().values().filter_map(|m| m.spec.binary.as_ref()).map(|b| b.expiry_ms).min();
    let mut strikes: Vec<(Fixed, MarketId)> = h
        .engine
        .markets()
        .values()
        .filter_map(|m| m.spec.binary.as_ref().map(|b| (m.spec.id, b)))
        .filter(|(_, b)| b.kind == ExpiryKind::Daily && Some(b.expiry_ms) == first)
        .map(|(id, b)| (b.strike, id))
        .collect();
    strikes.sort();
    let spot = Fixed::from_int(100_000);
    let below = strikes.iter().rev().find(|(strike, _)| *strike < spot).expect("a strike below the index").1;
    let above = strikes.iter().find(|(strike, _)| *strike > spot).expect("a strike above the index").1;
    let client = Client { expires_at: h.ts + 3_600_000, ..client };
    for (market, side) in [(below, Side::Buy), (above, Side::Sell)] {
        let quote = h.engine.binary_quote(market).expect("quoted");
        let quoted = match side {
            Side::Buy => quote.ask,
            Side::Sell => quote.bid,
        };
        let events = trade(&mut h, &client, market, side, "10", &quoted.to_string());
        assert!(events.iter().any(|e| matches!(e, Event::BinaryFilled(_))), "{events:?}");
    }
    let ids: Vec<MarketId> = strikes.iter().map(|(_, id)| *id).collect();
    assert!(holdings <= accounts * ids.len(), "{holdings} holdings need more than {accounts} accounts of each strike");
    let bought = |market| h.engine.accounts()[&client.account].binaries[&market];
    let (yes, no): (Position, Position) = (bought(below), bought(above));
    let before = h.engine.accounts().len();
    write_holders(&mut h, client.account, accounts as u64, |n| {
        let n = n as usize;
        (0..)
            .map(|round| (round, n + round * accounts))
            .take_while(|(_, j)| *j < holdings)
            .map(|(round, _)| (ids[(n + round) % ids.len()], if round.is_multiple_of(2) { yes } else { no }))
            .collect()
    });
    assert_eq!(h.engine.accounts().len(), before + accounts, "the book's accounts and the holders");
    let expiry = first.expect("a daily is listed");
    (h, expiry, ids.len())
}
