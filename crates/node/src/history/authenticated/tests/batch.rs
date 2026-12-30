//! These tests check that indexing commands in batches reaches the same head fields and pages as indexing them one at a
//! time, with fewer durable commits. Where a test compares the two, it compares `last_command`, `command_prefix`,
//! `queue_lo`, `queue_hi`, `next_generation` and the pages.

use super::*;

use crate::history::KINDS;
use crate::history::authenticated::state::{STATE_KEY, State};
use crate::history::runtime::INDEX_BATCH;
use crate::test_support::every_event;

/// The same commands, split into batches at every boundary, reach the same head fields and pages as indexing them one
/// at a time. Events expire both across batches and within one. The test does not compare the roots, because their
/// versions and the store's retirement receipts depend on the store's commits.
#[test]
fn every_batch_split_reaches_the_per_command_head_and_pages() {
    let commands = vec![
        command(0, 0, None),
        command(1, 100, Some(every_event())),
        command(2, 150, Some(vec![deposit(A, 2), deposit(B, 3), deposit(A, 4)])),
        command(3, 1_200, None),
        command(4, 1_300, Some(vec![deposit(A, 5)])),
        command(5, 2_600, Some(vec![deposit(B, 6), deposit(A, 7)])),
    ];
    let (mut single, _) = fixture("batch-single", 1_000);
    for entry in &commands {
        single.ingest(entry.clone()).expect("per-command ingest");
    }
    for split in 0..=commands.len() {
        let (mut batched, _) = fixture(&format!("batch-split-{split}"), 1_000);
        batched.ingest_batch(&commands[..split]).expect("first batch");
        batched.ingest_batch(&commands[split.saturating_sub(1)..]).expect("second batch retries the tip");
        let (want, got) = (single.head(), batched.head());
        assert_eq!((got.last_command, got.command_prefix), (want.last_command, want.command_prefix), "split {split}");
        assert_eq!(
            (got.queue_lo, got.queue_hi, got.next_generation),
            (want.queue_lo, want.queue_hi, want.next_generation)
        );
        let mut accounts = vec![A, B];
        accounts.extend(every_event().iter().filter_map(account_of));
        for account in accounts {
            for kind in std::iter::once(None).chain(KINDS.into_iter().map(|kind| Some(kind.to_owned()))) {
                let request = || PageQuery { kind: kind.clone(), ..query(account) };
                assert_eq!(batched.page(request()).expect("proved page"), single.page(request()).unwrap());
            }
        }
    }
}

/// Within one update, a later command expires old events and appends its own, starting from the state that the update's
/// earlier private stages committed. In this test, the first command's events take more than a stage, and the second
/// command expires them all. The update still reaches the same head fields and pages as indexing one command at a time.
/// The test does not compare the roots, because they depend on the store's commits.
#[test]
fn a_later_command_expires_what_earlier_stages_of_its_update_wrote() {
    let accounts = [A, B];
    let commands = vec![
        command(0, 0, Some((0..PAST_A_STAGE).map(|n| deposit(accounts[n % 2], 1)).collect())),
        command(1, 2_000, Some(vec![deposit(A, 2)])),
    ];
    let (mut single, _) = fixture("batch-stages-single", 1_000);
    for entry in &commands {
        single.ingest(entry.clone()).expect("per-command ingest");
    }
    let (mut batched, _) = fixture("batch-stages", 1_000);
    let mut stages = [0; 2];
    batched
        .ingest_batch_observed(&commands, |visible, root, _| {
            let bytes = visible.store.read(root, STATE_KEY)?.expect("private state");
            let state: State = serde_json::from_slice(&bytes)?;
            let seq = state.last_command.expect("a command").seq;
            stages[usize::try_from(seq)?] += 1;
            Ok(())
        })
        .expect("one update");
    assert!(stages.iter().all(|count| *count > 0), "private stages per command: {stages:?}");
    let (want, got) = (single.head(), batched.head());
    assert_eq!((got.last_command, got.command_prefix), (want.last_command, want.command_prefix));
    assert_eq!((got.queue_lo, got.queue_hi, got.next_generation), (want.queue_lo, want.queue_hi, want.next_generation));
    assert_eq!((got.queue_lo, got.queue_hi), (PAST_A_STAGE as u64, PAST_A_STAGE as u64 + 1), "all expired");
    for account in accounts {
        for kind in std::iter::once(None).chain(KINDS.into_iter().map(|kind| Some(kind.to_owned()))) {
            let request = || PageQuery { kind: kind.clone(), ..query(account) };
            assert_eq!(batched.page(request()).expect("proved page"), single.page(request()).unwrap());
        }
    }
}

