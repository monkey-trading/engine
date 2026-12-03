//! Senior notes from `V95`, through `Engine::apply`: terms set only by a passed normal vote, refused for the
//! operator's and the node's own commands in every state and on the fast path, and worse ones waiting out the cut
//! notice (`senior_notes/terms.rs`); subscriptions within k times the junior equity, the coupon each epoch close
//! accrues ahead of the stakers, the write-down once the junior equity is gone and redemptions after their notice
//! (`senior_notes/flows.rs`); from `V100` a subscription refused with no staking, the excess's exact reserve and the
//! accrual of a long gap in bounded commands (`senior_notes/hardening.rs`); and the leaves the vault's exit pays a
//! holding from.

mod common;

#[path = "senior_notes/flows.rs"]
mod flows;
#[path = "senior_notes/hardening.rs"]
mod hardening;
#[path = "senior_notes/redemptions.rs"]
mod redemptions;
#[path = "senior_notes/terms.rs"]
mod terms;

use common::notes::{close_due, governed, holder, set_terms, subscribe, terms};
use common::{BTC, Harness, f};
use engine_core::Engine;
use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::merkle::AccountProof;
use engine_core::notes::NOTES_MARKET;
use engine_core::protocol::ProtocolVersion;
use serde_json::Value;

/// Notes open at k = 3 over the house's 100,000,000 USD with a floor of 90,000,000, and `seed` holding `amount`
/// of them after funding `amount` and 1,000 USD more.
pub fn opened(seed: u8, amount: &str) -> (Harness, common::Client) {
    let mut h = governed(ProtocolVersion::V95, "90000000");
    set_terms(&mut h, 1, terms(30_000));
    let funded = (f(amount) + f("1000")).to_string();
    let lp = holder(&mut h, seed, &funded);
    let events = subscribe(&mut h, &lp, amount);
    assert!(matches!(events.last(), Some(Event::NotesSubscribed(_))), "{events:?}");
    (h, lp)
}

#[test]
fn a_holding_is_a_position_at_entry_zero_in_a_market_marked_at_a_notes_value_which_the_exit_pays() {
    let (mut h, lp) = opened(0x41, "3000000");
    let root = alloy_primitives::B256::from(h.engine.state_root());
    let proof: AccountProof = h.engine.account_proof(lp.account).expect("the holder's proof");
    assert!(proof.verify(root));
    assert_eq!(proof.leaf.open_positions, 1, "the holding counts as the account's one position");
    let held = proof.positions.last().expect("the holding's position");
    assert_eq!((held.market, held.position.qty, held.position.entry), (NOTES_MARKET, f("3000000"), f("0")));
    let market = proof.markets.last().expect("the notes' market");
    assert_eq!((market.leaf.mark, market.leaf.client_qty), (Some(f("1")), f("3000000")));
    // The exit values the account at its balance plus the holding at a note's value.
    assert_eq!(proof.equity(), Some(h.balance(lp.account) + f("3000000")));
}

#[test]
fn no_market_is_listed_at_the_notes_market_id() {
    // With rotation off, so the operator lists markets.
    let mut h = common::notes::voting(ProtocolVersion::V95, "90000000");
    let mut spec = common::market(
        NOTES_MARKET,
        "NOTES",
        engine_core::types::AssetClass::Crypto,
        engine_core::session::Schedule::AlwaysOpen,
        1_000,
    );
    spec.max_slippage_bps = 10_000;
    let events = h.operate(AdminCommand::UpsertMarket(spec));
    assert!(
        matches!(events.last(), Some(Event::AdminRejected { reason }) if reason.contains("senior notes")),
        "{events:?}"
    );
    assert!(!h.engine.markets().contains_key(&NOTES_MARKET));
}

#[test]
fn a_replay_reproduces_the_notes_their_queue_and_the_root() {
    let (mut h, lp) = opened(0x44, "2000000");
    h.price(BTC, "100000");
    close_due(&mut h);
    let events = common::notes::redeem(&mut h, &lp, "500000");
    assert!(matches!(events.last(), Some(Event::NotesRedemptionQueued(_))), "{events:?}");
    let expected = h.engine.state_root();
    let mut replica = Engine::new();
    for sequenced in &h.log {
        replica.apply(sequenced).unwrap();
    }
    let holdings = |engine: &Engine| engine.notes().map(|notes| (notes.holdings().clone(), notes.queue().clone()));
    assert_eq!(holdings(&replica), holdings(&h.engine));
    assert_eq!(replica.state_root(), expected);
}

