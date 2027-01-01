//! Accounts a witness gives in part (`engine_core::witness`): a unit that reads none of an account's entries gets the
//! account without them, each forgery of what the witness says it left out is refused, and a unit that reads an entry
//! left out, or a market's resting orders while an account's orders are left out, ends the step naming it.

use engine_core::command::{Command, Sequenced};
use engine_core::machine::{CommandInput, Continuation};
use engine_core::merkle::{account_key, counts_key, position_key};
use engine_core::witness::{Builder, Keep, Missing, Outcome, Witness, WitnessError};
use serde_json::{Value, json};

use super::forged::{joined, sections};
use super::*;

/// The witness of the next `Tick`'s first unit, which reads no account, for `lists`, with each account given in part
/// and the part of the tree reaching `keys` too, so a forgery of a leaf there meets its own refusal.
pub(super) fn tick(
    h: &mut Harness,
    lists: [Vec<Listed>; 2],
    keys: &std::collections::BTreeSet<engine_core::eip712::B256>,
) -> (Witness, Outcome, CommandInput) {
    h.engine.state_root();
    let seq = h.engine.last_seq().map_or(0, |seq| seq + 1);
    let sequenced = Sequenced { seq, ts: h.ts + 1_000, cmd: Command::Tick };
    let input = CommandInput::new(sequenced.clone(), None);
    let continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), false);
    let witness = Builder::new(&h.engine).witness(&continuation, lists, &Keep::default(), keys);
    let outcome = witness.clone().step(&input).expect("the tick's first unit proves from its first witness");
    (witness, outcome, input)
}

#[test]
fn an_account_a_unit_reads_none_of_is_given_without_its_entries_and_forging_what_is_left_out_is_refused() {
    let (mut h, owner) = family_session(ProtocolVersion::LATEST);
    // A fill whose markout is still pending at the tick, which reads none.
    let client = Client::new(1);
    assert_eq!(client.account, owner, "the session's owner");
    let fill = common::close_spread::trade(&mut h, &client, BTC, Side::Buy, "0.01", "99500");
    assert!(fill.iter().any(|e| matches!(e, engine_core::event::Event::Fill(_))), "{fill:?}");
    let keys = [position_key(owner, BTC)].into_iter().collect();
    let (honest, outcome, input) = tick(&mut h, [vec![Listed::Account(owner)], Vec::new()], &keys);
    let (header, engine, markets, part) = sections(&honest);
    let step = |header: &Value, engine: &Value| joined(header, engine, &markets, &part).step(&input);
    assert_eq!(step(&header, &engine).unwrap().claim, outcome.claim, "an honest round trip");
    let key = address(owner);
    let left = header["given"]["entries"][&key].clone();
    let positions = left["positions"].as_u64().unwrap_or(0);
    assert!(positions > 0, "the owner's positions are left out: {left}");
    assert!(engine["accounts"][&key]["positions"].as_object().is_none_or(|held| held.is_empty()), "none given");

    let mut forged = header.clone();
    forged["given"]["entries"][&key]["positions"] = json!(positions + 1);
    assert_eq!(step(&forged, &engine).err(), Some(WitnessError::LeafMismatch(account_key(owner))), "a count");
    // The pending markout the unit does not read is left out, and its count leaf binds how many are.
    let markouts = left["markouts"].as_u64().unwrap_or(0);
    assert!(markouts > 0, "the pending markout left out: {left}");
    let mut forged = header.clone();
    forged["given"]["entries"][&key]["markouts"] = json!(markouts - 1);
    assert_eq!(step(&forged, &engine).err(), Some(WitnessError::LeafMismatch(counts_key(owner))), "a markout");
    // A position the account holds, said to be absent, is a leaf the part holds and the witness leaves out.
    let mut forged = header.clone();
    let mut absent = left["absent"].as_array().cloned().unwrap_or_default();
    absent.push(json!(["position", BTC]));
    forged["given"]["entries"][&key]["absent"] = json!(absent);
    let omitted = Some(WitnessError::Omitted(position_key(owner, BTC)));
    assert_eq!(step(&forged, &engine).err(), omitted, "a held position proven absent");
    // Every entry given: the witness says it left out none of what it does not give.
    let mut forged = header.clone();
    forged["given"]["entries"][&key]["positions"] = json!(0);
    let mismatch = Some(WitnessError::LeafMismatch(account_key(owner)));
    assert_eq!(step(&forged, &engine).err(), mismatch, "positions left out counted as none");
}

/// The first witness the builder tries for a unit gives each account's entries at the markets the unit reads: a unit
/// that reads more of an account, or a market's resting orders, ends the step naming what it read, and the builder's
/// next witness gives it, which every unit then proves from (`every_unit_of_a_session_*`).
#[test]
fn a_unit_that_reads_an_entry_left_out_ends_naming_it_and_one_reading_a_book_needs_every_order() {
    let (h, _) = family_session(ProtocolVersion::LATEST);
    let (mut entries, mut books, mut part) = (0, 0, 0);
    prove_log(&h.log, |unit| {
        part += usize::from(sections(unit.witness).0["given"]["entries"].is_object());
        let first = Builder::new(unit.engine).witness(
            unit.continuation,
            [unit.list.to_vec(), Vec::new()],
            unit.keep,
            &std::collections::BTreeSet::new(),
        );
        match catch_unwind(AssertUnwindSafe(|| first.step(unit.input))) {
            Err(payload) => match payload.downcast_ref::<Missing>() {
                Some(Missing::AccountEntry { .. }) => entries += 1,
                Some(Missing::Orders) => books += 1,
                other => panic!("a step ended on another kind: {other:?}"),
            },
            Ok(Ok(outcome)) => assert_eq!(outcome.claim, unit.outcome.claim, "the first witness sufficed"),
            Ok(Err(_)) => {}
        }
    });
    assert!(part > 0, "no unit's witness gave an account in part");
    assert!(entries > 0 && books > 0, "{entries} units read an entry left out, {books} a book");
}

