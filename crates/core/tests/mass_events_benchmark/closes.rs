//! The MONKEY period close, with every account having lost in the period, the staking epoch close at
//! 10k stakers, and the senior notes' accrual at an epoch's end with 100k holders, each at the latest rules.

use alloy_primitives::B256;
use engine_core::Fixed;
use engine_core::command::Command;
use engine_core::event::Event;
use engine_core::machine::Phase;
use engine_core::notes::MAX_NOTE_EPOCHS_PER_COMMAND;

use crate::common::launch_book::{Book, Mix, NamedCounts, Origin, build};
use crate::common::micro::copy;
use crate::support::{accounts, bounded_apply, count, finish, held, report, small_book, stepped_reads, unit_reads};

const NAMED: NamedCounts = NamedCounts { adders: 1, openers: 0, closeouts: 0 };
const STAKERS: usize = 10_000;
/// Both closes come well after the book's own clock, which its assembly moves a few minutes on.
const START_AFTER_MS: i64 = 15 * 60_000;
/// Emission periods are ten minutes, so an epoch of 25 never ends with one.
const EPOCH_MS: i64 = 25 * 60_000;
/// The longest continuation a unit of the MONKEY period close resumes from, however many accounts it weighs: the
/// close's accumulator holds a hash for each bit of the count, at most 32.
const CLOSE_CONTINUATION_BYTES: usize = 8 * 1024;

/// The close of emission period 0, where every account lost and each of its tiers' boost is read.
#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn mass_emission_period_close() {
    held("mass_emission_period_close", mass_emission_period_close_measured);
}

pub(crate) fn mass_emission_period_close_measured() {
    emission_period_close(false);
}

/// The same close unit by unit, each unit reading no more than every listed market and `UNIT_READS` entries and
/// resuming from a continuation no longer than `CLOSE_CONTINUATION_BYTES`.
#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn mass_emission_period_close_units() {
    emission_period_close(true);
}

/// The close unit by unit on a small book, its continuation held to the size it keeps at 100k accounts.
#[test]
fn the_period_close_keeps_its_weights_out_of_the_continuation() {
    small_book(400);
    emission_period_close(true);
}

/// The close of emission period 0: timed, or with `units` run unit by unit to the events it emits whole.
fn emission_period_close(units: bool) {
    let mix = Mix {
        origin: Some(Origin { start_after: START_AFTER_MS, epoch_ms: 24 * 3_600_000 }),
        period_losses: true,
        ..Mix::proposal(accounts())
    };
    let mut book = build(&mix, NAMED);
    let end = book.h.engine.emissions().expect("emissions are initialised").schedule.period_end(0);
    assert_eq!(book.h.engine.period_results().len(), accounts() - book.named_total(), "every account lost");
    book.h.advance_to(end - 1);
    book.apply(Command::Tick);
    book.h.advance_to(end);
    if units {
        let name = "mass_emission_period_close";
        let stepped = stepped_reads(name, copy(&book.h.engine), (end, Command::Tick), Phase::EmissionAllocate);
        assert_eq!(stepped.units_in(Phase::EmissionAllocate), accounts() - book.named_total());
        for phase in [Phase::EmissionWeigh, Phase::EmissionAllocate, Phase::EmissionClose] {
            let largest = stepped.largest_continuation_in[&phase];
            println!("CONTINUATION {name} {phase:?}={largest}");
            assert!(largest <= CLOSE_CONTINUATION_BYTES, "a unit of {phase:?} resumed from {largest} bytes");
        }
        assert_eq!(stepped.events, book.apply(Command::Tick), "its units release the events the whole command emits");
        return;
    }
    let (events, us) = bounded_apply(&mut book, Command::Tick);
    let allocated = count(&events, |e| matches!(e, Event::EmissionAllocated { .. }));
    assert_eq!(allocated, accounts() - book.named_total(), "every account that lost is allocated");
    assert!(book.h.engine.period_results().is_empty());
    report("mass_emission_period_close", us, &events, &format!("accounts={}", accounts()));
    finish();
}

/// The close of staking epoch 0 with `STAKERS` stakers: the walk of every account's equity for the
/// excess, then each staker's distribution.
#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn mass_staking_epoch_close() {
    held("mass_staking_epoch_close", mass_staking_epoch_close_measured);
}

pub(crate) fn mass_staking_epoch_close_measured() {
    staking_epoch_close(false);
}

/// The same close unit by unit, each unit reading no more than every listed market and `UNIT_READS` entries.
#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn mass_staking_epoch_close_units() {
    staking_epoch_close(true);
}

