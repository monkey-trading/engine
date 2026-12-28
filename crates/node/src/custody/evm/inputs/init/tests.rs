use alloy::primitives::B256;
use engine_core::emissions::TokenUnits;
use engine_core::staking::{Remirror, StakingCheckpoint};

use super::{Frontiers, Point};
use crate::custody::evm::BlockRef;

fn checkpoint(block: u64) -> StakingCheckpoint {
    StakingCheckpoint { block, block_hash: B256::repeat_byte(block as u8), time: None }
}

fn at(block: u64) -> BlockRef {
    BlockRef { number: block, hash: B256::repeat_byte(block as u8) }
}

fn point(completed: Option<u64>, mirrored: Option<u64>, remirror: Option<u64>) -> Result<Point, &'static str> {
    let remirror = remirror.map(|through| Remirror { through: checkpoint(through), staked_total: TokenUnits(0) });
    Frontiers { completed: completed.map(checkpoint), mirrored, remirror }.point()
}

#[test]
fn the_counters_line_up_where_the_log_consumed_every_event_by_their_block() {
    assert!(matches!(point(None, None, None), Ok(Point::Start)), "a fresh log counts from zero");
    let frontier = |block| Point::Frontier { at: at(block), remirrored: false };
    assert_eq!(point(Some(9), None, None), Ok(frontier(9)));
    assert_eq!(point(Some(9), Some(9), None), Ok(frontier(9)));
    let remirrored = Point::Frontier { at: at(40), remirrored: true };
    assert_eq!(point(None, None, Some(40)), Ok(remirrored), "the source's frontier, before any stake again");
    assert_eq!(point(Some(12), None, Some(40)), Ok(remirrored));
}

#[test]
fn the_counters_wait_while_events_are_mirrored_past_the_completed_frontier_or_a_re_mirror_is_under_way() {
    assert!(point(Some(9), Some(10), None).is_err(), "a crash mid-window");
    assert!(point(None, Some(3), None).is_err(), "events mirrored before any frontier");
    assert!(point(Some(12), Some(10), Some(40)).is_err(), "stakes mirrored again");
    assert!(point(None, Some(1), Some(40)).is_err());
}