/// A multi-order copies its account into the continuation's overlay, so a witness that leaves out any of the account's
/// entries cannot carry the copy: an encoding or comparison of a map with entries left out ends the step, the builder
/// gives the account whole, and every unit reaches the whole replay's claim (`account::Held`).
/// A witness that gives a market decides each entry there of an account it gives in part, so the market's holders and
/// levels are each a whole market's among the accounts given: one that drops such a position and counts it left out is
/// refused (`witness::entries`).
#[test]
fn a_witness_leaving_out_a_position_at_a_market_it_gives_is_refused() {
    let (mut h, owner) = family_session(ProtocolVersion::LATEST);
    let client = Client::new(1);
    h.price(ETH, "2890");
    let fill = common::close_spread::trade(&mut h, &client, ETH, Side::Sell, "0.1", "2880");
    assert!(fill.iter().any(|e| matches!(e, engine_core::event::Event::Fill(_))), "{fill:?}");
    assert!(h.engine.accounts()[&owner].positions.contains_key(&BTC), "the owner holds BTC");
    h.engine.state_root();
    let seq = h.engine.last_seq().map_or(0, |seq| seq + 1);
    let input = CommandInput::new(Sequenced { seq, ts: h.ts + 1_000, cmd: Command::Tick }, None);
    let continuation = Continuation::init(seq, h.ts + 1_000, input.commitment(), false);
    let keep = Keep { markets: [BTC].into(), ..Keep::default() };
    let lists = [vec![Listed::Account(owner)], Vec::new()];
    let witness = Builder::new(&h.engine).witness(&continuation, lists, &keep, &Default::default());
    witness.clone().step(&input).expect("the honest witness proves");
    let (header, engine, markets, part) = sections(&witness);
    let key = address(owner);
    let left = header["given"]["entries"][&key]["positions"].as_u64().expect("ETH left out");
    let mut forged = header.clone();
    forged["given"]["entries"][&key]["positions"] = json!(left + 1);
    let mut dropped = engine.clone();
    for map in ["positions", "opened_at", "levels"] {
        if let Some(entries) = dropped["accounts"][&key].get_mut(map).and_then(Value::as_object_mut) {
            entries.remove(&BTC.to_string());
        }
    }
    let undecided = format!("an account given in part with an entry at market {BTC} neither given nor proven absent");
    let step = joined(&forged, &dropped, &markets, &part).step(&input).err();
    assert_eq!(step, Some(WitnessError::Malformed(undecided)), "a position at a market given");
}

/// An account that rests an order cancels an order id that another account holds, which the engine rejects. The
/// order's leaf is keyed by its id alone, so no witness can prove that the first account holds no order there. Its
/// witness therefore gives all of the first account's orders, and every unit proves to the whole replay's claim.
#[test]
fn a_cancel_of_an_order_another_account_holds_proves_to_the_whole_replays_claim() {
    let (mut h, owner) = family_session(ProtocolVersion::LATEST);
    let client = Client::new(1);
    let rested = rest_for(&mut h, &client, owner, (BTC, Side::Buy, "0.01"), "50000");
    assert!(rested.iter().any(|e| matches!(e, engine_core::event::Event::OrderAccepted { .. })), "{rested:?}");
    let other = Client::new(9).account;
    let theirs = *h.engine.accounts()[&other].orders.keys().next().expect("the other account rests an order");
    let refused = common::pre_open::cancel(&mut h, &client, theirs);
    assert!(h.engine.accounts()[&other].orders.contains_key(&theirs), "the other account's order stays: {refused:?}");
    let seq = h.log.last().expect("the cancel").seq;
    let mut whole = 0;
    let proved = prove_log(&h.log, |unit| {
        let cancel = unit.input.sequenced().seq == seq;
        whole +=
            usize::from(cancel && sections(unit.witness).0["given"]["entries"][address(owner)]["orders"].is_null());
    });
    assert!(proved.sparse > 0 && whole > 0, "{proved:?}: {whole} units of the cancel gave the owner's orders whole");
}

#[test]
fn a_multi_order_by_an_account_with_a_resting_order_proves_to_the_whole_replays_claim() {
    let (mut h, owner) = family_session(ProtocolVersion::LATEST);
    let client = Client::new(1);
    let rested = rest_for(&mut h, &client, owner, (BTC, Side::Buy, "0.01"), "50000");
    assert!(rested.iter().any(|e| matches!(e, engine_core::event::Event::OrderAccepted { .. })), "{rested:?}");
    h.price(BTC, "99500");
    h.price(ETH, "2890");
    let legs = common::batch::legs(&[(BTC, Side::Buy, "0.01", "99600"), (ETH, Side::Sell, "0.1", "2880")]);
    let nonce = h.engine.next_request_nonce(owner);
    let events = h.cmd(common::batch::multi_order(&h, &client, owner, nonce, legs, false, None));
    assert!(matches!(events.first(), Some(engine_core::event::Event::MultiOrderAccepted { .. })), "{events:?}");
    let mut whole = 0;
    let proved = prove_log(&h.log, |unit| {
        let multi = matches!(unit.input.sequenced().cmd, Command::AccessMultiOrder { .. });
        let given = &sections(unit.witness).0["given"]["entries"];
        whole += usize::from(multi && given.get(address(owner)).is_none());
    });
    assert!(proved.sparse > 0 && whole > 0, "{proved:?}: {whole} units of the multi-order gave the owner whole");
}
