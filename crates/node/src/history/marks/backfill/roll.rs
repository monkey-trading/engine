//! This module builds a futures market's history by following its roll rules. The history uses the listed
//! contracts' bars, shifted in the same way as the engine's index.
//!
//! The index is the front contract's quotes plus an adjustment. Each roll adds its gap to the adjustment, where the
//! gap is the front's price less the next contract's price. History before a roll is therefore shifted by the
//! current adjustment less the gaps of the rolls since.
//!
//! The gaps here come from the provider's minute closes before each roll. The engine measured its own gaps on its
//! quotes. A roll in the log therefore leaves history before the log's first mark off by the difference between the
//! two measurements. This limit is accepted because only seeded buckets carry it.
//!
//! The first contract holds the index from its own roll time, so no history starts before that time. The bars that
//! measure a roll's gap are read from up to `GAP_LOOKBACK_MS` before that roll, and can start earlier. A listing that
//! wants deeper history lists the earlier contracts, in the same way as the production genesis.
//!
//! This module does not fetch bars. `massive` fetches each contract's bars, and `plan` passes them to this module.

use engine_core::Fixed;
use engine_core::types::Millis;

use crate::history::marks::backfill::Candle;

/// How far before a roll the bars that measure its gap reach, five days. The gap is measured at the latest minute for
/// which both contracts have bars. A roll at a reopening therefore finds the gap before the weekend or holiday.
pub(super) const GAP_LOOKBACK_MS: Millis = 5 * 86_400_000;

/// A futures market's listing and its current position among its contracts, as the engine holds them.
#[derive(Clone, Debug, PartialEq)]
pub struct Roll {
    /// The contracts in roll order, each with the time, in milliseconds since the epoch, at which the index rolls onto
    /// it.
    pub contracts: Vec<(String, Millis)>,
    /// The contract that the index currently prices from.
    pub front: String,
    /// The current adjustment, which includes the gaps that the engine measured at the rolls it has made.
    pub adjustment: Fixed,
}

/// One contract's share of the window.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Segment {
    pub contract: String,
    pub from: Millis,
    pub to: Millis,
}

/// Returns the periods of the listed contracts in [`oldest`, `end`), oldest first. Each contract runs from its roll
/// time to the next contract's roll time, and the front runs to `end`. A contract after the front has not been rolled
/// onto, whatever its time says. The list is empty when `roll.front` is not one of the contracts.
pub(super) fn segments(roll: &Roll, oldest: Millis, end: Millis) -> Vec<Segment> {
    let held = match roll.contracts.iter().position(|(name, _)| *name == roll.front) {
        Some(front) => &roll.contracts[..=front],
        None => return Vec::new(),
    };
    held.iter()
        .enumerate()
        .filter_map(|(i, (contract, rolled_onto))| {
            let from = (*rolled_onto).max(oldest);
            let to = held.get(i + 1).map_or(end, |(_, next)| (*next).min(end));
            (from < to).then(|| Segment { contract: contract.clone(), from, to })
        })
        .collect()
}

/// Returns the gap at a roll at `at`. The gap is the front contract's close less the next contract's close, at the
/// latest minute before the roll for which both have a bar.
/// Error cases:
/// - the two have no bar at a common time before the roll
pub(super) fn gap(front: (&str, &[Candle]), next: (&str, &[Candle]), at: Millis) -> anyhow::Result<Fixed> {
    let held = |bars: &[Candle], ts: Millis| bars.iter().find(|bar| bar.ts == ts).map(|bar| bar.close);
    next.1
        .iter()
        .rev()
        .filter(|bar| bar.ts < at)
        .find_map(|bar| held(front.1, bar.ts).map(|front_close| front_close - bar.close))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "{} and {} have no bar in common before the roll at {at}, so the gap is unknown",
                front.0,
                next.0
            )
        })
}

