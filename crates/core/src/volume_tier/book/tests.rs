use super::*;
use crate::volume_tier::{DAY_MS, MAX_VOLUME_DAYS};

/// Noon on day 100.
const NOON: Millis = 100 * DAY_MS + DAY_MS / 2;

#[test]
fn an_opening_lot_counts_on_the_day_it_matures_and_not_before() {
    let mut volume = AccountVolume::default();
    // Opened 30 s before midnight, it matures on the next day.
    let opened = 101 * DAY_MS - 30_000;
    volume.push_opening(1, opening(opened + MIN_HOLD_MS, "2", "200"));
    let before = volume.window(opened + MIN_HOLD_MS - 1);
    assert!(before.iter().all(Fixed::is_zero));
    assert_eq!(volume.pending(opened + MIN_HOLD_MS - 1), usd("200"));
    let at = opened + MIN_HOLD_MS;
    assert_eq!((volume.window(at)[WINDOW_DAYS - 1], volume.pending(at)), (usd("200"), Fixed::ZERO));
    volume.settle(at, at, None);
    assert_eq!(volume.days, [DayVolume { day: 101, volume: usd("200") }]);
    assert!(volume.opening.is_empty());
}

#[test]
fn settling_keeps_the_days_of_the_window_that_ends_where_it_is_told_to_keep_from() {
    let mut volume = AccountVolume::default();
    volume.days.push(DayVolume { day: 100, volume: usd("500") });
    volume.days.push(DayVolume { day: 125, volume: usd("7") });
    // Settling at day 131 drops day 100 from the window of day 130 onwards, but a catch-up still at day
    // 129's boundary keeps it, so the tier at that boundary still reads it.
    let at = 131 * DAY_MS;
    let mut kept = volume.clone();
    kept.settle(at, 129 * DAY_MS, None);
    assert_eq!(kept.window(129 * DAY_MS)[0], usd("500"));
    volume.settle(at, at, None);
    assert!(volume.days.iter().all(|day| day.day != 100));
}

#[test]
fn a_closing_lot_counts_on_its_closing_day_once_the_horizon_has_passed() {
    let mut volume = AccountVolume::default();
    let closed_at = 101 * DAY_MS - 1_000;
    volume.push_closing(closing(1, Side::Sell, "100", closed_at, ["1", "1", "100"]), true);
    assert_eq!(volume.pending(closed_at + HORIZON_MS - 1), usd("100"));
    volume.settle(closed_at + HORIZON_MS, closed_at + HORIZON_MS, None);
    assert_eq!(volume.days, [DayVolume { day: 100, volume: usd("100") }]);
    assert!(volume.closing.is_empty());
}

#[test]
fn a_lot_that_counts_nothing_adds_no_day() {
    let mut volume = AccountVolume::default();
    volume.push_opening(1, opening(NOON, "1", "0"));
    volume.push_closing(closing(1, Side::Sell, "100", NOON, ["1", "0", "0"]), true);
    volume.settle(NOON + HORIZON_MS, NOON + HORIZON_MS, None);
    assert_eq!((volume.days.len(), volume.opening.len(), volume.closing.len()), (0, 0, 0));
}

#[test]
fn settling_drops_the_days_before_the_window() {
    let mut volume = AccountVolume::default();
    for day in [70, 71, 99] {
        count(&mut volume.days, day, usd("1"));
    }
    let now = 100 * DAY_MS;
    assert_eq!(volume.window(now).iter().copied().sum::<Fixed>(), usd("2"));
    volume.settle(now, now, None);
    assert_eq!(volume.days.iter().map(|day| day.day).collect::<Vec<_>>(), [71, 99]);
}

#[test]
fn a_close_takes_the_newest_opening_lots_first_and_their_notional_falls_with_them() {
    let mut volume = AccountVolume::default();
    volume.push_opening(1, opening(NOON, "1", "100"));
    volume.push_opening(1, opening(NOON + 1, "3", "301"));
    assert_eq!(volume.consume_opening(1, usd("2")), usd("2"));
    // A third of the newest lot is left, its notional rounded down.
    assert_eq!(volume.opening[&1], [opening(NOON, "1", "100"), opening(NOON + 1, "1", "100.333333333")]);
    assert_eq!(volume.consume_opening(1, usd("5")), usd("2"));
    assert!(volume.opening.is_empty());
    assert_eq!(volume.consume_opening(2, usd("1")), Fixed::ZERO);
}

