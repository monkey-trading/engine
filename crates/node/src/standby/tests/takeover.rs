//! A follower of the outgoing operator follows a takeover's new key: the new key's first start keeps the operator's
//! last MAC, which ends every follower's copy as it ends the operator's log, so the new log repeats the copy's tail and
//! extends it.

use super::*;
use crate::log::command_seal::command_link;
use crate::log::journal::frontier::{Anchors, Own, recover_tail};

#[tokio::test]
async fn a_follower_whose_copy_ends_on_the_outgoing_operators_mac_follows_the_new_key() {
    let operator = scratch_dir("takeover-follow-operator");
    ticks(&operator, 6).await;
    let copy = scratch_dir("takeover-follow-copy");
    copy_log(&operator, &copy);
    assert!(matches!(log_entries(&copy).last(), Some(LogEntry::Mac(_))), "the copy ends on the operator's MAC");
    // The new key's first start on the operator's log, anchored at its last checkpoint, which the vault holds.
    let vault = log_entries(&operator).into_iter().rev().find_map(|entry| match entry {
        LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
        _ => None,
    });
    let vault = vault.expect("the operator's last checkpoint");
    let new = EnclaveKey::generate();
    let journal = new.journal_mac_key();
    let own = Own { key: &journal, signer: AccountId(new.address()), pq: new.pq_public_key(), domain: DOMAIN };
    let checkpoints = vec![(vault.seq, vault.root.parse().unwrap())];
    let anchors = Anchors { checkpoints, named: Some(vault.seq), ..Anchors::default() };
    assert_eq!(recover_tail(&operator, &own, &anchors).unwrap(), None, "the start cut nothing");
    append_command(&operator, &new);
    // The follower takes the new key's log from its copy's last command on: a repeat of its tail, then the new command.
    let (_writer, mut chain) = open_copy(&copy, 100, Chain::new(DOMAIN, enclave())).unwrap();
    chain.admit(AccountId(new.address()));
    chain.begin();
    let resume = Offset::start_of(chain.resume_seq());
    let mut at = None;
    for entry in log_entries(&operator) {
        let offset = crate::log::offset_of(at, &entry).unwrap();
        at = Some(offset);
        if offset >= resume {
            chain.check(offset, &entry).unwrap_or_else(|rollback| panic!("the follower refused {offset}: {rollback}"));
        }
    }
    assert!(chain.confirmed(), "the new key's log repeated the copy's tail");
}

/// Appends to the log in `dir` the next command, sealed by `key` over the link the log's chain gives it.
fn append_command(dir: &std::path::Path, key: &EnclaveKey) {
    use std::io::Write as _;
    let entries = log_entries(dir);
    let replayed = crate::sequencer::replay(&entries).expect("the log replays");
    let last = entries.iter().rev().find_map(|entry| match entry {
        LogEntry::Command(command) => Some(command.sequenced.clone()),
        _ => None,
    });
    let last = last.expect("a command");
    let mut next = CommandEntry {
        sequenced: Sequenced { seq: last.seq + 1, ts: last.ts + 1, cmd: Command::Tick },
        events: Some(Vec::new()),
        seal: None,
    };
    next.seal = Some(key.seal_command(DOMAIN, command_link(replayed.origin.link, &next).unwrap()));
    let newest = crate::log::list_segments(dir).unwrap().pop().expect("a segment").1;
    let mut file = std::fs::OpenOptions::new().append(true).open(newest).unwrap();
    writeln!(file, "{}", serde_json::to_string(&LogEntry::Command(next)).unwrap()).unwrap();
}
