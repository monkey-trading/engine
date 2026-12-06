//! The first boundary at which a turn can start, a day or a short turn after a set takes effect.

use super::*;

/// A turn can start only at a boundary whose draw deadline, a day before it, a set was in effect at:
/// the next one for a set in effect by then, the one after for a set that takes effect later that
/// day, and eight days on with none in effect or waiting.
#[cfg(not(feature = "short-turns"))]
#[test]
fn a_turn_can_start_only_at_a_boundary_a_set_was_in_effect_a_day_before() {
    // 08:00 UTC: the next boundary, 22:30, is 52,200 s on.
    let time = 1_800_000_000;
    let boundary = crate::seed_relay::schedule::next_boundary(time);
    assert_eq!(boundary - time, 52_200);
    assert_eq!(first_turnable(time, Some(0)), boundary, "a set in effect long since");
    assert_eq!(first_turnable(time, Some(boundary - DRAW_LEAD)), boundary, "in effect at the deadline");
    assert_eq!(first_turnable(time, Some(boundary - DRAW_LEAD + 1)), boundary + 86_400, "just past it");
    assert_eq!(first_turnable(time, None), boundary + 8 * 86_400, "none in effect or waiting");
}

/// With five-minute turns, a turn can start only at a boundary whose draw deadline, five minutes
/// before it, a set was in effect at; with none in effect or waiting, one adopted now takes effect
/// seven days on, by the registry's notice, and its first turn starts a turn later.
#[cfg(feature = "short-turns")]
#[test]
fn a_five_minute_turn_can_start_only_at_a_boundary_a_set_was_in_effect_a_turn_before() {
    // 08:00 UTC, a boundary: the next is five minutes on.
    let time = 1_800_000_000;
    let boundary = crate::seed_relay::schedule::next_boundary(time);
    assert_eq!((boundary - time, DRAW_LEAD), (300, 300));
    assert_eq!(first_turnable(time, Some(0)), boundary, "a set in effect long since");
    assert_eq!(first_turnable(time, Some(time)), boundary, "in effect at the deadline");
    assert_eq!(first_turnable(time, Some(time + 1)), boundary + 300, "just past it");
    assert_eq!(first_turnable(time, None), time + 7 * 86_400 + 300, "none in effect or waiting");
}
