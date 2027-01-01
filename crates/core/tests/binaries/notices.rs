//! These tests check the markets' pending listing notices, which have leaves of their own in protocol version
//! `ProtocolVersion::NOTICE_LEAVES` and later.
//!
//! The tests check these rules:
//!
//! - A witness gives a notice only to a unit that reads it, so a price's witness leaves out every notice.
//! - When a unit reads a market's bounds but not its notice, the witness gives the bounds and leaves out the notice.
//!   When a unit reads neither, the witness leaves out the bounds and the notice together.
//! - A relisting that applies a notice reads the notice. The root writes the notice's leaf together with its market's
//!   bounds leaf.
//! - The version's activation moves the notices after every other part, at most one notice in each unit. An
//!   activation that starts at `V123` moves only the notices. One that starts at `V122` first moves `V123`'s parts.
//!   Every unit of the activation proves from its witness.

use std::collections::BTreeSet;

use super::*;
use common::witness::{copy, prove_log, quiet_missing};
use engine_core::command::Command;
use engine_core::machine::{CommandInput, Continuation};
use engine_core::merkle::Lodging;
use engine_core::witness::{Witness, WitnessError};

/// Leaves a markup notice pending on BTC and on ETH, each due a notice period from now.
fn announce(h: &mut Harness) {
    for market in [BTC, common::ETH] {
        let markup_bps = h.engine.markets()[&market].spec.financing.markup_bps + 1;
        h.operator_admin(AdminCommand::AnnounceMarkup { market, markup_bps, effective_at: h.ts + NOTICE_MS });
    }
}

/// Returns whether `witness` leaves out `market`'s notice. The witness may leave out the notice alone. It may also
/// leave out the notice together with the market's bounds.
fn notice_left_out(witness: &Witness, market: MarketId) -> bool {
    witness.lodged_left().contains(&Lodging::ListingNotice(market)) || witness.bounds_left().contains(&market)
}

/// Returns how many notices have a leaf of their own at `engine`'s state.
fn notices(engine: &engine_core::Engine) -> usize {
    engine.lodged_now().iter().filter(|(part, _)| matches!(part, Lodging::ListingNotice(_))).count()
}

/// Returns how many parts other than the notices have a leaf of their own at `engine`'s state.
fn other_parts(engine: &engine_core::Engine) -> usize {
    engine.lodged_now().iter().filter(|(part, _)| !matches!(part, Lodging::ListingNotice(_))).count()
}

#[test]
fn a_unit_that_reads_no_listing_notice_is_given_none() {
    quiet_missing();
    let (mut h, _) = launched(params());
    h.fresh_roots = true;
    announce(&mut h);
    set_level(&mut h, LEVEL);
    h.price(BTC, "100500");
    h.price(BTC, "100600");
    let (mut prices, mut left) = (0, 0);
    prove_log(&h.log, |unit| {
        if matches!(unit.input.sequenced().cmd, Command::Prices { .. }) && notices(unit.engine) == 2 {
            prices += 1;
            let out = [BTC, common::ETH].map(|market| notice_left_out(unit.witness, market));
            left += usize::from(out == [true, true]);
        }
    });
    assert!(prices >= 2, "{prices} units of a price ran with both notices pending");
    assert_eq!(left, prices, "every unit of a price leaves both notices out");
}

#[test]
fn a_relisting_reads_its_notice_and_the_root_writes_the_notices_leaf() {
    let (mut h, _) = launched(params());
    h.fresh_roots = true;
    announce(&mut h);
    h.advance(NOTICE_MS);
    let mut spec = h.engine.markets()[&common::ETH].spec.clone();
    spec.financing.markup_bps += 1;
    h.operator_admin(AdminCommand::UpsertMarket(spec));
    assert!(!h.engine.operator_bounds().markups.contains_key(&common::ETH), "the relisting spends ETH's notice");
    assert!(h.engine.operator_bounds().markups.contains_key(&BTC), "BTC's notice still waits");
    let relisting = h.log.last().expect("the relisting").seq;
    let mut read = 0;
    let proved = prove_log(&h.log, |unit| {
        if unit.input.sequenced().seq == relisting && !notice_left_out(unit.witness, common::ETH) {
            read += 1;
        }
    });
    assert!(read > 0, "the relisting's witness gives ETH's notice: {proved:?}");
}

