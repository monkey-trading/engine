use engine_core::binary::{BinaryPayoutRow, BinarySettled, PayoutsTree};
use engine_core::event::Event;
use engine_core::financing::{ChargesTree, FinancingRow};
use engine_core::{DerivedOutput, Fixed};
use tokio::sync::watch;

use super::*;
use crate::api::tests::api_state;
use crate::history::derived::DerivedRows;
use crate::log::Manifest;

#[tokio::test]
async fn a_holders_payout_at_each_strike_of_a_durable_command_proves_against_the_logged_roots() {
    let (yes, no) = (rows(7, &[1, 2, 3]), rows(8, &[2, 4]));
    let events = [settled(7, &yes), Event::AdminApplied, settled(8, &no), settled(9, &[])];
    let output = DerivedOutput { financing: Vec::new(), binary_payouts: [yes.clone(), no.clone()].concat() };
    let (state, kept, flushed) = state();
    kept.send_modify(|kept| kept.keep(9, Derived::of(9, &events, output).unwrap().expect("rows")));
    flushed.send_modify(|manifest| manifest.flushed = Some(Offset::start_of(9)));

    let view = read(&state, account(2), 9).await.expect("kept and durable");
    assert_eq!(view.seq, 9);
    let roots = [PayoutsTree::new(&yes).root(), PayoutsTree::new(&no).root(), B256::ZERO];
    for ((settlement, root), (index, market)) in view.settlements.iter().zip(roots).zip([(0, 7), (2, 8), (3, 9)]) {
        assert_eq!((settlement.event, settlement.market, settlement.root), (Offset { seq: 9, index }, market, root));
    }
    for (settlement, row) in view.settlements.iter().zip([yes[1], no[0]]) {
        let proof = settlement.proof.as_ref().expect("the account held both strikes");
        assert!(proof.verify(settlement.root));
        assert_eq!(proof.row(), row);
    }
    assert!(view.settlements[2].proof.is_none(), "a strike nobody held");
    // An account that held the first strike alone has no proof at the second.
    let view = read(&state, account(1), 9).await.expect("kept and durable");
    assert!(view.settlements[0].proof.as_ref().is_some_and(|proof| proof.verify(view.settlements[0].root)));
    assert!(view.settlements[1].proof.is_none());
}

#[tokio::test]
async fn a_command_that_settled_nothing_held_is_not_found_by_this_read_nor_a_settlement_by_the_financing_read() {
    let (state, kept, flushed) = state();
    flushed.send_modify(|manifest| manifest.flushed = Some(Offset::start_of(10)));
    let charges = vec![FinancingRow { account: account(1), market: 1, amount: Fixed::ONE }];
    let rollover = Event::FinancingApplied {
        at: 0,
        span: 0,
        positions: 1,
        accounts: 1,
        net: Fixed::ONE,
        root: ChargesTree::new(&charges).root(),
    };
    kept.send_modify(|kept| kept.keep(9, Derived::of(9, &[rollover], charges.into()).unwrap().expect("rows")));
    assert!(matches!(read(&state, account(1), 9).await, Err(ApiError::NotFound)), "a rollover alone");
    let payouts = rows(7, &[1]);
    let output = DerivedOutput { financing: Vec::new(), binary_payouts: payouts.clone() };
    kept.send_modify(|kept| kept.keep(10, Derived::of(10, &[settled(7, &payouts)], output).unwrap().expect("rows")));
    let financing = crate::api::financing::financing(State(state.clone()), Path((format!("{}", account(1)), 10))).await;
    assert!(matches!(financing, Err(ApiError::NotFound)), "a settlement alone");
    assert!(read(&state, account(1), 10).await.is_ok());
    flushed.send_modify(|manifest| manifest.flushed = Some(Offset::start_of(9)));
    assert!(matches!(read(&state, account(1), 10).await, Err(ApiError::NotFound)), "not durable yet");
}