#[test]
fn each_holding_and_queued_redemption_moves_the_root() {
    let root_after = |amount: &str, redeemed: Option<&str>| {
        let (mut h, lp) = opened(0x43, "1000000");
        let extra = subscribe(&mut h, &lp, amount);
        assert!(matches!(extra.last(), Some(Event::NotesSubscribed(_))), "{extra:?}");
        if let Some(redeemed) = redeemed {
            common::notes::redeem(&mut h, &lp, redeemed);
        } else {
            h.cmd(Command::Tick);
        }
        h.engine.state_root()
    };
    let base = root_after("100", None);
    assert_eq!(base, root_after("100", None));
    assert_ne!(base, root_after("101", None), "the claim is committed");
    assert_ne!(root_after("100", Some("50")), root_after("100", Some("60")), "a queued redemption is committed");
}

#[test]
fn every_field_of_a_holding_and_a_queued_redemption_moves_the_root() {
    let (mut h, lp) = opened(0x44, "1000000");
    h.advance(common::notes::DAY_MS);
    // The whole claim, so the redemption encodes `whole`.
    common::notes::redeem_whole(&mut h, &lp, "1000000");
    assert!(h.engine.notes().unwrap().queue().values().all(|queued| queued.whole));
    let original = serde_json::to_value(&h.engine).expect("the engine encodes");
    let root = h.engine.state_root();
    let mut checked = Vec::new();
    for part in ["holdings", "queue"] {
        let mut leaves = Vec::new();
        leaf_paths(&original["notes"][part], &mut vec!["notes".to_owned(), part.to_owned()], &mut leaves);
        for path in leaves {
            let mut changed = original.clone();
            let leaf = path.iter().fold(&mut changed, |at, key| &mut at[key.as_str()]);
            *leaf = match leaf.take() {
                Value::Bool(flag) => Value::Bool(!flag),
                Value::Number(n) => Value::from(n.as_u64().expect("a count or time") + 1),
                // A decimal gains a leading digit, which nine decimals leave room for; an account changes its last.
                Value::String(text) if text.starts_with("0x") => {
                    let last = if text.ends_with('0') { '1' } else { '0' };
                    Value::String(format!("{}{last}", &text[..text.len() - 1]))
                }
                Value::String(text) => Value::String(format!("1{text}")),
                other => panic!("{path:?} holds {other}"),
            };
            let mut engine: Engine = serde_json::from_value(changed).unwrap_or_else(|e| panic!("{path:?}: {e}"));
            engine.rebuild_resting();
            engine.restore_indexes();
            assert_ne!(engine.state_root(), root, "the root does not bind {path:?}");
            checked.push(path.join("/"));
        }
    }
    for field in ["claim", "accrued_to", "redeeming", "amount", "due", "whole"] {
        assert!(checked.iter().any(|path| path.ends_with(field)), "{field} unchecked: {checked:?}");
    }
}

/// The path of each scalar leaf under `value`, which `path` reaches.
fn leaf_paths(value: &Value, path: &mut Vec<String>, leaves: &mut Vec<Vec<String>>) {
    match value {
        Value::Object(fields) => fields.iter().for_each(|(key, field)| {
            path.push(key.clone());
            leaf_paths(field, path, leaves);
            path.pop();
        }),
        _ => leaves.push(path.clone()),
    }
}

#[test]
fn a_log_in_which_notes_are_held_is_refused_as_a_carry_source() {
    let (mut h, lp) = opened(0x45, "1000");
    h.engine.state_root();
    let refused = h.engine.carry_parts(ProtocolVersion::LATEST).expect_err("notes are held");
    assert!(refused.contains("senior notes"), "{refused}");
    // Once the holder has redeemed, the notes no longer stand in the way.
    common::notes::redeem(&mut h, &lp, "1000");
    h.advance(28 * 24 * 60 * 60 * 1000);
    h.cmd(Command::Tick);
    assert!(h.engine.notes().unwrap().holdings().is_empty());
    h.engine.state_root();
    let other = h.engine.carry_parts(ProtocolVersion::LATEST).expect_err("the harness is no carry source otherwise");
    assert!(!other.contains("senior notes"), "{other}");
}
