//! Over generated bets, positions and orders around an account's debt, from `V117`: a refused multi-leg order leaves
//! the engine as a command that spent only its nonce would, and an accepted one leaves every binary market's holders
//! and book its accounts' holdings and no account flat in debt. The book is `binaries`'s: the close-out level at 1 bp
//! of the requirement, BTC's ladders listed, any BTC long, and a 25 ETH long a few dollars of equity from what
//! closing it costs. The order's legs are a BTC leg, then the ETH long's close, then a leg in a market with no price.

use std::cell::RefCell;
use std::collections::BTreeSet;

use super::binaries::{V117, below_the_index, buy_yes, equity_near_zero, listed, signer};
use super::*;
use common::batch::{cancel_all, close_all, closes};
use engine_core::Fixed;
use engine_core::command::Sequenced;
use engine_core::types::MarketId;
use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed, TestRunner};

const SEED: u64 = 0x5eed_0115;
const CASES: u32 = 128;

/// One generated book and order.
#[derive(Clone, Debug)]
struct Case {
    /// Yes contracts held below BTC's index.
    bets: i64,
    /// A BTC long held, in thousandths.
    held: Option<i64>,
    /// The account's cash and ETH long, in dollars, once ETH is marked.
    equity: i64,
    /// A BTC leg: (buy, quantity in thousandths, quote offset in bps).
    btc: Option<(bool, i64, i64)>,
    /// The ETH long's close, in whole units of its 25.
    eth: i64,
    /// Whether a last leg in a market with no price refuses the order.
    unpriced: bool,
    reduce_only: bool,
}

fn case() -> impl Strategy<Value = Case> {
    let held = prop_oneof![Just(None), (1..20i64).prop_map(Some)];
    let btc = prop_oneof![2 => Just(None), 1 => (any::<bool>(), 1..30i64, -60..60i64).prop_map(Some)];
    let eth = prop_oneof![3 => Just(25i64), 1 => 1..=25i64];
    // Closing the long costs about $63, so equities below it leave a debt and those above it do not.
    (0..1_500i64, held, 5..150i64, btc, eth, any::<bool>(), any::<bool>()).prop_map(
        |(bets, held, equity, btc, eth, unpriced, reduce_only)| Case {
            bets,
            held,
            equity,
            btc,
            eth,
            unpriced,
            reduce_only,
        },
    )
}

/// The legs of `case`, ETH's close quoted at `eth`: at least two, as an order needs.
fn legs_of(case: &Case, eth: &str) -> Vec<MultiLeg> {
    let mut specs = Vec::new();
    let btc = case.btc.or((!case.unpriced).then_some((false, case.held.unwrap_or(10), 0)));
    if let Some((buy, thousandths, offset)) = btc {
        let side = if buy { Side::Buy } else { Side::Sell };
        let quote = Fixed::from_int(100_000) + Fixed::from_int(100_000).mul_bps(offset);
        specs.push((BTC, side, format!("0.{thousandths:03}"), quote.to_string()));
    }
    specs.push((ETH, Side::Sell, case.eth.to_string(), eth.to_string()));
    if case.unpriced {
        specs.push((AAPL, Side::Buy, "1".into(), "200".into()));
    }
    let borrowed: Vec<(u32, Side, &str, &str)> =
        specs.iter().map(|(market, side, qty, quoted)| (*market, *side, qty.as_str(), quoted.as_str())).collect();
    legs(&borrowed)
}

/// Whether `case`'s legs before its last close every position the account holds, should they all fill.
fn closes_everything(case: &Case) -> bool {
    let btc = case.btc.or((!case.unpriced).then_some((false, case.held.unwrap_or(10), 0)));
    let btc_closed = match (case.held, btc) {
        (None, None) => true,
        (Some(held), Some((false, qty, _))) => qty == held || (case.reduce_only && qty > held),
        _ => false,
    };
    btc_closed && case.eth == 25
}

