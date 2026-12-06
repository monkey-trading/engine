//! What the state root and the vault's exit make of a holder's contracts.

use super::settlement::straddling;
use super::trading::{balance, buy, market_ready, sell};
use super::*;

#[test]
fn an_account_proof_values_yes_at_the_mid_and_no_at_one_less_it() {
    let (mut h, client, _) = market_ready();
    let (below, above) = straddling(&h);
    buy(&mut h, &client, below, "100");
    sell(&mut h, &client, above, "60");
    h.engine.state_root();
    let proof = h.engine.account_proof(client.account).expect("the account has a proof");
    assert!(proof.verify(proof.root));
    assert_eq!(proof.positions.len(), 2, "each holding is a position leaf at its market");
    let mark = |id| h.engine.markets()[&id].mark.unwrap();
    let want = balance(&h, &client)
        + mark(below).mul(Fixed::from_int(100))
        + (Fixed::from_int(1) - mark(above)).mul(Fixed::from_int(60));
    assert_eq!(proof.equity(), Some(want));
    // The house's side reads the same convention: the clients' quantity less their cost is what they would be paid.
    for market in &proof.markets {
        let state = &h.engine.markets()[&market.market];
        assert_eq!((market.leaf.client_qty, market.leaf.client_cost), (state.client_qty, state.client_cost));
    }
    // Yes held 100 and no held 60 at two strikes: the quantities net to 100 and -60, and no costs 60 at entry 1.
    let leaf = |id| &proof.markets.iter().find(|m| m.market == id).unwrap().leaf;
    assert_eq!((leaf(below).client_qty, leaf(below).client_cost), (Fixed::from_int(100), Fixed::ZERO));
    assert_eq!((leaf(above).client_qty, leaf(above).client_cost), (Fixed::from_int(-60), Fixed::from_int(-60)));
}

#[test]
fn nav_carries_the_contracts_the_house_owes_at_the_mid() {
    let (mut h, client, _) = market_ready();
    let (below, above) = straddling(&h);
    let nav = h.engine.house_nav();
    buy(&mut h, &client, below, "100");
    sell(&mut h, &client, above, "60");
    let mark = |id| h.engine.markets()[&id].mark.unwrap();
    let owed = mark(below).mul(Fixed::from_int(100)) + (Fixed::from_int(1) - mark(above)).mul(Fixed::from_int(60));
    // The premiums are in house cash and the claims against them are subtracted: NAV moves by the spread alone.
    let change = h.engine.house_nav() - nav;
    assert!(change.is_positive() || change.is_zero(), "{change}");
    assert!(change < owed, "NAV does not take the whole premium as profit");
    h.assert_conserved(Fixed::ZERO);
}
