//! These tests check witnesses of binary units (`engine_core::witness`). A bet given with a CFD position left out
//! proves, and so does a rejected request for levels at a held strike. A settlement whose witness leaves a holder's bet
//! undecided ends the step. A multi-order from an account holding only bets proves unit by unit.

use super::micro_steps::settling;
use super::settlement::straddling;
use super::trading::buy;
use super::*;
use chrono::{TimeZone, Utc};
use common::ETH;
use common::close_spread::trade;
use common::witness::address;
use engine_core::command::{Command, Sequenced};
use engine_core::machine::{CommandInput, Continuation};
use engine_core::types::Side;
use engine_core::witness::Witness;
use serde_json::Value;
use std::collections::BTreeSet;

/// A witness that gives an account's bet in a strike and leaves out its CFD position in a market it does not give: the
/// root reads each position leaf from the map its market's kind holds, so the witness is built and its unit proves.
#[test]
fn a_witness_giving_a_bet_and_leaving_out_a_cfd_position_elsewhere_proves() {
    use engine_core::account::EntryKind;
    use engine_core::witness::{Builder, Keep, Listed};
    let (mut h, _, [low, _]) = settling();
    let client = Client::new(1);
    h.price(ETH, "3000");
    let filled = trade(&mut h, &client, ETH, Side::Buy, "1", "3000");
    assert!(filled.iter().any(|e| matches!(e, Event::Fill(_))), "{filled:?}");
    h.engine.state_root();
    let sequenced = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: Command::Tick };
    let input = CommandInput::new(sequenced.clone(), None);
    let continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), false);
    let keep = Keep { entries: [(client.account, EntryKind::Bet, u64::from(low))].into(), ..Keep::default() };
    let lists = [vec![Listed::Account(client.account)], Vec::new()];
    let witness = Builder::new(&h.engine).witness(&continuation, lists, &keep, &BTreeSet::new());
    let left = &left_out(&witness)[address(client.account)];
    assert!(left["positions"].as_u64().is_some_and(|left| left > 0), "{left}");
    witness.step(&input).expect("the unit proves from the witness");
}

/// A request to set levels at a binary strike reads the account's position there, which a strike never holds, and the
/// engine rejects it. The account's bet at the strike shares that position's leaf, so the witness gives the bet beside
/// the position it proves absent, while it leaves out the account's position in another market. Every unit proves to
/// the whole replay's claim.
#[test]
fn a_rejected_request_for_levels_at_a_held_strike_proves_to_the_whole_replays_claim() {
    let (mut h, _, [low, _]) = settling();
    let client = Client::new(1);
    h.price(ETH, "3000");
    let filled = trade(&mut h, &client, ETH, Side::Buy, "1", "3000");
    assert!(filled.iter().any(|e| matches!(e, Event::Fill(_))), "{filled:?}");
    let levels = common::levels::trailing(None, Some(100));
    let refused = common::levels::set(&mut h, &client, low, levels);
    assert!(h.engine.accounts()[&client.account].levels.is_empty(), "no levels at a strike: {refused:?}");
    let proved = common::witness::prove_log(&h.log, |_| {});
    assert!(proved.sparse > 0, "{proved:?}");
}

/// A settlement finds each holder of a strike in the strike's holders, an index built from the accounts given. A
/// witness that leaves a holder's bet at the strike undecided ends the step. Every such forgery ends the step, is
/// rejected, or reaches the honest claim (`Engine::require_decided`).
#[test]
fn a_settlement_whose_witness_leaves_a_holders_bet_undecided_ends_the_step() {
    common::witness::quiet_missing();
    let (mut h, thursday, [low, above]) = settling();
    h.advance_to(thursday + 250);
    h.cmd(Command::Tick);
    let mut ended = BTreeSet::new();
    common::witness::prove_log(&h.log, |unit| ended.extend(common::forge::undecided_forgeries(unit)));
    assert!(ended.contains(&low) || ended.contains(&above), "the markets whose index a unit read undecided: {ended:?}");
}

/// An account holding only bets places a multi-order: the units that copy it into the order's overlay encode each of
/// its maps, so they give it whole, and every unit proves to the whole replay's claim.
#[test]
fn a_multi_order_by_an_account_holding_only_bets_proves_to_the_whole_replays_claim() {
    let (mut h, client) = launched_at(ProtocolVersion::LATEST, params());
    h.advance_to(Utc.with_ymd_and_hms(2026, 10, 28, 8, 30, 0).unwrap().timestamp_millis());
    h.price(BTC, "100000");
    set_level(&mut h, LEVEL);
    let (below, _) = straddling(&h);
    buy(&mut h, &client, below, "10");
    h.price(BTC, "100000");
    h.price(ETH, "3000");
    let held = &h.engine.accounts()[&client.account];
    assert!(held.positions.is_empty() && !held.binaries.is_empty(), "bets only: {held:?}");
    let legs = common::batch::legs(&[(BTC, Side::Buy, "0.01", "100100"), (ETH, Side::Sell, "0.1", "2990")]);
    let nonce = h.engine.next_request_nonce(client.account);
    let events = h.cmd(common::batch::multi_order(&h, &client, client.account, nonce, legs, false, None));
    assert!(matches!(events.first(), Some(Event::MultiOrderAccepted { .. })), "{events:?}");
    let mut whole = 0;
    let proved = common::witness::prove_log(&h.log, |unit| {
        let multi = matches!(unit.input.sequenced().cmd, Command::AccessMultiOrder { .. });
        whole += usize::from(multi && left_out(unit.witness).get(address(client.account)).is_none());
    });
    assert!(proved.sparse > 0 && whole > 0, "{proved:?}: {whole} units of the multi-order gave the account whole");
}

/// What a witness's header, its first section, says it leaves out of each account given in part.
fn left_out(witness: &Witness) -> Value {
    let bytes = witness.encode();
    let len = usize::try_from(u64::from_le_bytes(bytes[..8].try_into().unwrap())).unwrap();
    let header: Value = serde_json::from_slice(&bytes[8..8 + len]).unwrap();
    header["given"]["entries"].clone()
}