#[test]
fn a_witness_that_misstates_a_notice_is_rejected() {
    let (mut h, _) = launched(params());
    announce(&mut h);
    h.price(BTC, "100500");
    // A second notice for ETH replaces the first. The unit reads ETH's bounds, but not the notice it replaces.
    let markup_bps = h.engine.markets()[&common::ETH].spec.financing.markup_bps + 2;
    let effective_at = h.ts + NOTICE_MS;
    h.operator_admin(AdminCommand::AnnounceMarkup { market: common::ETH, markup_bps, effective_at });
    let eth = Lodging::ListingNotice(common::ETH);
    let (mut apart, mut with_bounds) = (0, 0);
    prove_log(&h.log, |unit| {
        let step = |witness: Option<Witness>| witness.expect("JSON").step(unit.input);
        if apart == 0 && unit.witness.lodged_left().contains(&eth) {
            // A notice that the witness neither gives nor leaves out changes the market's bounds leaf.
            let named: BTreeSet<Lodging> =
                unit.witness.lodged_left().iter().filter(|part| **part != eth).cloned().collect();
            let result = step(unit.witness.forged(|_| {}, named));
            assert!(matches!(result, Err(WitnessError::LeafMismatch(_))), "{result:?}");
            apart += 1;
        }
        if with_bounds == 0 && unit.witness.bounds_left().contains(&common::ETH) && notices(unit.engine) == 2 {
            // A witness that leaves out the market's bounds and also names the market's notice as left out is
            // rejected.
            let mut named = unit.witness.lodged_left().clone();
            named.insert(eth.clone());
            let result = step(unit.witness.forged(|_| {}, named));
            let reason = "is left out with its market's bounds";
            assert!(matches!(&result, Err(WitnessError::Malformed(text)) if text.contains(reason)), "{result:?}");
            with_bounds += 1;
        }
    });
    assert_eq!((apart, with_bounds), (1, 1), "a unit that reads ETH's bounds and one that does not");
}

#[test]
fn a_notice_left_out_before_its_version_is_rejected() {
    let (mut h, _) = launched_at(ProtocolVersion::V123, params());
    announce(&mut h);
    let mut tried = 0;
    prove_log(&h.log, |unit| {
        if unit.engine.protocol_version() != ProtocolVersion::V123 || tried > 0 {
            return;
        }
        let left = BTreeSet::from([Lodging::ListingNotice(BTC)]);
        let result = unit.witness.forged(|_| {}, left).expect("JSON").step(unit.input);
        let reason = "which is not in a leaf of its own";
        assert!(matches!(&result, Err(WitnessError::Malformed(text)) if text.contains(reason)), "{result:?}");
        tried += 1;
    });
    assert_eq!(tried, 1);
}

#[test]
fn the_activation_moves_the_notices_last_one_a_unit_and_each_unit_proves_from_its_witness() {
    // An activation that starts at `V123` moves only the notices. One that starts at `V122` first moves `V123`'s
    // parts.
    for from in [ProtocolVersion::V123, ProtocolVersion::V122] {
        let (mut h, _) = launched_at(from, params());
        h.fresh_roots = true;
        announce(&mut h);
        let mut engine = copy(&h.engine);
        h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::NOTICE_LEAVES });
        let activation = h.log.last().expect("the activation is logged").clone();
        let input = CommandInput::new(activation.clone(), None);
        let mut continuation = Continuation::init(activation.seq, activation.ts, input.commitment(), true);
        // Each entry counts the notices and the other parts that have leaves of their own after a unit.
        let mut moved = vec![(notices(&engine), other_parts(&engine))];
        while continuation.halted().is_none() {
            engine = copy(&engine);
            continuation = Continuation::decode(&continuation.encode()).expect("a continuation decodes");
            continuation = engine.step(continuation, &input).expect("the unit runs").0;
            moved.push((notices(&engine), other_parts(&engine)));
        }
        let (first, last) = (moved[0], moved[moved.len() - 1]);
        assert_eq!(first.0, 0, "no notice has a leaf of its own under {from:?}");
        assert_eq!(last.0, 2, "{from:?}: {moved:?}");
        let one_a_unit = moved.windows(2).all(|pair| pair[1].0 == pair[0].0 || pair[1].0 == pair[0].0 + 1);
        assert!(one_a_unit, "{from:?}: at most one notice moves in each unit: {moved:?}");
        let last_of_all = moved.iter().all(|(notices, others)| *notices == 0 || *others == last.1);
        assert!(last_of_all, "{from:?}: the notices move after every other part: {moved:?}");
        if from == ProtocolVersion::V122 {
            assert!(first.1 == 0 && last.1 > 0, "{from:?}: the activation also moves V123's parts: {moved:?}");
        }
        assert_eq!(engine.state_root(), h.engine.state_root(), "{from:?}: unit by unit to the whole activation's root");
        h.price(BTC, "100500");
        let proved = prove_log(&h.log, |_| {});
        assert_eq!(proved.activation, 0, "{from:?}: every unit of the activation proves from its witness: {proved:?}");
    }
}