#[tokio::test]
async fn a_strike_paid_over_two_commands_proves_each_holder_against_the_root_of_the_command_that_paid_it() {
    // One strike's holders paid by two commands: the first leaves two of them, the second pays those.
    let (first, second) = (rows(7, &[1, 2]), rows(7, &[3, 4]));
    let commands = [(9, settled_leaving(7, &first, 2), first.clone()), (10, settled(7, &second), second.clone())];
    let (state, kept, flushed) = state();
    for (seq, event, paid) in &commands {
        let output = DerivedOutput { financing: Vec::new(), binary_payouts: paid.clone() };
        // The stored rows check against the logged root as the kept ones do.
        let checked = Derived::checked(*seq, std::slice::from_ref(event), output.clone()).unwrap();
        assert!(checked.is_some(), "seq {seq}'s rows prove against its own root");
        kept.send_modify(|kept| {
            kept.keep(*seq, Derived::of(*seq, std::slice::from_ref(event), output).unwrap().unwrap())
        });
    }
    flushed.send_modify(|manifest| manifest.flushed = Some(Offset::start_of(11)));
    let roots = [PayoutsTree::new(&first).root(), PayoutsTree::new(&second).root()];
    assert_ne!(roots[0], roots[1]);
    for (seed, paid_at) in [(1, 9), (2, 9), (3, 10), (4, 10)] {
        for (seq, root) in [(9, roots[0]), (10, roots[1])] {
            let view = read(&state, account(seed), seq).await.expect("kept and durable");
            let [settlement] = &view.settlements[..] else { panic!("one settlement at seq {seq}: {view:?}") };
            assert_eq!((settlement.market, settlement.root), (7, root));
            match &settlement.proof {
                Some(proof) => assert!(seq == paid_at && proof.verify(root) && proof.account == account(seed)),
                None => assert_ne!(seq, paid_at, "account {seed} is proven where it was paid"),
            }
        }
    }
}

// ── Helpers ──

/// An API state whose kept rows and published manifest the test sets.
fn state() -> (ApiState, watch::Sender<DerivedRows>, watch::Sender<Manifest>) {
    let (mut state, _rx) = api_state(true);
    let (kept, derived) = watch::channel(DerivedRows::default());
    let (flushed, manifest) = watch::channel(Manifest::default());
    state.history = state.history.with_derived(derived, None);
    state.manifest = manifest;
    (state, kept, flushed)
}

/// The read's answer for `account` at `seq`.
async fn read(state: &ApiState, account: AccountId, seq: u64) -> Result<BinaryPayoutsView, ApiError> {
    binary_payouts(State(state.clone()), Path((format!("{account}"), seq))).await.map(|answer| answer.0)
}

fn account(seed: u8) -> AccountId {
    AccountId([seed; 20])
}

/// One strike's rows: a payout to each of `seeds`, in ascending order.
fn rows(market: MarketId, seeds: &[u8]) -> Vec<BinaryPayoutRow> {
    seeds
        .iter()
        .map(|seed| BinaryPayoutRow {
            account: account(*seed),
            market,
            qty: Fixed::from_int(i64::from(*seed)),
            payout: Fixed::from_int(i64::from(*seed)),
        })
        .collect()
}

/// The `binary_settled` a strike over `rows` logs.
fn settled(market: MarketId, rows: &[BinaryPayoutRow]) -> Event {
    settled_leaving(market, rows, 0)
}

/// The `binary_settled` a command that pays `rows` of a strike logs, leaving `remaining` of its holders.
fn settled_leaving(market: MarketId, rows: &[BinaryPayoutRow], remaining: u64) -> Event {
    Event::BinarySettled(BinarySettled {
        market,
        strike: Fixed::ONE,
        expiry_ms: 0,
        average: Some(Fixed::ONE),
        yes: true,
        void: false,
        holders: rows.len() as u64,
        paid: rows.iter().map(|row| row.payout).sum(),
        payouts_root: PayoutsTree::new(rows).root(),
        remaining,
    })
}
