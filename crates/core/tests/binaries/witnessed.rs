//! Witnesses of binary units (`engine_core::witness`): an account's bets and CFD positions given or left out by their
//! market's kind, a forged bet at a strike given refused, and a bets-only account's multi-order proved unit by unit.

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
use engine_core::witness::{Witness, WitnessError};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// A witness that gives an account's bet in a strike and leaves out its CFD position in a market it does not give: the
/// root reads each position leaf from the map its market's kind holds, so the witness is built and its unit proves. One
/// that drops the bet at the strike it gives and counts it left out is refused, as a strike's holders and bets are each
/// a whole strike's among the accounts given.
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
    witness.clone().step(&input).expect("the unit proves from the witness");
    let key = address(client.account);
    let forged = edited(&witness, |header, engine| {
        let bets = &mut header["given"]["entries"][&key]["bets"];
        *bets = json!(bets.as_u64().unwrap_or(0) + 1);
        engine["accounts"][&key]["binaries"].as_object_mut().expect("its bets").remove(&low.to_string());
    });
    let undecided = format!("an account given in part with an entry at market {low} neither given nor proven absent");
    assert_eq!(forged.step(&input).err(), Some(WitnessError::Malformed(undecided)));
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

/// `witness` with its header and engine sections, the first two, changed by `edit`.
fn edited(witness: &Witness, edit: impl FnOnce(&mut Value, &mut Value)) -> Witness {
    let bytes = witness.encode();
    let len = |at: usize| usize::try_from(u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())).unwrap();
    let header_end = 8 + len(0);
    let engine_end = header_end + 8 + len(header_end);
    let mut header: Value = serde_json::from_slice(&bytes[8..header_end]).unwrap();
    let mut engine: Value = serde_json::from_slice(&bytes[header_end + 8..engine_end]).unwrap();
    edit(&mut header, &mut engine);
    let mut joined = Vec::new();
    for json in [&header, &engine] {
        let text = serde_json::to_vec(json).unwrap();
        joined.extend(u64::try_from(text.len()).unwrap().to_le_bytes());
        joined.extend(text);
    }
    joined.extend(&bytes[engine_end..]);
    Witness::decode(&joined).expect("an edited witness still decodes")
}