#[test]
fn an_order_around_a_debt_is_all_or_nothing_and_leaves_every_binary_book_its_holdings() {
    let reached: RefCell<BTreeSet<&'static str>> = RefCell::default();
    let config =
        Config { cases: CASES, rng_seed: RngSeed::Fixed(SEED), failure_persistence: None, ..Config::default() };
    let result = TestRunner::new(config).run(&case(), |case| {
        let (mut h, client) = listed(V117, "12000");
        let market = below_the_index(&h);
        if case.bets > 0 {
            buy_yes(&mut h, &client, market, &case.bets.to_string());
        }
        if let Some(held) = case.held {
            prop_assert_eq!(fills(&trade(&mut h, &client, BTC, Side::Buy, &format!("0.{held:03}"), "100000")).len(), 1);
        }
        let eth = equity_near_zero(&mut h, &client, &case.equity.to_string());
        let mut control = replayed(&h);
        let (seq, ts, n) = (h.log.len() as u64, h.ts, nonce(&h, client.account));
        // Whether closing every position the account holds leaves it in debt, on a copy.
        let busts = {
            let mut probe = replayed(&h);
            let held: Vec<MarketId> = h.engine.accounts()[&client.account].positions.keys().copied().collect();
            let closing = close_all(&h, &signer(&h), client.account, n, closes(&held, &eth), None);
            let closed = probe.apply(&Sequenced { seq, ts, cmd: closing }).expect("in sequence");
            closed.iter().any(|event| matches!(event, Event::BinaryFilled(_) | Event::BadDebt { .. }))
        };
        let specs = legs_of(&case, &eth);
        let last = specs.len() as u32 - 1;
        let cmd = multi_order(&h, &client, client.account, n, specs, case.reduce_only, None);
        let events = h.cmd(cmd);
        let mut reached = reached.borrow_mut();
        match &events[..] {
            [Event::MultiOrderRejected { leg, .. }] => {
                let indebted = busts && *leg == Some(last) && case.unpriced && closes_everything(&case);
                reached.insert(if indebted { "a refusal after legs that leave a debt" } else { "a refusal" });
                control
                    .apply(&Sequenced { seq, ts, cmd: cancel_all(&signer(&h), client.account, n) })
                    .expect("in order");
                let encoded = |engine: &Engine| serde_json::to_value(engine).expect("an engine encodes");
                prop_assert_eq!(encoded(&h.engine), encoded(&control), "a refusal changes nothing but the nonce");
                prop_assert_eq!(h.engine.state_root(), control.state_root());
            }
            [Event::MultiOrderAccepted { .. }, ..] => {
                let settled = events.iter().any(|e| matches!(e, Event::BinaryFilled(_) | Event::BadDebt { .. }));
                reached.insert(if settled { "an accepted order settling a debt" } else { "an accepted order" });
                let acct = &h.engine.accounts()[&client.account];
                let flat_in_debt = acct.positions.is_empty() && acct.balance.is_negative();
                prop_assert!(!flat_in_debt, "no account is left flat in debt: {:?}", acct);
            }
            other => return Err(TestCaseError::fail(format!("neither accepted nor refused: {other:?}"))),
        }
        prop_assert!(h.engine.binary_holders_match_holdings(), "each binary market's holders hold it");
        prop_assert!(h.engine.strike_books_match_holdings(), "each strike's book is its holdings' sum");
        prop_assert!(h.engine.indexes_match_restore(), "the derived indexes equal what a rebuild gives");
        h.assert_conserved(Fixed::ZERO);
        prop_assert_eq!(replayed(&h).state_root(), h.engine.state_root(), "the log replays to the same root");
        Ok(())
    });
    if let Err(failure) = result {
        panic!("{failure}");
    }
    let reached = reached.into_inner();
    for part in ["a refusal after legs that leave a debt", "an accepted order settling a debt", "an accepted order"] {
        assert!(reached.contains(part), "the generated cases never reached {part}: {reached:?}");
    }
}
