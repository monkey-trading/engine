//! This case runs a market's reopening that fills resting orders for every account, one unit at a time, in the same
//! way as a replay dispute. Each account holds US100 and places as many resting buy orders as tier 0's limit allows,
//! inside its first spread band. US100 shuts at 16:00 in Chicago, and its pre-open window ends when it opens again at
//! 17:00. The first price after the open reopens it a tenth lower, which triggers every buy.
//!
//! The reopening takes the orders it fills one a unit, then fills those that are not reduce-only one a unit, in its
//! Rest stage. Each unit finds its next order from the place the reopening stores between units
//! (`pre_open::place::RestPlace`). The case runs the reopening on four books, from a sixteenth of `MASS_ACCOUNTS`
//! accounts to half of them, so the largest book fills eight times the orders of the smallest. It holds the average
//! time of a unit of the prices phase to within the crash case's spread across the four books. The largest book is
//! half the launch book's size, because the case runs a unit for each order it takes and another for each fill.

use engine_core::event::Event;
use engine_core::types::{MarketId, Millis};

use crate::common::launch_book::{BOOK_TIME, price_command};
use crate::support::{accounts, count, held, roll_to};
use crate::triggered::{SteppedCrash, books, hold_flat, resting_book, step_price};

const US100: MarketId = 21;
/// The price US100 reopens at, a tenth below the book's mark.
const REOPENING_MID: &str = "90";
/// Monday 16 November 2026 at 17:00 in Chicago, 23:00 UTC, when US100 opens after its daily break. The book's clock
/// is 15:00 UTC that day.
const OPEN: Millis = BOOK_TIME + 8 * 3_600_000;

/// Runs the reopening on a book of `accounts` accounts, each resting its buys inside US100's first band. The book's
/// clock first passes the daily rollover at 22:00 UTC, and the price comes a minute after the open.
fn stepped_reopening(accounts: usize) -> SteppedCrash {
    let mut book = resting_book(US100, accounts);
    roll_to(&mut book, OPEN + 60_000);
    let cmd = price_command(&book.h, US100, REOPENING_MID, book.h.ts);
    let walked = step_price("mass_reopening", &mut book, cmd);
    assert_eq!(walked.reopened, 1, "the price reopens US100");
    walked
}

/// Applies the reopening whole on a book of `accounts()` accounts, as the small-book checks of every mass event's
/// reads and witnesses run it.
pub(crate) fn mass_reopening_measured() {
    let mut book = resting_book(US100, accounts());
    roll_to(&mut book, OPEN + 60_000);
    let cmd = price_command(&book.h, US100, REOPENING_MID, book.h.ts);
    let events = crate::common::reads::measured(|| book.apply(cmd));
    assert_eq!(count(&events, |e| matches!(e, Event::MarketReopened { .. })), 1, "the price reopens US100");
}

/// Runs the reopening on books of a sixteenth, an eighth, a quarter and half of `accounts()` accounts. By default
/// these are 6,250, 12,500, 25,000 and 50,000 accounts. Each reopening fills nearly every order its book rests. The
/// average time of a unit of the prices phase stays within the crash case's spread across the four books.
#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn mass_reopening_units() {
    held("mass_reopening_units", || {
        let walks: Vec<SteppedCrash> = books(accounts() / 2).into_iter().map(stepped_reopening).collect();
        hold_flat("mass_reopening", &walks);
    });
}