#[test]
fn lots_maturing_together_join_and_a_full_position_joins_its_newest_lot() {
    let mut volume = AccountVolume::default();
    volume.push_opening(1, opening(NOON, "1", "10"));
    volume.push_opening(1, opening(NOON, "2", "20"));
    assert_eq!(volume.opening[&1], [opening(NOON, "3", "30")]);
    for at in 1..MAX_OPENING_LOTS as i64 {
        volume.push_opening(1, opening(NOON + at, "1", "1"));
    }
    assert_eq!(volume.opening[&1].len(), MAX_OPENING_LOTS);
    // The newest lot takes the new one and its later maturity.
    volume.push_opening(1, opening(NOON + 500, "1", "1"));
    let lots = &volume.opening[&1];
    assert_eq!((lots.len(), lots[MAX_OPENING_LOTS - 1]), (MAX_OPENING_LOTS, opening(NOON + 500, "2", "2")));
}

#[test]
fn a_merged_lot_counts_each_unit_at_the_lower_notional_so_no_part_of_it_counts_more() {
    // A unit opened at $100 and one at $200 merge at $100 each; closing the newest leaves $100, not
    // the $150 an average would.
    let mut volume = AccountVolume::default();
    volume.push_opening(1, opening(NOON, "1", "100"));
    volume.push_opening(1, opening(NOON, "1", "200"));
    assert_eq!(volume.opening[&1], [opening(NOON, "2", "200")]);
    volume.consume_opening(1, usd("1"));
    assert_eq!(volume.opening[&1], [opening(NOON, "1", "100")]);
    // Before `V61`, a closing lot that closed nothing matured adds its leg and no notional, whatever it joins.
    volume.push_closing(closing(1, Side::Sell, "100", NOON, ["2", "0", "0"]), false);
    volume.push_closing(closing(1, Side::Sell, "100", NOON, ["1", "1", "300"]), false);
    volume.push_closing(closing(1, Side::Sell, "100", NOON, ["1", "1", "100"]), false);
    assert_eq!(volume.closing, [closing(1, Side::Sell, "100", NOON, ["4", "2", "200"])]);
}

#[test]
fn closes_at_one_index_and_time_join_and_past_the_cap_the_oldest_counts_nothing() {
    let mut volume = AccountVolume::default();
    volume.push_closing(closing(1, Side::Sell, "100", NOON, ["1", "1", "100"]), true);
    volume.push_closing(closing(1, Side::Sell, "100", NOON, ["2", "2", "200"]), true);
    assert_eq!(volume.closing, [closing(1, Side::Sell, "100", NOON, ["3", "3", "300"])]);
    for at in 1..=MAX_CLOSING_LOTS as i64 {
        volume.push_closing(closing(1, Side::Sell, "100", NOON + at, ["1", "1", "1"]), true);
    }
    assert_eq!((volume.closing.len(), volume.closing[0].closed_at), (MAX_CLOSING_LOTS, NOON + 1));
    volume.settle(NOON + MAX_CLOSING_LOTS as i64 + HORIZON_MS, NOON + MAX_CLOSING_LOTS as i64 + HORIZON_MS, None);
    assert_eq!(volume.days, [DayVolume { day: 100, volume: usd(&MAX_CLOSING_LOTS.to_string()) }]);
}

#[test]
fn a_reopening_takes_its_sides_legs_newest_first_and_takes_back_only_at_their_index() {
    let mut volume = AccountVolume::default();
    volume.push_closing(closing(1, Side::Sell, "100", NOON, ["2", "2", "200"]), true);
    volume.push_closing(closing(1, Side::Sell, "101", NOON + 1, ["1", "1", "101"]), true);
    volume.push_closing(closing(1, Side::Buy, "100", NOON + 2, ["1", "1", "100"]), true);
    volume.push_closing(closing(2, Side::Sell, "100", NOON + 3, ["1", "1", "100"]), true);
    volume.push_closing(closing(1, Side::Sell, "100", NOON + 4, ["1", "1", "100"]), true);
    // The newest takes back its matured unit; half the one at 101 goes unmatched and still counts.
    assert_eq!(volume.reopen(1, Side::Sell, usd("100"), usd("1.5")), usd("1"));
    let left: Vec<_> = volume.closing.iter().map(|lot| (lot.closed_at, lot.leg, lot.qty, lot.notional)).collect();
    assert_eq!(
        left,
        [
            (NOON, usd("2"), usd("2"), usd("200")),
            (NOON + 1, usd("0.5"), usd("1"), usd("101")),
            (NOON + 2, usd("1"), usd("1"), usd("100")),
            (NOON + 3, usd("1"), usd("1"), usd("100")),
        ]
    );
    // The rest of the 101 leg goes unmatched, and the oldest at 100 is taken back whole.
    assert_eq!(volume.reopen(1, Side::Sell, usd("100"), usd("9")), usd("2"));
    let left: Vec<_> = volume.closing.iter().map(|lot| (lot.closed_at, lot.leg, lot.qty)).collect();
    assert_eq!(left, [(NOON + 1, usd("0"), usd("1")), (NOON + 2, usd("1"), usd("1")), (NOON + 3, usd("1"), usd("1"))]);
}

