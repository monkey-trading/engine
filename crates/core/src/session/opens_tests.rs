use super::tests::{ny_ms, us_equities, w};
use super::*;

fn ny_period(from: (u32, u32, u32, u32, u32), to: (u32, u32, u32, u32, u32)) -> Period {
    let at = |(y, mo, d, h, mi): (u32, u32, u32, u32, u32)| {
        NaiveDate::from_ymd_opt(y as i32, mo, d).unwrap().and_hms_opt(h, mi, 0).unwrap()
    };
    Period { from: at(from), to: at(to) }
}

#[test]
fn the_next_open_after_is_the_first_shut_to_open_change_a_minute_walk_finds() {
    let Schedule::Weekly { tz, windows, closed_dates, .. } = us_equities() else { unreachable!() };
    // A closure that ends mid-session, a special session on a Saturday and a weekend window across the clocks going
    // back on 1 November 2026.
    let with_dated = Schedule::Weekly {
        tz,
        windows,
        closed_dates,
        closures: vec![ny_period((2026, 10, 21, 10, 0), (2026, 10, 21, 10, 30))],
        special_sessions: vec![ny_period((2026, 10, 24, 9, 30), (2026, 10, 24, 9, 32))],
    };
    let across_the_change = Schedule::Weekly {
        tz,
        windows: vec![w("Sat 18:00", "Sun 01:30")],
        closed_dates: vec![],
        closures: vec![],
        special_sessions: vec![],
    };
    for (schedule, from, days) in [
        (with_dated.clone(), ny_ms(2026, 10, 20, 15, 0), 6),
        (with_dated, ny_ms(2026, 11, 25, 15, 0), 3),
        (across_the_change, ny_ms(2026, 10, 31, 12, 0), 2),
    ] {
        // Every ten minutes of the span, and spans of a minute to a day.
        for start in (0..days * 144).map(|step| from + step * 600_000) {
            for span in [1, 5, 30, 90, 600, 1_440].map(|minutes| minutes * 60_000) {
                let walked = (start.div_euclid(60_000) + 1..=(start + span).div_euclid(60_000))
                    .map(|minute| minute * 60_000)
                    .find(|at| schedule.is_open(*at) && !schedule.is_open(*at - 1));
                assert_eq!(schedule.next_open_after(start, start + span), walked, "{start} + {span}");
            }
        }
    }
}
