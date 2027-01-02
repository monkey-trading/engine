//! Every collection and string in the engine's state and in every command has a stated bound, and with every bound
//! full the remaining-state leaf and one market's leaves are bounded. The walk reads each type's JSON shape, as
//! `schemars` derives it from the same `serde` attributes the encoding follows, so a field added with no bound fails
//! here.
//!
//! The walk covers the engine's state, the remaining-state leaf, a market's leaves and every sequenced command. The
//! size test prints the most bytes that the remaining-state leaf and one market's leaves take with every bound full. It
//! also prints these figures:
//!
//! - the twelve largest fields of those leaves;
//! - the most that each part with a leaf of its own takes;
//! - the most that one market's bounds leaf takes.
//!
//! The size test fails when the remaining-state leaf could take more than
//! `MAX_GLOBALS_BYTES`. A third test checks `check_command_bytes` at the widest seq and time. A command that encodes
//! to exactly `MAX_COMMAND_BYTES` passes, and one a byte longer is rejected.
//!
//! These tests build only with the `bounds` feature, which this crate's own tests turn on and nothing else sets.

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
    // Each of the largest parts is a leaf of its own, which a witness gives only to a step that reads it.
    walk.root("engine", "Engine", schemars::schema_for!(Engine).as_value(), &table);
    for path in LODGED {
        let bytes = walk.leaves.get(path).or_else(|| walk.fields.get(path)).expect("a part the walk sizes");
        println!("  {path}: one leaf at most {bytes} bytes");
    }
    // A witness that gives a market's bounds gives the market's bounds leaf whole (`merkle::relaid`). The leaf's field
    // names take 47 bytes. The market's pending listing notice has a leaf of its own, and the bounds leaf holds JSON
    // `null` in its place, which takes 4 bytes.
    let bounds = 47 + 4 + MARKET_BOUNDS.iter().map(|path| walk.leaves[*path]).sum::<u64>();
    println!("one market's bounds leaf: at most {bounds} bytes");
    assert!(walk.gaps.is_empty(), "{}", lines(&walk.gaps));
    assert!(globals <= MAX_GLOBALS_BYTES, "the remaining-state leaf takes up to {globals} bytes");
}

/// The paths of the two parts of a market's bounds leaf that are not its pending listing notice.
const MARKET_BOUNDS: [&str; 2] = ["engine/operator_bounds/launch_bands", "engine/operator_bounds/proposed_listings"];

/// The most bytes that the remaining-state leaf may take with every cap reached, which is 256 KiB. Every micro-step's
/// witness gives this leaf. At the guest's 106 cycles a byte for the fixed part of a step, 256 KiB costs about 28
/// million of the 250 million cycles that a step may take. The limit holds once the activation of `V123` has moved
/// every part into its own leaf. Until then, the leaf also holds each part that is still to move.
const MAX_GLOBALS_BYTES: u64 = 256 * 1024;

/// The paths of the parts with leaves of their own (`merkle::Lodging`). Each of the first seven paths is one leaf. Each
/// of the last five is one leaf for each underlying, benchmark or market.
const LODGED: [&str; 12] = [
    "engine/params/binaries",
    "engine/params/portfolio_grid",
    "engine/operator_bounds/notice",
    "engine/operator_bounds/launch_grid",
    "engine/pending_ceiling/listing",
    "engine/governance/restrictions",
    "engine/governance/market_baselines",
    "engine/options",
    "engine/binaries/windows",
    "engine/binaries/levels",
    "engine/benchmark_history",
    "engine/operator_bounds/markups",
];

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