#[test]
fn a_close_merged_after_its_matured_units_left_the_leg_gives_none_of_them_back() {
    // At one time: a matured close at 100, a reopening at 101 that takes its leg, and a close of
    // pending quantity at 100, which joins the first lot. A reopening at 100 then takes the pending
    // close's leg, and gives back nothing.
    let mut volume = AccountVolume::default();
    volume.push_closing(closing(1, Side::Sell, "100", NOON, ["1", "1", "100"]), true);
    assert_eq!(volume.reopen(1, Side::Sell, usd("101"), usd("1")), Fixed::ZERO);
    volume.push_closing(closing(1, Side::Sell, "100", NOON, ["1", "0", "0"]), true);
    let merged = volume.closing[0];
    assert_eq!((merged.leg, merged.matured_leg, merged.qty), (usd("1"), Fixed::ZERO, usd("1")));
    assert_eq!(volume.reopen(1, Side::Sell, usd("100"), usd("1")), Fixed::ZERO);
    assert_eq!((volume.closing[0].qty, volume.closing[0].notional), (usd("1"), usd("100")));
}

#[test]
fn a_leg_gives_up_its_pending_units_first_unmatched_and_its_matured_units_first_matched() {
    // A close of three units, two of them pending, then one taken at another index and two at its own.
    let mut volume = AccountVolume::default();
    volume.push_closing(closing(1, Side::Sell, "100", NOON, ["3", "1", "100"]), true);
    assert_eq!(volume.reopen(1, Side::Sell, usd("101"), usd("1")), Fixed::ZERO);
    assert_eq!((volume.closing[0].leg, volume.closing[0].qty), (usd("2"), usd("1")));
    assert_eq!(volume.reopen(1, Side::Sell, usd("100"), usd("2")), usd("1"));
    assert!(volume.closing.is_empty());
}

#[test]
fn from_v61_lots_join_only_when_the_order_of_their_units_does_not_matter() {
    let matured = |at: Millis| closing(1, Side::Sell, "100", at, ["1", "1", "100"]);
    let pending = |at: Millis| closing(1, Side::Sell, "100", at, ["1", "0", "0"]);
    let nothing = |at: Millis| closing(1, Side::Sell, "100", at, ["0", "1", "100"]);
    let joined = |first: ClosingLot, second: ClosingLot| {
        let mut volume = AccountVolume::default();
        volume.push_closing(first, true);
        volume.push_closing(second, true);
        volume.closing.len() == 1
    };
    assert!(joined(matured(NOON), matured(NOON)));
    assert!(joined(pending(NOON), pending(NOON)));
    assert!(joined(nothing(NOON), pending(NOON)) && joined(matured(NOON), nothing(NOON)));
    assert!(!joined(matured(NOON), pending(NOON)), "matured then pending");
    assert!(!joined(pending(NOON), matured(NOON)), "pending then matured");
    // A mixed leg, closed by one fill, joins nothing that would reorder it.
    let mixed = closing(1, Side::Sell, "100", NOON, ["3", "1", "100"]);
    assert!(!joined(mixed, matured(NOON)) && !joined(mixed, pending(NOON)) && !joined(matured(NOON), mixed));
}

