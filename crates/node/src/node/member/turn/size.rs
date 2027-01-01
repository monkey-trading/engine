//! The member's futures stay small. The node's futures run on Tokio's worker threads, whose stacks are 2 MiB, and
//! each caller holds its callee's future by value unless it boxes it. Before the members' large steps were boxed, the
//! member's wait took 256 KiB of its caller's stack, most of it the standby side's and the promoted start's frames.

use crate::checkpoints::CheckpointRpc;
use crate::log_heads::PostedHeads;
use crate::node::member::{Member, Roughtime};

type M = Member<'static, CheckpointRpc, PostedHeads, Roughtime>;

/// The most bytes each of the member's futures may take. Each took 129 to 256 KiB before its large steps were boxed.
const MOST: usize = 96 * 1024;

/// The size of the future `call` returns. It is never called.
fn returned<R>(_: impl FnOnce() -> R) -> usize {
    std::mem::size_of::<R>()
}

#[test]
#[allow(unreachable_code, clippy::diverging_sub_expression)]
fn the_members_futures_take_little_of_their_callers_stack() {
    let sizes = [
        ("wait", returned(|| M::wait(unreachable!()))),
        ("until_turn", returned(|| M::until_turn(unreachable!()))),
        ("until_turn_answering", returned(|| M::until_turn_answering(unreachable!()))),
        ("follow_until_turn", returned(|| M::follow_until_turn(unreachable!(), unreachable!(), unreachable!()))),
        ("keep_standby", returned(|| M::keep_standby(unreachable!(), unreachable!(), unreachable!(), unreachable!()))),
    ];
    let over: Vec<_> = sizes.iter().filter(|(_, size)| *size > MOST).collect();
    assert!(over.is_empty(), "these futures take more than {MOST} bytes: {over:?}; all: {sizes:?}");
}
