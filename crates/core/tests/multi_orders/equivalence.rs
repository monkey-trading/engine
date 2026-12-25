//! Over generated books, price moves and orders, a multi-leg order is all or nothing and each leg is an order of
//! its own: a refused order leaves the engine as a command that spent only its nonce would, and an order that
//! fills gives the fills and the books the same legs sent one at a time give, where each of those would fill.

use std::cell::RefCell;
use std::collections::BTreeSet;

use super::*;
use common::batch::cancel_all;
use common::close_spread::reduce;
use engine_core::Fixed;
use engine_core::command::Sequenced;
use engine_core::types::MarketId;
use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed, TestRunner};

const SEED: u64 = 0x5eed_0094;
const CASES: u32 = 160;
/// The markets the generated legs trade, with each one's price.
const MARKETS: [(MarketId, i64); 3] = [(BTC, 100_000), (ETH, 4_000), (AAPL, 200)];

/// One generated book, move set and order.
#[derive(Clone, Debug)]
struct Case {
    /// (market index, buy, quantity in hundredths of a unit)
    opens: Vec<(usize, bool, i64)>,
    /// (market index, move in bps)
    moves: Vec<(usize, i64)>,
    /// (market index, buy, quantity in hundredths, quote offset in bps), the legs in list order
    legs: Vec<(usize, bool, i64, i64)>,
    reduce_only: bool,
    max_slippage_bps: Option<i64>,
}

fn case() -> impl Strategy<Value = Case> {
    let opens = prop::collection::vec((0..3usize, any::<bool>(), 1..300i64), 0..5);
    let moves = prop::collection::vec((0..3usize, -300..300i64), 0..3);
    let legs = (Just(vec![0usize, 1, 2]).prop_shuffle(), 1..=3usize)
        .prop_flat_map(|(order, keep)| {
            let markets: Vec<usize> = order.into_iter().take(keep).collect();
            let legs = markets.into_iter().map(|market| (Just(market), any::<bool>(), 1..600i64, -40..40i64));
            legs.collect::<Vec<_>>()
        })
        .prop_filter("a multi-leg order has two legs or more", |legs| legs.len() >= 2);
    let bound = prop_oneof![Just(None), (0..60i64).prop_map(Some)];
    (opens, moves, legs, any::<bool>(), bound).prop_map(|(opens, moves, legs, reduce_only, max_slippage_bps)| Case {
        opens,
        moves,
        legs,
        reduce_only,
        max_slippage_bps,
    })
}

/// `units` hundredths as a decimal string.
fn hundredths(units: i64) -> String {
    format!("{}.{:02}", units / 100, units % 100)
}

/// The deterministic book `case` describes: one funded account, trades through the screened route, prices moved.
fn book(case: &Case) -> (Harness, Client) {
    let (mut h, a) = super::book(V101, "40000");
    let mut prices: Vec<i64> = MARKETS.iter().map(|(_, price)| *price).collect();
    h.price(AAPL, "200");
    for &(market, buy, qty) in &case.opens {
        let (id, price) = (MARKETS[market].0, prices[market]);
        let side = if buy { Side::Buy } else { Side::Sell };
        let _ = trade(&mut h, &a, id, side, &hundredths(qty), &price.to_string());
    }
    for &(market, bps) in &case.moves {
        prices[market] += prices[market] * bps / 10_000;
        h.price(MARKETS[market].0, &prices[market].to_string());
    }
    (h, a)
}

/// The legs of `case`, quoted at the market's mark moved by each leg's offset.
fn legs_of(h: &Harness, case: &Case) -> Vec<MultiLeg> {
    case.legs
        .iter()
        .map(|&(market, buy, qty, offset)| {
            let id = MARKETS[market].0;
            let mark = h.engine.markets()[&id].mark.unwrap_or(f("1"));
            MultiLeg {
                market: id,
                side: if buy { Side::Buy } else { Side::Sell },
                qty: f(&hundredths(qty)),
                quoted: mark + mark.mul_bps(offset),
            }
        })
        .collect()
}