#[test]
fn from_v61_a_reopening_restores_only_the_units_the_score_matches() {
    // A matured long of ten: sell 5 at 100, buy 1 at 101 (the leg falls to 4, all matured), sell 1 at 100
    // of pending quantity, buy 1 at 100. The score matches the last buy against the pending close.
    let book = |ordered: bool| {
        let mut volume = AccountVolume::default();
        volume.push_closing(closing(1, Side::Sell, "100", NOON, ["5", "5", "500"]), ordered);
        assert_eq!(volume.reopen(1, Side::Sell, usd("101"), usd("1")), Fixed::ZERO);
        volume.push_closing(closing(1, Side::Sell, "100", NOON, ["1", "0", "0"]), ordered);
        let restored = volume.reopen(1, Side::Sell, usd("100"), usd("1"));
        (restored, volume)
    };
    let (restored, volume) = book(true);
    assert_eq!(restored, Fixed::ZERO);
    assert_eq!((volume.closing.len(), volume.closing[0].qty, volume.closing[0].leg), (1, usd("5"), usd("4")));
    // Joined, as before V61, it restores a matured unit the score did not match.
    let (restored, volume) = book(false);
    assert_eq!((restored, volume.closing[0].qty), (usd("1"), usd("4")));
}

#[test]
fn from_v61_a_reopening_at_another_index_cannot_spend_pending_units_ahead_of_matured_ones() {
    // The mirror order: a pending close, then a matured one at the same index and time. Taking one
    // unit at another index takes the newer, matured leg first, and a later reopening at 100 takes the
    // pending leg, restoring nothing, as the score matches it.
    let mut volume = AccountVolume::default();
    volume.push_closing(closing(1, Side::Sell, "100", NOON, ["1", "0", "0"]), true);
    volume.push_closing(closing(1, Side::Sell, "100", NOON, ["1", "1", "100"]), true);
    assert_eq!(volume.reopen(1, Side::Sell, usd("101"), usd("1")), Fixed::ZERO);
    assert_eq!(volume.reopen(1, Side::Sell, usd("100"), usd("1")), Fixed::ZERO);
    assert_eq!((volume.closing.len(), volume.closing[0].qty), (1, usd("1")));
}

#[test]
fn a_split_scales_pending_lots_toward_zero_and_drops_one_scaled_to_nothing() {
    let account = AccountId([1; 20]);
    let mut engine = Engine::new();
    engine.volumes.entry(account).or_default().opening.insert(1, vec![opening(NOON, "3", "300")]);
    let lots = |engine: &Engine| engine.volumes.get(&account).map(|volume| volume.opening[&1].clone());
    engine.scale_volume_lots(account, 1, 2, 1);
    assert_eq!(lots(&engine), Some(vec![opening(NOON, "6", "300")]));
    engine.scale_volume_lots(account, 1, 1, 4);
    assert_eq!(lots(&engine), Some(vec![opening(NOON, "1.5", "300")]));
    engine.scale_volume_lots(account, 1, 1, 2_000_000_000);
    assert_eq!(engine.volumes.get(&account), None, "a book left with nothing is removed");
}

#[test]
fn from_v69_a_split_in_a_catch_up_names_the_lots_it_counts_after_its_boundary() {
    let account = AccountId([7; 20]);
    for (version, named) in [(ProtocolVersion::V68, false), (ProtocolVersion::V69, true)] {
        // The clock stands at a boundary the command's stamp is 40 s past, and a lot matured between them.
        let mut engine = Engine { protocol_version: version, now: NOON, command_ms: NOON + 40_000, ..Engine::new() };
        let opening = vec![opening(NOON + 30_000, "3", "300")];
        engine.volumes.entry(account).or_default().opening.insert(1, opening);
        engine.scale_volume_lots(account, 1, 2, 1);
        let early = engine.volumes.get(&account).map(|volume| volume.early.clone()).unwrap_or_default();
        let lot = EarlyCount { due: NOON + 30_000, day: 100, notional: usd("300") };
        assert_eq!(early, if named { vec![lot] } else { vec![] }, "{version:?}");
    }
}

#[test]
fn a_days_volume_saturates_rather_than_overflowing() {
    let mut days = Vec::new();
    count(&mut days, 1, Fixed::from_raw(i128::MAX - 1));
    count(&mut days, 1, usd("5"));
    assert_eq!(days[0].volume, Fixed::from_raw(i128::MAX));
}

