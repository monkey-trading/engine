//! The replay dispute guest's per-step budget (#1878): the inputs whose cost in cycles, and so in proving time and
//! memory, bounds what any micro-step of any command can ask of the guest. `scripts/guest-budget.sh` writes them with
//! these tests, then executes and proves each on the SEV-SNP host.
//!
//! - `fixed/`: the worst fixed part, which no unit can avoid. Every witness carries the remaining-state leaf, which
//!   names every market. It also carries the exit-terms leaf, the notes' market leaf and a path to the bounds leaf of
//!   each market that it leaves out, with the part of the tree that proves them. The state therefore lists the most
//!   markets at every size cap, and binary strikes up to the engine's cap. The input is a `Tick`'s first unit, which
//!   reads next to nothing else. Each part of the remaining state that has a leaf of its own in protocol version `V123`
//!   and later is filled to its caps (`filled`).
//! - `families/`: the same state with two genuine families, each an owner and its sub-accounts, every account holding
//!   positions in every market and bets, its volume tier's order slots taken by levels on up to half and resting orders
//!   on the rest, and a unit whose two lists name one family each, on top of the fixed part. The guest does not bound
//!   a posted list's length, so the dispute game's bound on it sets the worst pair of lists, which this input stands
//!   for until it is set.
//! - `scales/`: the fixed part with the parts filled to a quarter, a half, all and twice their caps. Each is written
//!   under the latest version and under `V122`, in which the remaining-state leaf holds the parts. It also holds the
//!   units of a `Tick` on the state with the parts at their caps, in which every restriction lapses (`units/`) or one
//!   does (`units-one/`). It also holds the units of the same `Tick` under `V126`, in which each market's bounds leaf
//!   holds its pending listing notice (`units-v126/`). It holds them under the latest version on the same state with no
//!   pending listing notice too (`units-without-notices/`). It also holds the units of three commands that read a
//!   market's bounds but not its pending listing notice, under the latest version and under `V126` (`bounds-*/`). The
//!   script runs these inputs for their cycles and proves none of them.
//! - `active/<case>/`: the first unit and the unit that reads the most entries of each kind, of an order, a crash that
//!   closes an account out and a rollover, for an account that holds a position in every market. They run on the state
//!   before the fill, since their units read the parts and the fill writes values that no command sets.
//! - `kinds/<case>/`: the first unit of each kind of micro-step, and the unit of each kind that reads the most entries,
//!   of commands that reach the costly phases, on the launch book of `GUEST_BUDGET_ACCOUNTS` accounts (100,000 by
//!   default).
//!
//! `GUEST_BUDGET_DIR` names the directory the inputs go to, each beside its `.statement`; `GUEST_BUDGET_SCALE` (per
//! cent, 100 by default) shrinks the fixed part and the families, for a check on a small machine. Run in release:
//! `GUEST_BUDGET_DIR=<dir> cargo test --release -p engine-core --test guest_budget -- --ignored --nocapture`.

mod common;

use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::event::Event;
use engine_core::listing_bounds::ListingNotice;
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::protocol::ProtocolVersion;

#[path = "guest_budget/active.rs"]
mod active;
#[path = "guest_budget/families.rs"]
mod families;
#[path = "guest_budget/filled.rs"]
mod filled;
#[path = "guest_budget/kinds.rs"]
mod kinds;
#[path = "guest_budget/state.rs"]
mod state;
#[path = "guest_budget/write.rs"]
mod write;

/// Writes the fixed part's input and the same state's input with two families, one family a list. Both states hold
/// every part that has a leaf of its own filled to its caps. It then writes the fixed part at each multiple of the caps'
/// entries, and the active units on the state before the fill.
#[test]
#[ignore = "writes the guest's budget inputs: run through scripts/guest-budget.sh"]
fn the_worst_fixed_part_and_a_pair_of_families() {
    let mut state = state::build();
    let [first, second] = families::add(&mut state);
    let built = common::witness::copy(&state.h.engine);
    state.h.engine = filled::filled(&built, 100, ProtocolVersion::LATEST);
    write::tick_input(&mut state.h, "fixed", "tick", Default::default());
    write::tick_input(&mut state.h, "families", "tick", [first.list(), second.list()]);
    for per_cent in [25, 50, 100, 200] {
        for version in [ProtocolVersion::LATEST, ProtocolVersion::V122] {
            state.h.engine = filled::filled(&built, per_cent, version);
            let name = format!("{}-{per_cent}", format!("{version:?}").to_lowercase());
            write::tick_input(&mut state.h, "scales", &name, Default::default());
        }
    }
    state.h.engine = built;
    active::write_all(&mut state, &first);
}