/// Returns the segments' bars shifted to the engine's index. The front's bars shift by `adjustment`. Each earlier
/// contract's bars shift by `adjustment` less the gaps of the rolls after that contract. `gaps[k]` is the gap of the
/// roll onto part `k + 1`.
pub(super) fn shift(parts: Vec<(Segment, Vec<Candle>)>, gaps: &[Fixed], adjustment: Fixed) -> Vec<Candle> {
    let mut offsets = vec![adjustment; parts.len()];
    for k in (1..parts.len()).rev() {
        offsets[k - 1] = offsets[k] - gaps[k - 1];
    }
    parts
        .into_iter()
        .zip(offsets)
        .flat_map(|((_, bars), by)| {
            bars.into_iter().map(move |bar| Candle {
                ts: bar.ts,
                open: bar.open + by,
                high: bar.high + by,
                low: bar.low + by,
                close: bar.close + by,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed(text: &str) -> Fixed {
        text.parse().unwrap()
    }

    fn roll() -> Roll {
        Roll {
            contracts: vec![("ESH7".into(), 0), ("ESM7".into(), 1_000), ("ESU7".into(), 2_000)],
            front: "ESM7".into(),
            adjustment: fixed("3"),
        }
    }

    fn spans(segments: Vec<Segment>) -> Vec<(String, Millis, Millis)> {
        segments.into_iter().map(|s| (s.contract, s.from, s.to)).collect()
    }

    #[test]
    fn segments_follow_the_roll_times_up_to_the_front() {
        assert_eq!(spans(segments(&roll(), 500, 1_800)), [("ESH7".into(), 500, 1_000), ("ESM7".into(), 1_000, 1_800)]);
        assert_eq!(spans(segments(&roll(), 1_200, 1_800)), [("ESM7".into(), 1_200, 1_800)]);
        assert!(segments(&Roll { front: "NOPE".into(), ..roll() }, 0, 10).is_empty());
    }

    /// No segment starts before the first contract's roll time, because no contract is listed before that time.
    #[test]
    fn history_starts_at_the_first_contracts_roll_time() {
        let late = Roll {
            contracts: vec![("A".into(), 1_000), ("B".into(), 2_000)],
            front: "B".into(),
            adjustment: fixed("0"),
        };
        assert_eq!(spans(segments(&late, 0, 3_000)), [("A".into(), 1_000, 2_000), ("B".into(), 2_000, 3_000)]);
        assert!(segments(&late, 0, 900).is_empty(), "a window before the listing reads nothing");
    }

    /// A contract after the front is never rolled onto, though its roll time has passed.
    #[test]
    fn a_contract_past_the_front_is_ignored_whatever_its_time_says() {
        assert_eq!(spans(segments(&roll(), 500, 2_500)), [("ESH7".into(), 500, 1_000), ("ESM7".into(), 1_000, 2_500)]);
    }

    fn bar(ts: Millis, close: &str) -> Candle {
        Candle { ts, open: fixed(close), high: fixed(close), low: fixed(close), close: fixed(close) }
    }

    #[test]
    fn the_gap_is_measured_on_the_latest_bar_both_contracts_have_before_the_roll() {
        let front = [bar(800, "90"), bar(900, "91"), bar(1_000, "50")];
        let next = [bar(700, "100"), bar(900, "101"), bar(1_000, "60"), bar(1_100, "70")];
        assert_eq!(gap(("A", &front), ("B", &next), 1_000).unwrap(), fixed("-10"), "the bar at the roll is after it");
        let err = gap(("A", &front[..1]), ("B", &next[..1]), 1_000).unwrap_err().to_string();
        assert!(err.contains("no bar in common"), "{err}");
    }

    /// The older contract trades 10 below the newer one at the roll. Its bars are therefore shifted by the adjustment
    /// less that gap, and the front's bars are shifted by the adjustment.
    #[test]
    fn history_before_a_roll_takes_the_adjustment_less_the_gaps_since() {
        let first = Segment { contract: "ESH7".into(), from: 0, to: 1_000 };
        let second = Segment { contract: "ESM7".into(), from: 1_000, to: 2_000 };
        let shifted = shift(
            vec![(first, vec![bar(800, "90"), bar(900, "91")]), (second, vec![bar(1_000, "102"), bar(1_100, "103")])],
            &[fixed("-10")],
            fixed("3"),
        );
        let closes: Vec<_> = shifted.iter().map(|b| (b.ts, b.close)).collect();
        assert_eq!(closes, [(800, fixed("103")), (900, fixed("104")), (1_000, fixed("105")), (1_100, fixed("106"))]);
    }

    /// With two rolls, each earlier contract is shifted by the adjustment less the later gaps.
    #[test]
    fn two_rolls_take_both_gaps() {
        let part = |name: &str, from, to, close| (Segment { contract: name.into(), from, to }, vec![bar(from, close)]);
        let shifted = shift(
            vec![part("A", 0, 10, "1"), part("B", 10, 20, "1"), part("C", 20, 30, "1")],
            &[fixed("-2"), fixed("-5")],
            fixed("0"),
        );
        let closes: Vec<_> = shifted.iter().map(|b| b.close).collect();
        assert_eq!(closes, [fixed("8"), fixed("6"), fixed("1")], "A: 0 - (-5) - (-2); B: 0 - (-5); C: 0");
    }
}