/// The close of staking epoch 0: timed, or with `units` run unit by unit to the events it emits whole.
fn staking_epoch_close(units: bool) {
    let stakers = STAKERS.min(accounts() / 10);
    let mix = Mix {
        origin: Some(Origin { start_after: START_AFTER_MS, epoch_ms: EPOCH_MS }),
        stakers,
        house_capital: 200_000_000,
        ..Mix::proposal(accounts())
    };
    let mut book = build(&mix, NAMED);
    assert_eq!(book.h.engine.staked_balances().len(), stakers);
    let excess = book.h.engine.distributable_excess().expect("staking is initialised");
    let engine = &book.h.engine;
    assert!(
        excess.is_positive(),
        "the house holds more than the floor: excess {excess} cash {} nav {}",
        engine.house_cash(),
        engine.house_nav()
    );
    let end = book.h.engine.staking().expect("staking is initialised").config.epoch_end(0);
    // Periods end every ten minutes, the epoch between two of them, and the first command after each
    // finalises it. From `V75` an epoch also waits for the staking mirror's finalised frontier to pass its
    // end, which the node's watcher reports, and from `V121` stamps no earlier than the end's block time.
    book.h.advance_to(end - 1);
    book.apply(Command::Tick);
    book.h.advance_to(end);
    let frontier = Command::StakingProgress {
        block: 1,
        block_hash: B256::repeat_byte(1),
        block_time: Some(end),
        named_turn: None,
    };
    let events = book.apply(frontier);
    assert!(events.is_empty(), "{events:?}");
    if units {
        let name = "mass_staking_epoch_close";
        let stepped = unit_reads(name, copy(&book.h.engine), (end, Command::Tick), Phase::StakingClose);
        assert_eq!(stepped, book.apply(Command::Tick), "its units release the events the whole command emits");
        return;
    }
    let (events, us) = bounded_apply(&mut book, Command::Tick);
    let paid = count(&events, |e| matches!(e, Event::DistributionAllocated { .. }));
    assert!(events.iter().any(|e| matches!(e, Event::DistributionEpochClosed { .. })), "{}", events.len());
    assert_eq!(paid, stakers, "the close distributes to every staker");
    report("mass_staking_epoch_close", us, &events, &format!("stakers={stakers} paid={paid} excess={excess}"));
    finish();
}

/// The first command at or after a staking epoch's end, which accrues the coupon to every holding before it acts, on a
/// book where every account holds senior notes: one epoch, and a node's gap of ten, which a command accrues at most
/// four of and defers (`MAX_NOTE_EPOCHS_PER_COMMAND`). Each prints its slowest command, the one a price waits behind.
#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn mass_note_epoch_accrual() {
    held("mass_note_epoch_accrual", || {
        accrual_after("mass_note_epoch_accrual", 1);
        accrual_after("mass_note_epoch_accrual_after_a_gap", GAP_EPOCHS);
        finish();
    });
}

/// The accrual at one epoch's end unit by unit, each unit reading no more than every listed market and `UNIT_READS`
/// entries.
#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn mass_note_epoch_accrual_units() {
    let (mut book, _, _) = accrual_book(1);
    let at = (book.h.ts, Command::Tick);
    let stepped = unit_reads("mass_note_epoch_accrual", copy(&book.h.engine), at, Phase::NotesSettle);
    assert_eq!(stepped, book.apply(Command::Tick), "its units release the events the whole command emits");
}

/// Epochs a gap with no sequenced command spans.
const GAP_EPOCHS: u64 = 10;

/// The accrual after `epochs` epochs with no command, printed as `name`: its commands' slowest.
pub(crate) fn accrual_after(name: &str, epochs: u64) {
    let (mut book, holders, claims) = accrual_book(epochs);
    let (mut commands, mut slowest, mut emitted) = (0, 0, Vec::new());
    loop {
        let (events, us) = bounded_apply(&mut book, Command::Tick);
        let deferred = events.iter().any(|e| matches!(e, Event::CatchUpDeferred { .. }));
        (commands, slowest) = (commands + 1, slowest.max(us));
        emitted.extend(events);
        if !deferred {
            break;
        }
    }
    let accrued = count(&emitted, |e| matches!(e, Event::NotesAccrued(_)));
    assert_eq!(accrued as u64, epochs, "each epoch's end accrues: {emitted:?}");
    assert_eq!(commands, epochs.div_ceil(MAX_NOTE_EPOCHS_PER_COMMAND), "at most the bound's epochs a command");
    assert_eq!(book.h.engine.notes().unwrap().accrued_epochs, epochs);
    assert!(book.h.engine.notes().unwrap().claims > claims, "the coupon is added to the claims");
    report(name, slowest, &emitted, &format!("holders={holders} epochs={epochs} commands={commands}"));
}

/// The book where every account holds notes, its clock at the end of the `epochs`th epoch by two commands, none in the
/// span, so the command there finds all `epochs` of them: the book, its holders and their claims.
fn accrual_book(epochs: u64) -> (Book, usize, Fixed) {
    let mix = Mix {
        origin: Some(Origin { start_after: START_AFTER_MS, epoch_ms: EPOCH_MS }),
        note_holders: true,
        ..Mix::proposal(accounts())
    };
    let mut book = build(&mix, NAMED);
    let holders = accounts() - book.named_total();
    let config = book.h.engine.staking().expect("staking is initialised").config;
    assert_eq!(book.h.engine.notes().expect("notes are initialised").holdings().len(), holders);
    let claims = book.h.engine.notes().unwrap().claims;
    book.h.advance_to(config.epoch_end(0) - 1);
    book.apply(Command::Tick);
    book.h.advance_to(config.epoch_end(epochs - 1));
    (book, holders, claims)
}