#[test]
fn a_multi_leg_order_is_all_or_nothing_and_each_leg_an_order_of_its_own() {
    let reached: RefCell<BTreeSet<&'static str>> = RefCell::default();
    let config = Config { cases: CASES, rng_seed: RngSeed::Fixed(SEED), ..Config::default() };
    let result = TestRunner::new(config).run(&case(), |case| {
        let (mut h, a) = book(&case);
        let (mut singles, b) = book(&case);
        let specs = legs_of(&h, &case);
        let mut control = replayed(&h);
        let (seq, ts, n) = (h.log.len() as u64, h.ts, nonce(&h, a.account));
        let events = send(&mut h, &a, specs.clone(), case.reduce_only, case.max_slippage_bps);
        prop_assert_eq!(nonce(&h, a.account), n + 1, "one nonce, whatever the outcome");
        let mut reached = reached.borrow_mut();
        match &events[..] {
            [Event::MultiOrderRejected { leg, reason, .. }] => {
                reached.insert(match (leg, reason) {
                    (Some(_), Reject::Slippage { .. }) => "a slipping leg",
                    (Some(_), Reject::ReduceOnly) => "a reduce-only leg with nothing to reduce",
                    (Some(_), Reject::HouseCapacity) => "a leg over the house's capacity",
                    (Some(_), _) => "another leg refusal",
                    (None, Reject::InsufficientMargin { .. } | Reject::WeekendMargin { .. }) => "the combined margin",
                    (None, _) => "another order refusal",
                });
                control.apply(&Sequenced { seq, ts, cmd: cancel_all(&a, a.account, n) }).expect("in sequence");
                let encoded = |engine: &Engine| serde_json::to_value(engine).expect("an engine encodes");
                prop_assert_eq!(encoded(&h.engine), encoded(&control), "a refusal changes nothing but the nonce");
                prop_assert_eq!(h.engine.state_root(), control.state_root());
            }
            [Event::MultiOrderAccepted { group, legs, .. }, rest @ ..] => {
                prop_assert_eq!(*group, seq);
                let done: Vec<_> = rest
                    .iter()
                    .filter_map(|event| match event {
                        Event::Fill(fill) => Some(fill.clone()),
                        _ => None,
                    })
                    .collect();
                prop_assert_eq!(done.len(), specs.len());
                prop_assert_eq!(
                    legs.iter().map(|(_, id)| *id).collect::<Vec<_>>(),
                    done.iter().map(|fill| fill.order_id).collect::<Vec<_>>()
                );
                reached.insert("a filled order");
                // Sent one at a time, where every leg would fill, the legs give these fills and these books.
                let sent: Vec<Vec<Event>> = specs
                    .iter()
                    .map(|leg| {
                        let (side, qty, quoted) = (leg.side, leg.qty.to_string(), leg.quoted.to_string());
                        match case.reduce_only {
                            true => reduce(&mut singles, &b, leg.market, side, &qty, &quoted),
                            false => trade(&mut singles, &b, leg.market, side, &qty, &quoted),
                        }
                    })
                    .collect();
                if sent.iter().all(|events| fills(events).len() == 1) {
                    reached.insert("legs that fill one at a time");
                    let alone: Vec<_> = sent.iter().flat_map(|events| fills(events)).collect();
                    if case.max_slippage_bps.is_none() {
                        prop_assert_eq!(
                            alone
                                .iter()
                                .map(|fill| (fill.market, fill.qty, fill.price, fill.realised_pnl, fill.profit_fee))
                                .collect::<Vec<_>>(),
                            done.iter()
                                .map(|fill| (fill.market, fill.qty, fill.price, fill.realised_pnl, fill.profit_fee))
                                .collect::<Vec<_>>()
                        );
                        prop_assert_eq!(
                            h.engine.accounts()[&a.account].clone(),
                            singles.engine.accounts()[&b.account].clone()
                        );
                        prop_assert_eq!(h.engine.house_nav(), singles.engine.house_nav());
                    }
                }
            }
            other => return Err(TestCaseError::fail(format!("neither accepted nor rejected: {other:?}"))),
        }
        prop_assert!(h.engine.indexes_match_restore(), "the derived indexes equal what a rebuild gives");
        prop_assert!(
            h.engine.binary_holders_match_holdings(),
            "each binary market's holders are the accounts holding it"
        );
        prop_assert!(h.engine.strike_books_match_holdings(), "each strike's book is its holdings' sum");
        h.assert_conserved(Fixed::ZERO);
        prop_assert_eq!(replayed(&h).state_root(), h.engine.state_root(), "the log replays to the same root");
        Ok(())
    });
    if let Err(failure) = result {
        panic!("{failure}");
    }
    let reached = reached.into_inner();
    for part in ["a filled order", "legs that fill one at a time", "a slipping leg", "the combined margin"] {
        assert!(reached.contains(part), "the generated cases never reached {part}: {reached:?}");
    }
}
