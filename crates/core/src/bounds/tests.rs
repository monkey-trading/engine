//! Every collection and string in the engine's state and in every command has a stated bound, and with every bound
//! full the remaining-state leaf and one market's leaves are bounded. The walk reads each type's JSON shape, as
//! `schemars` derives it from the same `serde` attributes the encoding follows, so a field added with no bound fails
//! here.

use crate::Engine;
use crate::bounds::table::table;
use crate::bounds::walk::Walk;
use crate::bounds::{MAX_COMMAND_BYTES, check_command_bytes, encoded_len};
use crate::command::Sequenced;
use crate::command::{AdminCommand, Command};
use crate::merkle::market_rest_schema;
use crate::merkle::state::globals_schema;
use crate::toxicity::MarkoutSpread;

#[test]
fn every_collection_and_string_has_a_bound() {
    let table = table();
    let mut walk = Walk::default();
    for (path, name, schema) in roots() {
        walk.root(path, name, schema.as_value(), &table);
    }
    let unused: Vec<_> = table.keys().filter(|key| !walk.used.contains(*key)).collect();
    assert!(walk.gaps.is_empty(), "{} collections or strings with no bound:\n{}", walk.gaps.len(), lines(&walk.gaps));
    assert!(unused.is_empty(), "table entries no type uses: {unused:?}");
}

#[test]
fn the_remaining_state_and_a_market_take_bounded_bytes() {
    let table = table();
    let mut walk = Walk::default();
    let globals = walk.root("globals", "Globals", globals_schema().as_value(), &table);
    let rest = walk.root("market", "MarketRest", market_rest_schema().as_value(), &table);
    let spread = walk.root("markout_spread", "MarkoutSpread", schemars::schema_for!(MarkoutSpread).as_value(), &table);
    // The market leaf's ABI part: nine words.
    let market = rest + spread + 9 * 32;
    println!("remaining-state leaf: at most {globals} bytes; one market's leaves: at most {market} bytes");
    let mut largest: Vec<_> = walk.fields.iter().filter(|(path, _)| path.matches('/').count() == 1).collect();
    largest.sort_by_key(|(_, bytes)| std::cmp::Reverse(**bytes));
    for (path, bytes) in largest.iter().take(12) {
        println!("  {path}: at most {bytes} bytes");
    }
    for (path, reason) in &walk.open {
        println!("no cap yet, counted as empty: {path}: {reason}");
    }
    assert!(walk.gaps.is_empty(), "{}", lines(&walk.gaps));
}

#[test]
fn a_command_past_the_size_cap_at_its_widest_seq_and_time_is_refused() {
    let notice = |len: usize| Command::Admin(AdminCommand::SetNotice { text: "x".repeat(len) });
    assert_eq!(encoded_len(&notice(3)), serde_json::to_vec(&notice(3)).unwrap().len());
    let wrapped = encoded_len(&Sequenced { seq: u64::MAX, ts: i64::MIN, cmd: notice(0) });
    let fits = MAX_COMMAND_BYTES - wrapped;
    assert_eq!(check_command_bytes(&notice(fits)), Ok(()));
    let reason = format!("the command takes {} bytes encoded, over {MAX_COMMAND_BYTES}", MAX_COMMAND_BYTES + 1);
    assert_eq!(check_command_bytes(&notice(fits + 1)), Err(reason));
}

// ── Helpers ──

/// The encodings the walk reads: every leaf's state, the leaves of the remaining state and of a market, and every
/// command.
fn roots() -> Vec<(&'static str, &'static str, schemars::Schema)> {
    vec![
        ("engine", "Engine", schemars::schema_for!(Engine)),
        ("globals", "Globals", globals_schema()),
        ("market", "MarketRest", market_rest_schema()),
        ("markout_spread", "MarkoutSpread", schemars::schema_for!(MarkoutSpread)),
        ("command", "Sequenced", schemars::schema_for!(Sequenced)),
    ]
}

/// One line each.
fn lines(set: &std::collections::BTreeSet<String>) -> String {
    set.iter().map(String::as_str).collect::<Vec<_>>().join("\n")
}
