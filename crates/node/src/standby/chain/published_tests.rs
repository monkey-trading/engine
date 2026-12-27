//! A watcher's copy held to the ranges published on chain: a command at a published seq extends the copy only as the
//! published one, whatever its seal.

use super::tests::{chain_of, streamed};
use super::*;
use crate::availability::published::{Origin, Published, Ranges};
use crate::log::CommandEntry;
use crate::standby::tests::{copy_log, ticks};
use crate::test_support::scratch_dir;

/// The commands the operator's stream sends past the copy's tail, and the copy's chain.
async fn operator_past_a_copy(name: &str) -> (Chain, Vec<(Offset, LogEntry)>) {
    let operator = scratch_dir(name);
    ticks(&operator, 5).await;
    let copy = scratch_dir(&format!("{name}-copy"));
    copy_log(&operator, &copy);
    ticks(&operator, 3).await;
    let mut copied = chain_of(&copy);
    copied.begin();
    let streamed = streamed(&operator, copied.resume_seq());
    (copied, streamed)
}

/// The first command past the copy's head, as the stream sends it.
fn first_new(copied: &Chain, streamed: &[(Offset, LogEntry)]) -> CommandEntry {
    let head = copied.head().map_or(0, |head| head.seq);
    streamed
        .iter()
        .find_map(|(_, entry)| match entry {
            LogEntry::Command(command) if command.sequenced.seq > head => Some(command.clone()),
            _ => None,
        })
        .expect("the operator sequenced past the copy")
}

/// Takes every entry the stream sends, returning the first refusal.
fn take(copied: &mut Chain, streamed: Vec<(Offset, LogEntry)>) -> Result<(), Rollback> {
    for (offset, entry) in streamed {
        if let Step::Extends(link) = copied.check(offset, &entry)? {
            copied.extend(offset, entry, link);
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_command_other_than_the_published_one_at_its_seq_does_not_extend_the_copy() {
    let (mut copied, streamed) = operator_past_a_copy("chain-published-other").await;
    let mut published = first_new(&copied, &streamed);
    let seq = published.sequenced.seq;
    published.sequenced.ts += 1;
    let ranges = Ranges::default();
    ranges.add(Published { first_seq: seq, entries: vec![published], origin: origin(), challenge: 1 });
    copied.hold_to(ranges);
    let refused = take(&mut copied, streamed).expect_err("the operator's command differs from the published one");
    assert!(refused.evidence.contains("published on chain"), "refused as {}", refused.evidence);
    assert!(copied.head().is_some_and(|head| head.seq < seq), "the copy stops before the published seq");
}

#[tokio::test]
async fn the_published_command_at_its_seq_extends_the_copy() {
    let (mut copied, streamed) = operator_past_a_copy("chain-published-same").await;
    let published = first_new(&copied, &streamed);
    let seq = published.sequenced.seq;
    let ranges = Ranges::default();
    ranges.add(Published { first_seq: seq, entries: vec![published], origin: origin(), challenge: 1 });
    copied.hold_to(ranges);
    take(&mut copied, streamed).expect("the operator's command is the published one");
    assert!(copied.head().is_some_and(|head| head.seq > seq), "the copy extends past the published seq");
}

/// A posting a range was published for.
fn origin() -> Origin {
    Origin { seq: 1, posted_at: 1, points: Default::default() }
}