/// Writes the units of a `Tick` on the state with each part filled to its caps. It writes the first unit of each kind
/// of work, and the unit of each kind that reads the most entries. In `units/`, every restriction the fill holds lapses
/// at the `Tick`, and the timeline unit writes back each restricted market's values. In `units-one/`, one restriction
/// lapses and the timeline unit compares every other restricted market with its restriction. In both, the timeline unit
/// also stresses every market again. The unit of the `StressEnd` phase does no work of its own on a `Tick`. Its cycles
/// therefore approximate the fixed part of a step, the cost that every unit pays. The fixed part varies a little from
/// unit to unit. The unit of the `StressBegin` phase changes no market. It computes the house's NAV and records the
/// house's result at that NAV. That work costs little compared with the fixed part.
///
/// It also writes the units of the same `Tick` under `V126`, in which each market's bounds leaf holds its pending
/// listing notice, in `units-v126/`. It writes them under the latest version on the same state with no pending listing
/// notice in `units-without-notices/`. A comparison of the three sets shows what the pending listing notices cost the
/// units of a `Tick`.
#[test]
#[ignore = "writes the guest's budget inputs: run through scripts/guest-budget.sh"]
fn the_units_of_a_tick_on_the_filled_state() {
    let state = state::build();
    let built = common::witness::copy(&state.h.engine);
    let engine = filled::filled(&built, 100, ProtocolVersion::LATEST);
    kinds::units("scales/units-one", filled::lapsing_one(&engine), state.h.ts, Command::Tick);
    kinds::units("scales/units", engine, state.h.ts, Command::Tick);
    let before = filled::filled(&built, 100, ProtocolVersion::V126);
    kinds::units("scales/units-v126", before, state.h.ts, Command::Tick);
    let bare = state::build_with(false);
    let engine = filled::filled(&bare.h.engine, 100, ProtocolVersion::LATEST);
    kinds::units("scales/units-without-notices", engine, bare.h.ts, Command::Tick);
}

/// The first unit and the unit that reads the most entries of each kind of micro-step of the commands that reach the
/// costly phases, on the launch book.
#[test]
#[ignore = "writes the guest's budget inputs: run through scripts/guest-budget.sh"]
fn the_first_and_the_most_reading_unit_of_each_kind_on_the_launch_book() {
    kinds::write_all(write::accounts());
}

/// Writes the units of three commands that read a market's bounds but not its pending listing notice. The state has
/// each part filled to its caps. The units are written under the latest version and under `V126`, in which each
/// market's bounds leaf holds its pending listing notice. The commands are these:
///
/// - a parameter notice with a volume tier table, which checks every listed market's spread bands against its launch
///   bands (`bounds-params-<version>/`);
/// - a listing notice that replaces a pending one (`bounds-listing-<version>/`);
/// - a close-spread ceiling adoption for a listed market, which checks the market's launch close charge
///   (`bounds-ceiling-<version>/`).
///
/// Each command applies. The test writes the first unit of each kind of work and the unit of each kind that reads the
/// most entries. The unit of the `Dispatch` phase runs each command's check.
#[test]
#[ignore = "writes the guest's budget inputs: run through scripts/guest-budget.sh"]
fn the_units_that_read_bounds_without_their_notice() {
    let state = state::build();
    let built = common::witness::copy(&state.h.engine);
    let ts = state.h.ts;
    let effective_at = ts + NOTICE_MS;
    // The commands act on a market that is open at the state's time, `state.h.ts`, and has a pending listing notice.
    let market = *state
        .open
        .iter()
        .rev()
        .find(|id| (*built.operator_bounds().markups).contains_key(*id))
        .expect("a market with a notice");
    for version in [ProtocolVersion::LATEST, ProtocolVersion::V126] {
        let name = format!("{version:?}").to_lowercase();
        let engine = filled::filled(&built, 100, version);
        let tiers = engine.params().expect("parameters").volume_tiers.clone();
        let notice = ParamsNotice { volume_tiers: Some(tiers), effective_at, ..Default::default() };
        let pending: ListingNotice = (**(*engine.operator_bounds().markups).get(&market).expect("a notice")).clone();
        let listing = AdminCommand::AnnounceListing { market, notice: ListingNotice { effective_at, ..pending } };
        let ceilings = engine.close_spread_ceilings().expect("the close-spread ceiling registry");
        let max_close_spread_bps = ceilings.get(&market).expect("the market's ceiling") - 1;
        let adoption =
            AdminCommand::AdoptCloseSpreadCeiling { market, max_close_spread_bps, effective_at, listing: None };
        for (case, command) in
            [("params", AdminCommand::AnnounceParams(notice)), ("listing", listing), ("ceiling", adoption)]
        {
            let operator = common::Client { expires_at: ts + 60_000, ..common::Client::operator() };
            let signed = operator.admin_for(&engine, engine.next_request_nonce(operator.account), command);
            let seq = engine.last_seq().map_or(0, |seq| seq + 1);
            let mut run = common::witness::copy(&engine);
            let events = run.apply(&Sequenced { seq, ts, cmd: signed.clone() }).expect("the command applies");
            assert!(events.contains(&Event::AdminApplied), "{case} under {version:?}: {events:?}");
            kinds::units(&format!("scales/bounds-{case}-{name}"), common::witness::copy(&engine), ts, signed);
        }
    }
}