/// A catch-up keeps the window that ends on its boundary's day and then counts a close-out on its command's later
/// day, so the book holds more than `WINDOW_DAYS` days.
#[test]
fn a_catch_up_holds_more_days_than_the_window() {
    let mut volume = AccountVolume::default();
    (100..130).for_each(|day| count(&mut volume.days, day, usd("1")));
    let boundary = 129 * DAY_MS + DAY_MS / 2;
    let stamp = boundary + 3 * DAY_MS;
    volume.settle(stamp, boundary, None);
    // The close-out counts on the command's day, after the settlement (`Engine::count_volume`).
    count(&mut volume.days, day_of(stamp), usd("1"));
    assert_eq!(volume.days.len(), WINDOW_DAYS + 1);
    assert_eq!((volume.days[0].day, volume.days[WINDOW_DAYS].day), (100, 132));
    assert!(volume.days.len() <= MAX_VOLUME_DAYS, "within the bound the leaf's size takes");
}

// ── Helpers ──

fn usd(s: &str) -> Fixed {
    s.parse().unwrap()
}

fn opening(matures_at: Millis, qty: &str, notional: &str) -> OpeningLot {
    OpeningLot { matures_at, qty: usd(qty), notional: usd(notional) }
}

/// A closing lot of `[leg, matured quantity, notional]`, every matured unit in the leg.
fn closing(market: MarketId, side: Side, index: &str, closed_at: Millis, legs: [&str; 3]) -> ClosingLot {
    let [leg, qty, notional] = legs.map(usd);
    ClosingLot { market, side, index: usd(index), closed_at, leg, matured_leg: qty.min(leg), qty, notional }
}

#[test]
fn a_settlement_names_the_lots_it_counts_after_the_boundary_it_is_told() {
    let mut volume = AccountVolume::default();
    // One opening lot due at the boundary and one 30 s after it; a closing lot whose horizon ends 3 s after.
    volume.push_opening(1, opening(NOON, "1", "100"));
    volume.push_opening(2, opening(NOON + 30_000, "1", "200"));
    volume.push_closing(closing(3, Side::Sell, "300", NOON - HORIZON_MS + 3_000, ["1", "1", "300"]), true);
    volume.settle(NOON + 40_000, NOON, Some(NOON));
    let due = |due: Millis, notional: &str| EarlyCount { due, day: 100, notional: usd(notional) };
    assert_eq!(volume.early, [due(NOON + 30_000, "200"), due(NOON + 3_000, "300")]);
    assert_eq!(volume.days, [DayVolume { day: 100, volume: usd("600") }]);
    // With no boundary named it names none.
    let mut volume = AccountVolume::default();
    volume.push_opening(1, opening(NOON + 30_000, "1", "200"));
    volume.settle(NOON + 40_000, NOON, None);
    assert!(volume.early.is_empty());
}

#[test]
fn a_settlement_drops_the_early_counts_whose_time_has_come_by_its_boundary() {
    let early = vec![
        EarlyCount { due: NOON, day: 100, notional: usd("1") },
        EarlyCount { due: NOON + 1, day: 100, notional: usd("2") },
    ];
    let mut volume = AccountVolume { early, ..AccountVolume::default() };
    volume.settle(NOON + 40_000, NOON, Some(NOON));
    assert_eq!(volume.early, [EarlyCount { due: NOON + 1, day: 100, notional: usd("2") }]);
    // Named no boundary, as before `V69`, it keeps them.
    volume.settle(NOON + 40_000, NOON, None);
    assert_eq!(volume.early.len(), 1);
}

#[test]
fn a_window_without_the_early_lots_keeps_those_due_by_its_time() {
    let mut volume = AccountVolume::default();
    volume.push_opening(1, opening(NOON + 30_000, "1", "200"));
    volume.push_opening(2, opening(NOON, "1", "100"));
    volume.settle(NOON + 40_000, NOON, Some(NOON - 1));
    let early = volume.early.clone();
    let at = |at: Millis| {
        let mut window = volume.window(at);
        AccountVolume::without_early(&mut window, at, &early);
        window[WINDOW_DAYS - 1]
    };
    // A lot due exactly at the time is counted, one due after it is not, and the full window counts both.
    assert_eq!((at(NOON - 1), at(NOON), at(NOON + 30_000)), (usd("0"), usd("100"), usd("300")));
    assert_eq!(volume.window(NOON - 1)[WINDOW_DAYS - 1], usd("300"));
    // A lot on a day before the window is no part of it.
    let mut window = volume.window(NOON + 31 * DAY_MS);
    AccountVolume::without_early(&mut window, NOON + 31 * DAY_MS, &early);
    assert!(window.iter().all(Fixed::is_zero));
}
