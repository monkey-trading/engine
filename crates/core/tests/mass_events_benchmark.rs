//! The commands that act on every holder of a market, or on every account, at once, on a launch-scale book (#907): 100k
//! accounts at `ProtocolVersion::LATEST` on the production genesis's 34 markets (`common::launch_book`, dealt out by
//! `Mix::proposal`), or for a binary expiry's settlement 100k accounts with 360k holdings of its strikes between them,
//! each case on a book of its own, since a mass event changes the book it runs on. Each prints its time and what it
//! emitted as `MASS <case> us=<microseconds> events=<n> ...`, then its standing against #904's 500 ms bar as `LAUNCH
//! bar <case> ...`; a case over the bar prints `OVER`. CI holds each to a guard well above the bar, but for
//! `mass_binary_settlement`, which the engine splits across commands and CI holds to the bar itself, scaled to the
//! runner and run once more when it breaks it (`common::rerun`), except an activation and the first price after a
//! relisting, which the owner accepted above it (#904) and which are only reported. The `_units` cases run the staking
//! epoch close, the notes' accrual, a `SetParams`' toxicity history clamp, the first binary settlement `Tick`, and over
//! 100,000 receipts a finalised frontier's advance and a credit past a gap (`mass_frontier_advance_units` and
//! `mass_credit_units`) unit by unit, as a replay dispute dissects them, holding each unit of their walks to every
//! listed market and `UNIT_READS` entries of reads. `mass_crash_triggered_units` runs a crash that fills every
//! account's resting orders, unit by unit, on four books of up to `MASS_ACCOUNTS` accounts. It holds the average time
//! of a unit of the crash's prices phase steady across the four books. `mass_reopening_units` does the same for a
//! market's reopening from its pre-open window, on four books of up to half `MASS_ACCOUNTS` accounts.
//!
//! Many cases apply their command through `support::bounded_apply`, which first counts the command's units on a copy
//! of the engine. The count is checked against the bound from which the live path decides whether to count a command
//! (`Engine::trace_bound`), taken at the command's own input size. A case whose count exceeds the bound fails.
//!
//! Two tests that are not ignored run the mass events on a small book.
//! `every_mass_event_reads_only_as_its_kinds_classes_allow`, on 400 accounts, checks that every read's mode is one the
//! classes of its kind of leaf allow. `every_unit_of_every_mass_event_proves_from_its_witness`, on 100 accounts, runs
//! every unit from its witness (`common::reads::prove_units`) and checks that it reaches the whole engine's claim.
//!
//! Run in a quiet CPU window:
//! `cargo test -p engine-core --test mass_events_benchmark --locked -- --ignored --nocapture --test-threads=1 mass_`
//! (`MASS_ACCOUNTS` runs a smaller book, `MASS_ORDERS` fewer resting orders in the tier-limit re-key books,
//! `MASS_BINARY_HOLDINGS` other holdings in the binary settlement, `MASS_RECEIPTS` other receipts above the frontier).

mod common;
#[allow(dead_code)]
#[path = "launch_book_benchmark/report.rs"]
mod report;
#[allow(dead_code)]
#[path = "staking/support.rs"]
mod staking;
#[path = "mass_events_benchmark/support.rs"]
mod support;

#[path = "mass_events_benchmark/binaries.rs"]
mod binaries;
#[path = "mass_events_benchmark/closeouts.rs"]
mod closeouts;
#[path = "mass_events_benchmark/closes.rs"]
mod closes;
#[path = "mass_events_benchmark/corporate.rs"]
mod corporate;
#[path = "mass_events_benchmark/custody.rs"]
mod custody;
#[path = "mass_events_benchmark/fills.rs"]
mod fills;
#[path = "mass_events_benchmark/migrations.rs"]
mod migrations;
#[path = "mass_events_benchmark/protocol.rs"]
mod protocol;
#[path = "mass_events_benchmark/reopening.rs"]
mod reopening;
#[path = "mass_events_benchmark/triggered.rs"]
mod triggered;

/// Every mass event, on a small book, reads the state only in the ways the classes of the kinds of leaf it reads
/// allow (`engine_core::witness::classes`), as the reference logs' commands do (`read_classes`).
#[test]
fn every_mass_event_reads_only_as_its_kinds_classes_allow() {
    support::small_book(400);
    common::reads::classify_reads();
    closes::mass_emission_period_close_measured();
    closes::mass_staking_epoch_close_measured();
    closes::accrual_after("note_epoch_accrual", 1);
    closeouts::mass_crash_measured();
    closeouts::mass_weekend_gap_start_measured();
    closeouts::mass_stress_level_change_measured();
    fills::crash_fills_measured();
    reopening::mass_reopening_measured();
    corporate::mass_split_two_for_one_measured();
    corporate::mass_cash_dividend_measured();
    binaries::mass_binary_settlement_measured();
    protocol::mass_activation();
    protocol::mass_rekey_launch_book_measured();
    let unclassed = common::reads::unclassed_reads();
    assert!(unclassed.is_empty(), "reads no class allows:\n{}", unclassed.join("\n"));
}

/// Every unit of every mass event's measured commands, on a small book, reaches from its witness the claim the whole
/// engine reaches, so no read of an index rebuilt from the accounts decides a step outside the accounts its witness
/// names (`engine_core::witness`).
#[test]
fn every_unit_of_every_mass_event_proves_from_its_witness() {
    support::small_book(100);
    common::reads::prove_units();
    closes::mass_emission_period_close_measured();
    closes::mass_staking_epoch_close_measured();
    closes::accrual_after("note_epoch_accrual", 1);
    closeouts::mass_crash_measured();
    closeouts::mass_weekend_gap_start_measured();
    closeouts::mass_stress_level_change_measured();
    fills::crash_fills_measured();
    reopening::mass_reopening_measured();
    corporate::mass_split_two_for_one_measured();
    corporate::mass_cash_dividend_measured();
    binaries::mass_binary_settlement_measured();
    protocol::mass_activation();
    protocol::mass_rekey_launch_book_measured();
    let proved = common::reads::proved_units();
    assert!(proved.sparse > 0, "units ran from their witnesses: {proved:?}");
    println!("{proved:?}");
}
