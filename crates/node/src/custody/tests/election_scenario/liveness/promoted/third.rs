//! The member the promotion did not name, through the promoted member's cut: it holds the failed operator's commands
//! past its last clean seal, which A wrote under load and the promoted member's log does not, as provisional, A killed
//! only once every member's copy holds such a tail (`stop_a_past_its_clean_seal`). It cuts its copy back to that seal,
//! follows the promoted member with no rollback page, and confirms its log, so the promoted member's heads move on.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use alloy::primitives::Address;
use anyhow::ensure;
use engine_core::types::AccountId;
use tokio::time::sleep;

use super::nodes::Seat;
use super::until;
use crate::custody::tests::election_scenario::chain::Chain;
use crate::custody::tests::election_scenario::liveness::headsCall;

/// Stops A once each member's copy holds commands of A's past A's last clean seal, as A writes under flow, for A to be
/// killed while stopped: the tail the promoted member cuts, and the one the other member then cuts
/// (`the_other_member_follows`). The copies are read once A is stopped and they have held still for longer than a
/// member's writer takes to sync what it took, so nothing A writes or streams can change them before the kill: each
/// must hold such a tail, past every copy's last clean seal, which the promoted member, taking from the others what it
/// lacks, cuts back to. While they do not, A runs on, and they are read again.
/// Error cases:
/// - no such tail within a minute, or A cannot be signalled
pub(super) async fn stop_a_past_its_clean_seal(seats: &mut [Seat]) -> anyhow::Result<()> {
    let copies: Vec<PathBuf> = seats[1..].iter().map(Seat::log_dir).collect();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        seats[0].signal("STOP").await?;
        settled(&copies, deadline).await;
        if tails_past_every_clean_seal(&copies) {
            return Ok(());
        }
        seats[0].signal("CONT").await?;
        ensure!(Instant::now() < deadline, "the members' copies held no tail of A's past its last clean seal");
        for seat in seats.iter_mut() {
            seat.check()?;
        }
        sleep(Duration::from_millis(250)).await;
    }
}

/// Waits until the copies in `copies` have held still for a second, longer than a member's writer takes to sync what
/// its stream took, or `deadline` passes.
async fn settled(copies: &[PathBuf], deadline: Instant) {
    let ends = || copies.iter().map(|dir| copy_end(dir)).collect::<Vec<_>>();
    let (mut seen, mut since) = (ends(), Instant::now());
    while since.elapsed() < Duration::from_secs(1) && Instant::now() < deadline {
        sleep(Duration::from_millis(50)).await;
        let now = ends();
        if now != seen {
            (seen, since) = (now, Instant::now());
        }
    }
}

/// The newest segment of the copy in `dir` and its length, if it has one.
fn copy_end(dir: &Path) -> Option<(PathBuf, u64)> {
    let (_, newest) = crate::log::list_segments(dir).ok()?.pop()?;
    let length = std::fs::metadata(&newest).ok()?.len();
    Some((newest, length))
}

/// Whether each copy in `copies` holds commands of A's past A's last clean seal there, its last past every copy's.
fn tails_past_every_clean_seal(copies: &[PathBuf]) -> bool {
    // No key but A's sealed A's commands, so any other address reads their tail as another signer's.
    let other = AccountId([0; 20]);
    let read = |copy: &PathBuf| Some((crate::standby::provisional_from(copy, other).ok()??.0, last_command(copy)));
    let Some(found) = copies.iter().map(read).collect::<Option<Vec<_>>>() else { return false };
    let latest = found.iter().map(|(clean, _)| *clean).max();
    found.iter().all(|(_, last)| Some(*last) > latest)
}

/// The last command's seq the copy in `dir` holds, a line its live writer has not finished left out.
fn last_command(dir: &Path) -> u64 {
    let mut last = 0;
    for (_, path) in crate::log::list_segments(dir).unwrap_or_default() {
        let Ok(bytes) = std::fs::read(&path) else { continue };
        for line in bytes.split_inclusive(|byte| *byte == b'\n').filter(|line| line.ends_with(b"\n")) {
            if let Ok(crate::log::LogEntry::Command(command)) = serde_json::from_slice(line) {
                last = last.max(command.sequenced.seq);
            }
        }
    }
    last
}

/// Checks that the member of `seats` neither A nor the promoted one, `p`, cuts the failed operator's provisional tail
/// and follows the promoted member's log past its first fill with no `operator_log_rollback` page, and that the promoted
/// member's heads in signer epoch `epoch` of `log_heads` move past that fill, which only a member's confirmation lets
/// them.
/// Error cases:
/// - the member's copy does not reach the fill, it paged a rollback, cut no provisional tail, or the heads do not move
///   past it
pub(super) async fn the_other_member_follows(
    chain: &Chain,
    log_heads: Address,
    epoch: u64,
    seats: &mut [Seat],
    p: usize,
) -> anyhow::Result<()> {
    let q = (1..seats.len()).find(|index| *index != p).expect("a third member");
    let (name, node_log, copy) = (seats[q].name, seats[q].log(), seats[q].log_dir());
    let filled = last_command(&seats[p].log_dir());
    let within = Duration::from_secs(120);
    until("the other member's copy to hold the promoted log", within, seats, async || {
        (last_command(&copy) >= filled).then_some(())
    })
    .await?;
    let logged = std::fs::read_to_string(&node_log)?;
    ensure!(!logged.contains("operator_log_rollback"), "{name} paged a rollback following the promoted member");
    ensure!(
        logged.contains("is provisional"),
        "{name} cut no provisional tail: its copy held none of A's commands past A's last clean seal"
    );
    until("the promoted member's heads to pass its fill", within, seats, async || {
        let head = chain.view(log_heads, headsCall { epoch }).await;
        (head.seq >= filled).then_some(head.seq)
    })
    .await?;
    println!(
        "PASS: {name} cut the failed operator's provisional tail, followed the promoted member past seq {filled} \
         with no rollback page, and its confirmations moved the promoted member's heads past it"
    );
    Ok(())
}