/// A batch of new commands with no account events costs one durable commit, not one for each command. A batch skips
/// each command whose seq is below that of the last command accepted before it, in the head or earlier in the batch.
/// A batch also skips a command that repeats the last accepted command exactly, and rejects one with the same seq
/// that differs. A batch whose commands are all skipped commits nothing.
#[test]
fn a_batch_without_account_events_is_one_durable_commit() {
    let (mut index, _) = fixture("batch-one-commit", 1_000);
    index.ingest(command(0, 0, None)).expect("first command");
    let before = index.head().root.version.expect("committed");
    let batch: Vec<_> = (1..=500).map(|seq| command(seq, i64::try_from(seq).unwrap(), None)).collect();
    index.ingest_batch(&batch).expect("batch");
    assert_eq!(index.head().root.version, Some(before + 1));
    assert_eq!(index.head().last_command.map(|c| c.seq), Some(500));
}

/// The history owner indexes the commands it buffers in updates of at most `INDEX_BATCH` commands. A repair's rebuild
/// indexes in larger updates, of up to the rebuild's `REBUILD_BATCH` commands, so this test covers only the owner's
/// live updates. In this test, three in every five commands of an update of `INDEX_BATCH` commands hold an account
/// event, each for a different account. The update also expires every event of the update before it, which is about
/// as many events as it appends. Such an update fits in one stage, so it commits no private stage before its complete
/// one. For comparison, the log that `sequencer::recovery_scale` writes at ten times the order flow expected at launch
/// has 0.57 account events a command.
#[test]
fn an_owners_update_of_three_events_in_five_commands_is_one_stage() {
    let (mut index, _) = fixture("batch-one-stage", 1_000);
    let flow = |first: u64, ts: Millis| -> Vec<CommandEntry> {
        (first..first + INDEX_BATCH as u64)
            .map(|seq| {
                let mut account = [0xc; 20];
                account[..8].copy_from_slice(&seq.to_be_bytes());
                command(seq, ts, (seq % 5 < 3).then(|| vec![deposit(AccountId(account), 1)]))
            })
            .collect()
    };
    index.ingest_batch(&flow(0, 0)).expect("the first update");
    let first = index.head().queue_hi;
    let second = flow(INDEX_BATCH as u64, 2_000);
    let appended = second.iter().filter(|entry| entry.events.is_some()).count() as u64;
    let mut stages = 0;
    index
        .ingest_batch_observed(&second, |_, _, _| {
            stages += 1;
            Ok(())
        })
        .expect("the second update");
    let head = index.head();
    assert_eq!((head.queue_lo, head.queue_hi), (first, first + appended), "every first event expired");
    assert_eq!(stages, 0, "{stages} private stages");
}

/// A gap in the seqs or a reversed timestamp rejects the whole batch and leaves the head unchanged. The batch checks
/// each command against the last command accepted before it, in the head or earlier in the batch. It skips a command
/// whose seq is below that command's seq without checking it.
#[test]
fn a_bad_command_anywhere_in_a_batch_leaves_the_head_unchanged() {
    for bad in [command(3, 3, None), command(2, 0, None)] {
        let (mut index, _) = fixture("batch-refused", 1_000);
        index.ingest(command(0, 1, None)).expect("first command");
        let head = index.head();
        assert!(index.ingest_batch(&[command(1, 1, Some(vec![deposit(A, 1)])), bad]).is_err());
        assert_eq!(index.head(), head);
        index.ingest(command(1, 1, Some(vec![deposit(A, 1)]))).expect("the writer still accepts the next command");
    }
}
