//! The replay dispute guest's per-step budget (#1878): the inputs whose cost in cycles, and so in proving time and
//! memory, bounds what any micro-step of any command can ask of the guest. `scripts/guest-budget.sh` writes them with
//! these tests, then executes and proves each on the SEV-SNP host.
//!
//! - `fixed/`: the worst fixed part. Every witness carries every committed market's market and markout-spread leaves
//!   and the remaining-state leaf, so a state with the most markets listed at every size cap, a pending listing notice
//!   and binary strikes up to the engine's cap prices the part of a step that no unit can avoid. The input is a
//!   `Tick`'s first unit, which reads next to nothing else.
//! - `families/`: the same state with two genuine families, each an owner and its sub-accounts, every account holding
//!   positions in every market and bets, its volume tier's order slots taken by levels on up to half and resting orders
//!   on the rest, and a unit whose two lists name one family each, on top of the fixed part. The guest does not bound
//!   a posted list's length, so the dispute game's bound on it sets the worst pair of lists, which this input stands
//!   for until it is set.
//! - `active/<case>/`: the first unit and the unit that reads the most entries of each kind, of an order, a crash that
//!   closes an account out and a rollover, on the same state, for an account that holds a position in every market.
//! - `kinds/<case>/`: the first unit of each kind of micro-step, and the unit of each kind that reads the most entries,
//!   of commands that reach the costly phases, on the launch book of `GUEST_BUDGET_ACCOUNTS` accounts (100,000 by
//!   default).
//!
//! `GUEST_BUDGET_DIR` names the directory the inputs go to, each beside its `.statement`; `GUEST_BUDGET_SCALE` (per
//! cent, 100 by default) shrinks the fixed part and the families, for a check on a small machine. Run in release:
//! `GUEST_BUDGET_DIR=<dir> cargo test --release -p engine-core --test guest_budget -- --ignored --nocapture`.

mod common;

#[path = "guest_budget/active.rs"]
mod active;
#[path = "guest_budget/families.rs"]
mod families;
#[path = "guest_budget/kinds.rs"]
mod kinds;
#[path = "guest_budget/state.rs"]
mod state;
#[path = "guest_budget/write.rs"]
mod write;

/// The fixed part's input, then the same state's two families', a family a list, on top of the state.
#[test]
#[ignore = "writes the guest's budget inputs: run through scripts/guest-budget.sh"]
fn the_worst_fixed_part_and_a_pair_of_families() {
    let mut state = state::build();
    write::tick_input(&mut state.h, "fixed", "tick", Default::default());
    let [first, second] = families::add(&mut state);
    write::tick_input(&mut state.h, "families", "tick", [first.list(), second.list()]);
    active::write_all(&mut state, &first);
}

/// The first unit and the unit that reads the most entries of each kind of micro-step of the commands that reach the
/// costly phases, on the launch book.
#[test]
#[ignore = "writes the guest's budget inputs: run through scripts/guest-budget.sh"]
fn the_first_and_the_most_reading_unit_of_each_kind_on_the_launch_book() {
    kinds::write_all(write::accounts());
}
