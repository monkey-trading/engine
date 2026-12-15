//! The member the promotion did not name, through the promoted member's cut: it holds the failed operator's commands
//! past its last clean seal, which A wrote under load and the promoted member's log does not, as provisional, A killed
//! only once every member's copy holds such a tail (`a_tail_past_its_clean_seal`). It cuts
//! its copy back to that seal, follows the promoted member with no rollback page, and confirms its log, so the promoted
//! member's heads move on.

use std::path::Path;
use std::time::Duration;

use alloy::primitives::Address;
use anyhow::ensure;

use super::nodes::Seat;
use super::until;
use crate::custody::tests::election_scenario::chain::Chain;
use crate::custody::tests::election_scenario::liveness::headsCall;

/// Waits until each member's copy holds commands of A's past A's last clean seal, as A writes under flow, for A to be
/// killed at once: the tail the promoted member cuts, and the one the other member then cuts
/// (`the_other_member_follows`). The kill follows the check at once, so only a clean seal of A's landing between the two
/// could take the tail away.
/// Error cases:
/// - a member's copy holds no such tail within a minute
pub(super) async fn a_tail_past_its_clean_seal(seats: &mut [Seat]) -> anyhow::Result<()> {
    let copies: Vec<_> = seats[1..].iter().map(Seat::log_dir).collect();
    // No key but A's sealed A's commands, so any other address reads their tail as another signer's.
    let other = engine_core::types::AccountId([0; 20]);
    let what = "the members' copies to hold A's commands past its last clean seal";
    until(what, Duration::from_secs(60), seats, async || {
        let tail =
            |copy: &std::path::PathBuf| matches!(crate::standby::cut::provisional_from(copy, other), Ok(Some(_)));
        copies.iter().all(tail).then_some(())
    })
    .await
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
