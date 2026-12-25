use super::*;

#[test]
fn the_release_horizon_keeps_its_reserve_and_warns_at_a_sixteenth() {
    let horizon = Horizon::RELEASE;
    assert_eq!(horizon.guard_at(), TRACE_HORIZON - TRACE_RESERVE);
    assert_eq!(horizon.near() * 16, TRACE_HORIZON);
    if !cfg!(feature = "short-horizon") {
        assert_eq!((TRACE_HORIZON, TRACE_RESERVE), (1 << 32, 1 << 12));
    }
}
