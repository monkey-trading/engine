//! Writing the inputs: where they go, and a unit's input built from a state and lists a caller chooses.

use std::collections::BTreeSet;
use std::path::PathBuf;

use engine_core::Engine;
use engine_core::command::{Command, Sequenced};
use engine_core::guest::{Binding, GuestInput, Statement, run};
use engine_core::machine::{CommandInput, Continuation};
use engine_core::types::Millis;
use engine_core::witness::{Builder, Listed, honest_lists};

use crate::common::Harness;
use crate::common::witness::copy;

/// The directory the inputs go to: `GUEST_BUDGET_DIR`, which must be set.
fn root() -> PathBuf {
    std::env::var_os("GUEST_BUDGET_DIR").map(PathBuf::from).expect("GUEST_BUDGET_DIR names where the inputs go")
}

/// The launch book's accounts: `GUEST_BUDGET_ACCOUNTS`, or 100,000.
pub fn accounts() -> usize {
    std::env::var("GUEST_BUDGET_ACCOUNTS").ok().map_or(100_000, |n| n.parse().expect("a count"))
}

/// `count` scaled to `GUEST_BUDGET_SCALE` per cent (100 by default), at least one.
pub fn scaled(count: usize) -> usize {
    let per_cent: usize = std::env::var("GUEST_BUDGET_SCALE").ok().map_or(100, |n| n.parse().expect("a per cent"));
    (count * per_cent / 100).max(1)
}

/// Writes `input` and its native `statement` to `<dir>/<name>.input` and `<name>.input.statement`, under the budget
/// directory.
pub fn save(dir: &str, name: &str, input: &[u8], statement: &[u8]) {
    let dir = root().join(dir);
    std::fs::create_dir_all(&dir).expect("the input's directory");
    let path = dir.join(format!("{name}.input"));
    std::fs::write(&path, input).expect("the input");
    std::fs::write(dir.join(format!("{name}.input.statement")), statement).expect("the statement");
    let weights = Statement::decode(statement).expect("the statement decodes").weights;
    println!("GUEST {} bytes={} list_weights={weights:?}", path.display(), input.len());
}

/// Writes the input of the first unit of a `Tick` on `h`'s engine, at its clock, whose lists are the unit's honest
/// list beside `extra`'s, as `<dir>/<name>.input`. The engine is left as it was.
pub fn tick_input(h: &mut Harness, dir: &str, name: &str, extra: [Vec<Listed>; 2]) {
    let ts = h.ts;
    let seq = h.engine.last_seq().map_or(0, |seq| seq + 1);
    let input = CommandInput::new(Sequenced { seq, ts, cmd: Command::Tick }, None);
    let (bytes, statement) = first_unit(&mut h.engine, &input, ts, extra);
    save(dir, name, &bytes, &statement.encode());
}

/// The input of `input`'s first unit from `whole`'s state, whose root its tree holds, and the statement the guest makes
/// of it, natively. The lists are what the unit reads, with `extra`'s members added, each closed over its family.
/// Panics if the step refuses the witness or the guest the input, which no honest side's would.
fn first_unit(whole: &mut Engine, input: &CommandInput, ts: Millis, extra: [Vec<Listed>; 2]) -> (Vec<u8>, Statement) {
    whole.state_root();
    let mut lead = copy(whole);
    let seq = input.sequenced().seq;
    let init = || Continuation::init(seq, ts, input.commitment(), true);
    let (_, report) = lead.step(init(), input).unwrap_or_else(|e| panic!("seq {seq}: {e}"));
    let (honest, keep) = honest_lists(whole, ts, &report.reads);
    let [first, second] = extra;
    let first: BTreeSet<Listed> = honest.into_iter().chain(first).collect();
    let lists = [first.into_iter().collect(), second];
    let (witness, _) = Builder::new(whole)
        .prove(&init(), input, lists, keep)
        .unwrap_or_else(|e| panic!("seq {seq}: the witness: {e}"));
    let encoded = witness.encode();
    // The witness's encoding holds its header, the engine's state and its markets, each after its length as a
    // little-endian `u64`. The part of the tree comes after them and runs to the end.
    let length = |at: usize| u64::from_le_bytes(encoded[at..at + 8].try_into().expect("a length")) as usize;
    let header = length(0);
    let (engine, markets) = (length(8 + header), length(16 + header + length(8 + header)));
    println!(
        "GUEST witness state_bytes={engine} markets_bytes={markets} part_bytes={} lodged_left={}",
        encoded.len() - 24 - header - engine - markets,
        witness.lodged_left().len()
    );
    let bytes = GuestInput::new(Binding::default(), &witness, input).encode();
    let statement = run(&bytes).unwrap_or_else(|e| panic!("seq {seq}: the guest refuses its input: {e}"));
    (bytes, statement)
}
