//! Builds the step's witnesses from captured commands (`capture/capture.rs`), each in up to three
//! variants, and runs each natively through the step (`zkreplay-step`) to check it gives the
//! captured post-state root.
//!
//! - `pruned`: the remaining state, every market, every pending and held deposit and every pending
//!   markout, with the accounts the command changed and the accounts it names. The state root does
//!   not show such a witness complete: it proves the transition of the entries given.
//! - `holders`: `pruned` with every account holding a position, an order or a binary contract in a
//!   market the command prices, or in every market for a tick. The set a root committing each
//!   market's holders would let a proof show complete.
//! - `full`: the whole state. The only witness today's root shows complete.
//!
//! `zkreplay-witness <capture dir> <out dir> [variant ...]` writes `<out>/<case>.<variant>.bin` and
//! appends a line per witness to `<out>/witnesses.jsonl`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Instant;

use engine_core::Engine;
use engine_core::command::{Command, Sequenced};
use serde_json::value::RawValue;
use serde_json::{Map, Value};
use zkreplay_step::trie::{Hash, Node};
use zkreplay_step::{NoTracker, Witness};

fn is_address(key: &str) -> bool {
    key.len() == 42 && key.starts_with("0x") && key[2..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// The top-level fields of the engine's encoding that map accounts to entries.
fn account_maps(state: &Map<String, Value>) -> Vec<String> {
    state
        .iter()
        .filter_map(|(field, value)| {
            let map = value.as_object()?;
            (!map.is_empty() && map.keys().all(|key| is_address(key))).then(|| field.clone())
        })
        .collect()
}

/// Every address the JSON value names, lower-cased.
fn addresses(value: &Value, into: &mut BTreeSet<String>) {
    match value {
        Value::String(text) if is_address(text) => {
            into.insert(text.to_lowercase());
        }
        Value::Array(items) => items.iter().for_each(|item| addresses(item, into)),
        Value::Object(map) => {
            for (key, item) in map {
                if is_address(key) {
                    into.insert(key.to_lowercase());
                }
                addresses(item, into);
            }
        }
        _ => {}
    }
}

/// The accounts whose entries differ between `pre` and the encoding `post`, whose entries are decoded
/// one at a time so a large book is never held twice.
fn changed_accounts(pre: &Map<String, Value>, post: &[u8], maps: &[String]) -> BTreeSet<String> {
    type Raw = BTreeMap<String, Box<RawValue>>;
    let post: Raw = serde_json::from_slice(post).expect("the post-state encodes as an object");
    let mut changed = BTreeSet::new();
    let empty = Map::new();
    for field in maps {
        let before = pre.get(field).and_then(Value::as_object).unwrap_or(&empty);
        let after: Raw = post.get(field).map_or_else(Raw::new, |raw| serde_json::from_str(raw.get()).expect("a map"));
        let decoded = |key: &str| after.get(key).map(|raw| serde_json::from_str::<Value>(raw.get()).expect("an entry"));
        for key in before.keys().chain(after.keys()) {
            if before.get(key) != decoded(key).as_ref() {
                changed.insert(key.to_lowercase());
            }
        }
    }
    changed
}

/// The accounts holding a position, an order or a binary contract in one of `markets`.
fn holders(state: &Map<String, Value>, markets: &BTreeSet<String>) -> BTreeSet<String> {
    let Some(accounts) = state.get("accounts").and_then(Value::as_object) else { return BTreeSet::new() };
    accounts
        .iter()
        .filter(|(_, account)| {
            let keyed = |field: &str| {
                account.get(field).and_then(Value::as_object).is_some_and(|map| map.keys().any(|m| markets.contains(m)))
            };
            let ordered = account.get("orders").and_then(Value::as_object).is_some_and(|orders| {
                orders.values().any(|order| order.get("market").is_some_and(|m| markets.contains(&m.to_string())))
            });
            keyed("positions") || keyed("binaries") || ordered
        })
        .map(|(address, _)| address.to_lowercase())
        .collect()
}

/// `state` with each account map, and the credited references, cut to `keep` (all with `None`), and
/// without each market's resting orders and binary holders, which no leaf holds and the step rebuilds
/// from the accounts (`Engine::rebuild_resting`).
fn prune(state: &Map<String, Value>, maps: &[String], keep: Option<&BTreeSet<String>>) -> Map<String, Value> {
    // Each account map is copied with only the accounts kept, so a large book is not copied whole.
    let kept = |field: &String, value: &Value| match (keep, value) {
        (Some(keep), Value::Object(map)) if maps.contains(field) => Value::Object(
            map.iter()
                .filter(|(key, _)| keep.contains(&key.to_lowercase()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ),
        _ => value.clone(),
    };
    let mut out: Map<String, Value> = state.iter().map(|(field, value)| (field.clone(), kept(field, value))).collect();
    if let Some(Value::Object(markets)) = out.get_mut("markets") {
        for market in markets.values_mut().filter_map(Value::as_object_mut) {
            for field in ["resting", "binary_holders"] {
                match market.get_mut(field) {
                    Some(Value::Object(index)) => index.clear(),
                    Some(Value::Array(index)) => index.clear(),
                    _ => {}
                }
            }
        }
    }
    let Some(keep) = keep else { return out };
    for field in ["credited_refs", "staking_refs"] {
        if let Some(Value::Array(refs)) = out.get_mut(field) {
            refs.retain(|r| r.as_str().is_some_and(|r| keep.iter().any(|a| r.to_lowercase().contains(a.as_str()))));
        }
    }
    out
}

fn sorted_keys(writes: &[(engine_core::eip712::B256, Option<engine_core::eip712::B256>)]) -> Vec<Hash> {
    writes.iter().map(|(key, _)| key.0).collect::<BTreeSet<_>>().into_iter().collect()
}

/// A decoded engine, its indexes restored as a snapshot start restores them.
fn decode(bytes: &[u8]) -> Engine {
    let mut engine: Engine = serde_json::from_slice(bytes).expect("an engine");
    engine.rebuild_resting();
    engine.restore_indexes();
    engine
}

fn hex32(text: &str) -> Hash {
    let mut out = [0; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).expect("hex");
    }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (captures, out) = (Path::new(&args[1]), Path::new(&args[2]));
    let variants: Vec<String> =
        if args.len() > 3 { args[3..].to_vec() } else { vec!["pruned".into(), "holders".into(), "full".into()] };
    std::fs::create_dir_all(out).expect("an output directory");
    let mut cases: Vec<_> = std::fs::read_dir(captures).expect("captures").flatten().map(|e| e.path()).collect();
    cases.sort();
    for dir in cases.into_iter().filter(|p| p.join("roots.json").exists()) {
        let case = dir.file_name().unwrap().to_string_lossy().to_string();
        if case.starts_with("pending-") {
            continue;
        }
        let began = Instant::now();
        let state_bytes = std::fs::read(dir.join("state.json")).expect("state");
        let command = std::fs::read(dir.join("command.json")).expect("command");
        let roots: Value =
            serde_json::from_slice(&std::fs::read(dir.join("roots.json")).expect("roots")).expect("json");
        let (pre_root, post_root) =
            (hex32(roots["pre_root"].as_str().unwrap()), hex32(roots["post_root"].as_str().unwrap()));
        let sequenced: Sequenced = serde_json::from_slice(&command).expect("a command");

        // The full tree, checked against the captured roots.
        let mut engine = decode(&state_bytes);
        let mut leaves: Vec<(Hash, Hash)> =
            engine.witness_every_leaf().into_iter().filter_map(|(k, v)| v.map(|v| (k.0, v.0))).collect();
        leaves.sort();
        let full = Node::build(&leaves);
        assert_eq!(full.hash(), pre_root, "{case}: the encoding's leaves give the captured parent root");
        let state_leaves = leaves.len();
        drop(leaves);
        engine.apply(&sequenced).expect("applies");
        let writes = engine.witness_changed_leaves();
        let mut after = full.part(&sorted_keys(&writes));
        for (key, value) in writes {
            after.write(&key.0, value.map(|v| v.0)).expect("the part holds every written path");
        }
        assert_eq!(after.hash(), post_root, "{case}: the full tree's writes give the captured post-state root");
        drop(after);

        let post = serde_json::to_vec(&engine).expect("encodes");
        drop(engine);
        let pre: Value = serde_json::from_slice(&state_bytes).expect("json");
        drop(state_bytes);
        let pre = pre.as_object().expect("an object");
        let maps = account_maps(pre);
        let mut named = changed_accounts(pre, &post, &maps);
        drop(post);
        addresses(&serde_json::from_slice::<Value>(&command).expect("json"), &mut named);
        let total_accounts = pre.get("accounts").and_then(Value::as_object).map_or(0, Map::len);

        for variant in &variants {
            let keep = match variant.as_str() {
                "pruned" => Some(named.clone()),
                "holders" => {
                    let markets: BTreeSet<String> = match &sequenced.cmd {
                        Command::Prices { market, .. } => [market.to_string()].into(),
                        Command::Tick => {
                            pre["markets"].as_object().map_or_else(BTreeSet::new, |m| m.keys().cloned().collect())
                        }
                        _ => continue,
                    };
                    Some(named.union(&holders(pre, &markets)).cloned().collect())
                }
                "full" => None,
                other => panic!("no variant {other}"),
            };
            let given = serde_json::to_vec(&prune(pre, &maps, keep.as_ref())).expect("encodes");
            // Paths to every leaf of the entries given and every leaf their command writes. A witness the
            // step refuses, or that gives another root, is recorded as such.
            let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut given_engine = decode(&given);
                let mut keys = sorted_keys(&given_engine.witness_every_leaf());
                given_engine.apply(&sequenced).expect("applies to the entries given");
                keys.extend(sorted_keys(&given_engine.witness_changed_leaves()));
                keys.sort();
                keys.dedup();
                drop(given_engine);
                let trie = full.part(&keys);
                let size = trie.size();
                let bytes = Witness { pre_root, command: command.clone(), engine: given.clone(), trie }.encode();
                let output = zkreplay_step::run(&bytes, &mut NoTracker);
                (bytes, size, output)
            }));
            let (bytes, (trie_leaves, trie_nodes, trie_hashes), result) = match built {
                Ok((bytes, size, output)) => {
                    let result = if output.post_root == post_root { "ok" } else { "another post-state root" };
                    (bytes, size, (result.to_string(), output.event_count))
                }
                Err(panic) => {
                    let why = panic
                        .downcast_ref::<String>()
                        .cloned()
                        .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()));
                    (
                        Vec::new(),
                        (0, 0, 0),
                        (format!("refused: {}", why.unwrap_or_default().lines().next().unwrap_or("")), 0),
                    )
                }
            };
            let ok = result.0 == "ok";
            if !bytes.is_empty() {
                std::fs::write(out.join(format!("{case}.{variant}.bin")), &bytes).expect("write");
            }
            let line = serde_json::json!({
                "case": case, "variant": variant, "ok": ok, "result": result.0,
                "accounts": keep.as_ref().map_or(total_accounts, BTreeSet::len), "total_accounts": total_accounts,
                "engine_bytes": given.len(), "witness_bytes": bytes.len(),
                "trie_leaves": trie_leaves, "trie_nodes": trie_nodes, "trie_hashes": trie_hashes,
                "state_leaves": state_leaves, "events": result.1,
            });
            println!("{line}");
            let mut log =
                std::fs::OpenOptions::new().create(true).append(true).open(out.join("witnesses.jsonl")).expect("log");
            std::io::Write::write_all(&mut log, format!("{line}\n").as_bytes()).expect("write");
        }
        eprintln!("{case}: {:.1}s", began.elapsed().as_secs_f64());
    }
}
