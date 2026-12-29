//! A price whose fills touch every account: each account rests its tier's limit of buys on BTC-USD inside the first
//! band, which a crash fills, and the command then checks each account it touched. The continuation holds the touched
//! accounts as their trees' roots and counts, so it stays one size however many there are.

use std::collections::BTreeSet;

use engine_core::event::Event;
use engine_core::machine::Phase;

use crate::common::BTC;
use crate::common::launch_book::{Mix, NamedCounts, build, price_command};
use crate::common::micro::{Stepped, copy};
use crate::support::{accounts, small_book, stepped_reads};

const NAMED: NamedCounts = NamedCounts { adders: 1, openers: 0, closeouts: 0 };
/// The price BTC-USD falls to, a tenth below the book's mark.
const CRASH_MID: &str = "90";
/// The longest continuation a unit of the crash's prices or of the check after its fills resumes from.
const TOUCHED_CONTINUATION_BYTES: usize = 8 * 1024;
/// How much the longest continuation may grow from a quarter of the accounts to twice them: the digits of the counts.
const TOUCHED_CONTINUATION_SPREAD: usize = 32;

/// The crash on a book of `accounts()`, unit by unit, holding each unit of the check to every listed market and
/// `UNIT_READS` entries and its units' events to the command's whole run: how many accounts its fills touched, and what
/// its units did.
pub(crate) fn crash_fills_measured() -> (usize, Stepped) {
    let mix = Mix { only: Some(BTC), resting: 100, in_band: 100, tiers: vec![100], ..Mix::proposal(accounts()) };
    let mut book = build(&mix, NAMED);
    book.h.advance(70_000);
    let cmd = price_command(&book.h, BTC, CRASH_MID, book.h.ts);
    let at = (book.h.ts, cmd.clone());
    let stepped = stepped_reads("mass_crash_fills", copy(&book.h.engine), at, Phase::FilledCheck);
    // While units are proved, each of the command's units also from its witness (`common::reads::apply`).
    let events = crate::common::reads::measured(|| book.apply(cmd));
    assert_eq!(stepped.events, events, "its units release the events the whole command emits");
    let touched: BTreeSet<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::Fill(fill) if !fill.liquidation => Some(fill.account),
            _ => None,
        })
        .collect();
    (touched.len(), stepped)
}

/// The longest continuation a unit of the crash's prices or of its check resumed from, printed.
fn largest(touched: usize, stepped: &Stepped) -> usize {
    let largest = [Phase::Prices, Phase::FilledCheck].map(|phase| stepped.largest_continuation_in[&phase]);
    println!("CONTINUATION mass_crash_fills touched={touched} prices={} filled_check={}", largest[0], largest[1]);
    largest.into_iter().max().expect("two phases")
}

/// At 100k accounts, unit by unit.
#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn mass_crash_fills_units() {
    let (touched, stepped) = crash_fills_measured();
    let largest = largest(touched, &stepped);
    assert!(largest <= TOUCHED_CONTINUATION_BYTES, "a unit resumed from {largest} bytes");
}

/// On books of a quarter, half, once and twice 160 accounts, every unit resumes from a continuation of one size
/// however many accounts the fills touch, each of them checked in a unit of its own.
#[test]
fn a_crash_s_continuation_stays_one_size_however_many_accounts_its_fills_touch() {
    let runs: Vec<(usize, usize)> = [40, 80, 160, 320]
        .into_iter()
        .map(|book| {
            small_book(book);
            let (touched, stepped) = crash_fills_measured();
            assert!(touched * 10 >= book * 9, "the crash touches nearly every account: {touched} of {book}");
            assert!(stepped.units_in(Phase::FilledCheck) >= touched, "each touched account a unit of the check");
            (touched, largest(touched, &stepped))
        })
        .collect();
    let sizes: Vec<usize> = runs.iter().map(|(_, size)| *size).collect();
    let (least, most) = (*sizes.iter().min().unwrap(), *sizes.iter().max().unwrap());
    assert!(most <= TOUCHED_CONTINUATION_BYTES, "{runs:?}");
    assert!(most - least <= TOUCHED_CONTINUATION_SPREAD, "the continuation grows with the accounts touched: {runs:?}");
}

/// On a small book, every unit of the crash reaches from its witness the claim the whole engine reaches: each fill's
/// unit noting its account and each unit of the check.
#[test]
fn every_unit_of_a_crash_whose_fills_touch_every_account_proves_from_its_witness() {
    small_book(20);
    crate::common::reads::prove_units();
    let (touched, stepped) = crash_fills_measured();
    let proved = crate::common::reads::proved_units();
    assert!(touched >= 18, "the crash touches nearly every account: {touched}");
    assert_eq!(proved.sparse, stepped.units, "every unit of the crash from its witness: {proved:?}");
}
