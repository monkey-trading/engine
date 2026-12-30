//! These tests cover which passes of the member loop read the set's standby keys and try a re-vouch
//! (`Standby::upkeep`).

use super::*;

/// The trusted time of the test's passes.
const REACHED: Millis = 1_800_000_000_000;

/// A turn the member takes at `REACHED`.
fn taken() -> ScheduledTurn {
    ScheduledTurn {
        turn: 12,
        boundary: REACHED,
        candidate: AccountId([0x0c; 20]),
        admin_key: AccountId([0x0c; 20]),
        admin_pq_key_id: alloy::primitives::B256::ZERO,
        release: [0x0b; 32],
        generation: GENERATION,
        set: 1,
        source: None,
    }
}

/// A pass that takes a turn, as a retried take or a skip's take does, never runs the upkeep, and nor does one that
/// holds. A pass that follows runs it unless its own turn's boundary is less than three minutes away.
#[test]
fn only_a_following_pass_outside_the_quiet_span_runs_the_upkeep() {
    assert!(!Holding::Take(taken()).upkeep(REACHED), "a take");
    assert!(!Holding::Hold.upkeep(REACHED), "a hold");
    assert!(Holding::Follow(None, None).upkeep(REACHED), "no own turn drawn");
    let follow = |minutes: Millis| Holding::Follow(None, Some(REACHED + minutes * 60_000));
    assert!(!follow(2).upkeep(REACHED), "two minutes before the member's own turn");
    assert!(follow(3).upkeep(REACHED), "three minutes before it");
    assert!(follow(60).upkeep(REACHED), "an hour before it");
    assert!(!Holding::Follow(None, Some(REACHED)).upkeep(REACHED), "at its boundary");
}
