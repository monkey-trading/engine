//! Tests that the sequencer seals a genesis's house capital credit before any later command, whether or not its
//! checkpoint signs, and that only a seal over the credit with no command after it closes the genesis.

use super::*;

use crate::sequencer::GenesisProgress;
use crate::sequencer::fixture_tests::held_genesis_log;

/// A genesis whose checkpoint the input counters hold, as every trading server's is until its custody watcher records
/// them, is sealed at its credit before the ticks after it. The log holds no checkpoint, yet its replay finds the
/// genesis closed, and a recovery takes the log.
#[test]
fn a_genesis_whose_checkpoint_waits_for_the_input_counters_is_sealed_at_its_credit_and_closes_there() {
    let (dir, credit) = held_genesis_log("genesis-sealed-held", 3);
    let entries = log_entries(&dir);
    assert!(
        !entries.iter().any(|entry| matches!(entry, LogEntry::Checkpoint(_))),
        "the counters held every checkpoint"
    );
    let at = entries.iter().position(|entry| matches!(entry, LogEntry::Command(c) if c.sequenced.seq == credit));
    let after = &entries[at.expect("the credit's command") + 1..];
    let next = after.iter().find(|entry| matches!(entry, LogEntry::Command(_) | LogEntry::Pq(_)));
    assert!(matches!(next, Some(LogEntry::Pq(seal)) if seal.seq == credit), "the seal over the credit: {next:?}");
    let replayed = replay(&entries).unwrap();
    replayed.genesis.ensure_closed().expect("the seal closes the genesis");
    assert_eq!(replayed.genesis.credit_seq(), Some(credit));
    drop(recover(&dir, &ClientAuth::Unsigned));
}

/// A seal over the credit closes the genesis only while no command has followed the credit: a seal over an earlier
/// command, or one that a later command separates from the credit, leaves it open until a checkpoint.
#[test]
fn only_a_seal_over_the_credit_before_any_later_command_closes_the_genesis() {
    const FIRST: u64 = 5;
    let genesis = genesis_commands(&dev_config().genesis);
    let run = || {
        let mut progress = GenesisProgress::default();
        for (seq, cmd) in (FIRST..).zip(genesis.iter().cloned()) {
            progress.command(&Sequenced { seq, ts: 0, cmd }, &[]);
        }
        progress
    };
    let credit = FIRST + u64::try_from(genesis.len()).unwrap() - 1;
    assert_eq!(run().credit_seq(), Some(credit));
    let mut sealed = run();
    sealed.sealed(credit);
    sealed.ensure_closed().expect("a seal over the credit closes the genesis");
    let mut early = run();
    early.sealed(credit - 1);
    assert!(early.ensure_closed().is_err(), "a seal over an earlier command");
    let mut followed = run();
    followed.command(&Sequenced { seq: credit + 1, ts: 0, cmd: Command::Tick }, &[]);
    followed.sealed(credit);
    assert!(followed.ensure_closed().is_err(), "a seal after a later command");
    followed.checkpoint();
    followed.ensure_closed().expect("the checkpoint after the credit still closes it");
    let mut open = GenesisProgress::default();
    open.sealed(credit);
    assert_eq!(open.credit_seq(), None, "no credit before the genesis runs");
}

/// A genesis whose checkpoint signs at once, as a sequencer with no input hold signs it, holds exactly one seal over
/// its credit. The seal comes before the checkpoint at the credit, and no command comes between the credit and either.
#[tokio::test]
async fn a_genesis_whose_checkpoint_signs_holds_one_seal_over_its_credit_before_the_checkpoint() {
    let dir = scratch_dir("genesis-sealed-signed");
    let node = TestSequencer::start(&dir, 1024);
    node.submit(Command::Tick).await;
    node.stop().await;
    let entries = log_entries(&dir);
    let credit = entries.iter().find_map(|entry| match entry {
        LogEntry::Command(c) if crate::sequencer::genesis::is_genesis_credit(&c.sequenced.cmd) => Some(c.sequenced.seq),
        _ => None,
    });
    let credit = credit.expect("the genesis credit");
    let at = entries.iter().position(|entry| matches!(entry, LogEntry::Command(c) if c.sequenced.seq == credit));
    let after: Vec<&LogEntry> = entries[at.unwrap() + 1..]
        .iter()
        .take_while(|entry| !matches!(entry, LogEntry::Command(_)))
        .filter(|entry| matches!(entry, LogEntry::Pq(_) | LogEntry::Checkpoint(_)))
        .collect();
    let sealed_then_checkpointed = matches!(
        after[..],
        [LogEntry::Pq(seal), LogEntry::Checkpoint(checkpoint)] if seal.seq == credit && checkpoint.seq == credit
    );
    assert!(sealed_then_checkpointed, "one seal over the credit, then its checkpoint: {after:?}");
}
