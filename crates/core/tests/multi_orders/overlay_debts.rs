//! From `V117` a multi-leg order's legs settle no debt, so a decoded overlay keeps the account's bets, the write-offs
//! in its period result and its write-off record as the state holds them. Before `V117` a leg's debt could sell a bet
//! back and write off what was left, so an overlay that sells a bet back or writes more off is admitted within what a
//! leg could do; from `V117` it is refused before it changes anything.

use super::binaries::{V116, V117, settling};
use super::*;
use common::batch::multi_order_screened;
use common::close_spread::attest;
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::deposits::DepositUpdate;
use engine_core::emissions::{EmissionSchedule, TokenUnits};
use engine_core::machine::{CommandInput, Continuation, StepError};
use reorg::{credit, receipt, rejected, revision};
use serde_json::Value;

#[test]
fn an_overlay_selling_a_bet_back_is_admitted_only_before_v117() {
    let sold = |version| {
        let (h, _, market, cmd) = settling(version);
        admitted(&h, cmd, &|parts| {
            let bets = parts["acct"]["binaries"].as_object_mut().expect("the account's bets");
            assert!(bets.remove(&market.to_string()).is_some(), "the account holds the strike");
        })
    };
    assert!(sold(V116));
    assert!(!sold(V117));
}

#[test]
fn an_overlay_writing_off_more_is_admitted_only_before_v117() {
    let written_off = |version, edit: &dyn Fn(&mut Value)| {
        let (h, cmd) = reversed(version);
        admitted(&h, cmd, edit)
    };
    let in_the_result = |parts: &mut Value| parts["period_result"]["written_off"] = "1".into();
    let against_the_deposit = |parts: &mut Value| {
        let deposits = parts["reversed"]["deposits"].as_array_mut().expect("the write-off record");
        deposits.last_mut().expect("the reversed deposit")["written_off"] = "1".into();
    };
    for (case, edit) in
        [("in the result", &in_the_result as &dyn Fn(&mut Value)), ("against the deposit", &against_the_deposit)]
    {
        assert!(written_off(V116, edit), "{case}");
        assert!(!written_off(V117, edit), "{case}");
    }
}

/// Steps `cmd`, the order next after `h`'s log, on a replay of the log up to the first unit boundary whose overlay holds
/// the legs' parts, edits those parts with `edit` and steps once from there: whether the step admitted it. A refusal is
/// as malformed and changes nothing.
fn admitted(h: &Harness, cmd: Command, edit: &dyn Fn(&mut Value)) -> bool {
    let mut engine = replayed(h);
    let sequenced = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd };
    let input = CommandInput::new(sequenced.clone(), None);
    let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), true);
    loop {
        continuation = engine.step(continuation, &input).expect("an honest unit").0;
        let mut value: Value = serde_json::from_slice(&continuation.encode()).expect("an encoding");
        let walk = value.pointer_mut("/program/work/0/multi/overlay/parts").filter(|parts| parts.is_object());
        if let Some(parts) = walk {
            edit(parts);
            let forged = Continuation::decode(&serde_json::to_vec(&value).unwrap()).expect("it decodes");
            let root = engine.state_root();
            return match engine.step(forged, &input) {
                Ok(_) => true,
                Err(error) => {
                    assert_eq!(error, StepError::Malformed);
                    assert_eq!(engine.state_root(), root, "a refusal changes nothing");
                    false
                }
            };
        }
        assert!(continuation.halted().is_none(), "no unit leaves the legs' parts");
    }
}

/// At `version`, with MONKEY emissions started so fills keep a period result, a client whose deposit is reversed while
/// it holds BTC and ETH at a few cents of equity, and its order closing both, whose second leg leaves it flat below
/// zero: the log and the order.
fn reversed(version: ProtocolVersion) -> (Harness, Command) {
    let mut h = super::write_off::harness(version);
    let schedule = EmissionSchedule { start_ms: h.ts, period_budget: TokenUnits(1_000_000_000_000_000_000_000) };
    h.operator_admin(AdminCommand::InitEmissions(schedule));
    h.price(BTC, "100000");
    h.price(ETH, "4000");
    h.cmd(Command::Tick);
    let client = Client::new(84);
    attest(&mut h, &client);
    let deposit = receipt(1, 9_003, 0xa3, 0xb3, client.account, "1000");
    assert_eq!(rejected(&credit(&mut h, &deposit, client.account)), None);
    assert_eq!(fills(&trade(&mut h, &client, BTC, Side::Buy, "0.05", "100000")).len(), 1);
    h.price(ETH, "4000");
    assert_eq!(fills(&trade(&mut h, &client, ETH, Side::Buy, "0.01", "4000")).len(), 1);
    h.price(BTC, "100015");
    h.price(ETH, "4000");
    let observed_at_seq = revision(&h, &deposit);
    let events = h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Reverse { receipt: deposit, observed_at_seq })));
    assert!(!events.iter().any(|e| matches!(e, Event::BadDebt { .. } | Event::CloseOut { .. })), "{events:?}");
    h.price(BTC, "100015");
    h.price(ETH, "4000");
    let specs = legs(&[(BTC, Side::Sell, "0.05", "100015"), (ETH, Side::Sell, "0.01", "4000")]);
    let n = h.engine.next_request_nonce(client.account);
    let cmd = multi_order_screened(&h, &client, (client.account, client.account), n, specs, true, None);
    (h, cmd)
}
