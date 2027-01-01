//! A new key's start after the outgoing operator failed between the vault taking a rebuilt link and taking the
//! checkpoint over it. The takeover's cut ends the copy at the link's command, with the links it keeps after it. The
//! new key's start keeps that copy whole and replays it, and its commands after the links stand at a restart. A replay
//! that holds both keys to their ML-DSA identities takes the link as the outgoing key's last seal.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use engine_core::command::Command;
use engine_core::types::AccountId;
use tokio::sync::{broadcast, mpsc};

use super::hold_back::{Node, config};
use super::interval::{CAP, capped};
use super::rebuild::{rebuilt, withhold};
use super::replaced::signed;
use crate::checkpoints::{AcceptedCheckpoint, Registry, SignerHistory, Takeover};
use crate::log::journal::frontier::{
    Anchors, Own, OwnJournal, ReadEnd, TailUnauthenticated, authenticate_end, recover_tail,
};
use crate::log::{Checkpoint, CheckpointDomain, CheckpointParent, LogEntry, ReplayWorkers, SealChecks};
use crate::sequencer::{Expected, Identities, ReplayedLog, Sequencer, SequencerConfig, replay_path_expecting};
use crate::tee::EnclaveKey;
use crate::test_support::{copy_dir, log_entries, sample_around, scratch_dir};

/// A new key's start from a rebuilt link: the cut keeps the link's command, then both links in order, the new key's
/// walk and replay take that end, its commands follow, and its restart cuts nothing. Every replay that expects the
/// outgoing key's identity takes the link as that key's seal on its last command, which a copy without the link
/// refuses.
#[test]
fn a_new_key_starts_from_a_rebuilt_link_and_keeps_its_commands_at_a_restart() {
    let mut node = capped(Node::new("takeover-link"));
    withhold(&mut node, 2 * CAP + 2, CAP);
    let links = rebuilt(&mut node);
    // The checkpoint over the last link, which the vault never takes, and a command after it.
    node.seq.sequence(Command::Tick).unwrap().unwrap();
    node.seq.checkpoint().unwrap();
    node.seq.sequence(Command::Tick).unwrap().unwrap();
    node.seq.flush().unwrap();
    let Node { seq, dir, clock, .. } = node;
    let domain = CheckpointDomain { chain_id: seq.chain_id, vault: seq.vault };
    drop(seq);
    let link = links.last().unwrap().checkpoint.clone();
    let (outgoing, new) = (EnclaveKey::test_key(), Arc::new(EnclaveKey::generate()));
    let anchors = anchors(&link);
    let journal = new.journal_mac_key();
    let own = Own { key: &journal, signer: AccountId(new.address()), pq: new.pq_public_key(), domain };

    // Before the cut, the link stands after later commands, binds none of them, and anchors nothing.
    let uncut = scratch_dir("takeover-link-uncut");
    copy_dir(&dir, &uncut);
    let refused = recover_tail(&uncut, &own, &anchors).expect_err("no anchor in the uncut copy");
    assert!(refused.is::<TailUnauthenticated>(), "{refused:#}");

    // The takeover's cut, as a start under the new key runs it once the vault names that key.
    let to = Takeover { seq: link.seq, root: link.root.clone(), signer: AccountId(new.address()) };
    crate::standby::keep_rollback(&dir, &to).unwrap();
    crate::standby::cut_marked(&dir, &to).unwrap();
    // The cut keeps the command at the link's seq and the entries after it that every copy holds, then the links.
    let entries = log_entries(&dir);
    let [.., LogEntry::Link(first), LogEntry::Link(last)] = &entries[..] else { panic!("the cut ends in the links") };
    let kept = [&first.work.checkpoint, &last.work.checkpoint];
    assert_eq!(kept, [&links[0].checkpoint, &link], "both links, in order, at the end");
    let at_seq = |entries: &[LogEntry]| {
        let at = entries.iter().position(|entry| matches!(entry, LogEntry::Command(c) if c.sequenced.seq == link.seq));
        let after = entries[at.expect("the link's command") + 1..].iter();
        after
            .take_while(|entry| !matches!(entry, LogEntry::Command(_) | LogEntry::Link(_)))
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        at_seq(&entries),
        at_seq(&log_entries(&uncut)),
        "the entries at the link's seq, as every copy holds them"
    );
    let tip = entries.iter().rev().find_map(|entry| match entry {
        LogEntry::Command(command) => Some(command.sequenced.seq),
        _ => None,
    });
    assert_eq!(tip, Some(link.seq), "no command after the link's");
    assert!(!dir.join("takeover.json").exists(), "the cut ran to its end");
    let rollback = crate::standby::pending_rollback(&dir).unwrap().expect("the cut drops commands");
    assert_eq!(crate::standby::rollback_standing(&dir, &rollback).unwrap(), crate::standby::Standing::Stands);

    // The new key's start: its walk keeps the copy whole, and its replay ends where the link authenticates the read.
    assert_eq!(recover_tail(&dir, &own, &anchors).unwrap(), None, "nothing past the link to cut");
    let parent = CheckpointParent { has_checkpoint: true, seq: link.seq, root: link.root.parse().unwrap() };
    let log = recovered(&dir, &entries, (&new, &outgoing), parent, domain);
    authenticate_end(&read_end(&log), &own, &anchors).expect("the read ends at the link");
    let anchor = log.replayed.recovery_anchor_work.as_ref().map(|work| &work.checkpoint);
    assert_eq!(anchor, Some(&link), "the recovery anchors on the link's signed checkpoint");
    let (sink, _queued) = mpsc::channel(64);
    let cfg = SequencerConfig {
        checkpoint_parent: parent,
        checkpoint_max_interval: Some(CAP),
        checkpoint_every: u64::MAX,
        ..config(&dir, &clock, sink, Registry::default(), None)
    };
    let (withdrawals, _signed) = mpsc::unbounded_channel();
    let mut seq = Sequencer::recover_from(log, cfg, new.clone(), broadcast::channel(16).0, withdrawals).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    for _ in 0..3 {
        seq.sequence(Command::Tick).unwrap().unwrap();
    }
    seq.flush().unwrap();
    let tip = seq.last_seq().unwrap();
    drop(seq);

    // The restart keeps the new key's commands: its walk starts at the link and verifies its own MACs after it.
    assert_eq!(recover_tail(&dir, &own, &anchors).unwrap(), None, "the new key's commands stand");
    let log = recovered(&dir, &log_entries(&dir), (&new, &outgoing), parent, domain);
    authenticate_end(&read_end(&log), &own, &anchors).expect("the read ends at the new key's MAC");
    assert_eq!(log.replayed.engine.last_seq(), Some(tip));

    // A replay holding both keys to their identities takes the link as the outgoing key's last seal.
    let identities: Identities = BTreeMap::from([
        (AccountId(outgoing.address()), Expected::Key(outgoing.pq_public_key().clone())),
        (AccountId(new.address()), Expected::Key(new.pq_public_key().clone())),
    ]);
    let every = SealChecks::Every(ReplayWorkers::available());
    replay_path_expecting(&dir, Some(domain), None, every, &identities).expect("the link covers the outgoing run");
    let unlinked = scratch_dir("takeover-link-unlinked");
    copy_dir(&dir, &unlinked);
    let lines = crate::log::truncate::link_lines(&unlinked, link.seq, &link.root).unwrap().unwrap();
    drop_line(&unlinked, lines.last().unwrap());
    // A `pq` seal of the outgoing key right after the link's command, if a batch ended there, goes too: the link is
    // then all that could end the run.
    drop_lines(&unlinked, |line| matches!(serde_json::from_str(line), Ok(LogEntry::Pq(seal)) if seal.seq == link.seq));
    let refused = replay_path_expecting(&unlinked, Some(domain), None, SealChecks::RunEnds, &identities);
    let refused = refused.err().expect("a copy without the link leaves the outgoing run unsealed");
    assert!(format!("{refused:#}").contains("no pq seal on its last command"), "{refused:#}");
}

/// A new key starts from a link where the cut keeps a checkpoint entry at the link's seq and root after the link's
/// command. The outgoing key, A, signed that entry, and a promoted key, B, signed the link again, and the vault took B's
/// copy. The vault's records also leave out A's checkpoint at the anchor, as they leave out one that a promotion's chain
/// passes over. The new key's walk cuts nothing and its replay anchors on B's link, past which the log goes on. Its
/// restart keeps its commands.
#[test]
fn a_new_key_starts_from_a_link_beside_a_checkpoint_the_vault_replaced() {
    let mut node = capped(Node::new("takeover-link-replaced"));
    let skipped = node.anchor.clone();
    withhold(&mut node, 2 * CAP + 2, CAP);
    let link = rebuilt(&mut node).pop().unwrap();
    node.seq.sequence(Command::Tick).unwrap().unwrap();
    node.seq.flush().unwrap();
    let Node { seq, dir, clock, .. } = node;
    let domain = CheckpointDomain { chain_id: seq.chain_id, vault: seq.vault };
    drop(seq);
    let (outgoing, promoted, new) = (EnclaveKey::test_key(), EnclaveKey::generate(), Arc::new(EnclaveKey::generate()));
    let again = crate::checkpoints::Work { checkpoint: signed(&link.checkpoint, &promoted, domain), ..link.clone() };
    let again = crate::log::LinkEntry::sign(again, &promoted).unwrap();
    // A's entry goes right after the link's command, where A's gate logged it, and B's link at the log's end.
    let line = |entry: LogEntry| serde_json::to_string(&entry).unwrap();
    let (entry, copy) = (line(LogEntry::Checkpoint(link.checkpoint.clone())), line(LogEntry::Link(again.clone())));
    let command = |text: &str| matches!(serde_json::from_str(text), Ok(LogEntry::Command(c)) if c.sequenced.seq == link.checkpoint.seq);
    edit_lines(&dir, |lines| {
        let at = lines.iter().position(|text| command(text))?;
        lines.insert(at + 1, entry.clone());
        Some(())
    });
    edit_lines(&dir, |lines| (lines.last().is_some_and(|text| !text.is_empty())).then(|| lines.push(copy.clone())));

    let to =
        Takeover { seq: link.checkpoint.seq, root: link.checkpoint.root.clone(), signer: AccountId(new.address()) };
    crate::standby::keep_rollback(&dir, &to).unwrap();
    crate::standby::cut_marked(&dir, &to).unwrap();
    let entries = log_entries(&dir);
    assert!(entries.contains(&LogEntry::Checkpoint(link.checkpoint.clone())), "A's entry, kept after its command");
    assert_eq!(entries.last(), Some(&LogEntry::Link(again.clone())), "B's link ends the log");
    let journal = new.journal_mac_key();
    let own = Own { key: &journal, signer: AccountId(new.address()), pq: new.pq_public_key(), domain };
    let anchors = anchors(&link.checkpoint);
    assert_eq!(recover_tail(&dir, &own, &anchors).unwrap(), None, "the link stands past A's entry");

    // The vault took A's checkpoints and links through the link's seq but the two left out, in epoch 1, and B's link.
    let (a, b, c) = (AccountId(outgoing.address()), AccountId(promoted.address()), AccountId(new.address()));
    let records = |entries: &[LogEntry]| {
        let checkpoints = entries.iter().filter_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
            LogEntry::Link(link) => Some(&link.work.checkpoint),
            _ => None,
        });
        let accepted = checkpoints.filter_map(|checkpoint| {
            let signer: AccountId = checkpoint.signer.parse().unwrap();
            let kept = checkpoint.seq <= link.checkpoint.seq && *checkpoint != skipped;
            let epoch = match signer {
                _ if !kept || (signer == a && checkpoint.seq == link.checkpoint.seq) => return None,
                _ if signer == b => 2,
                _ => 1,
            };
            let root = checkpoint.root.clone();
            Some(AcceptedCheckpoint { seq: checkpoint.seq, root, signer, signer_epoch: epoch })
        });
        (accepted.collect(), BTreeMap::from([(1, a), (2, b), (3, c)]))
    };
    let parent = CheckpointParent {
        has_checkpoint: true,
        seq: link.checkpoint.seq,
        root: link.checkpoint.root.parse().unwrap(),
    };
    let log = recovered_under(&dir, &new, parent, domain, records(&entries)).expect("the log goes on past A's");
    authenticate_end(&read_end(&log), &own, &anchors).expect("the read ends at B's link");
    let anchor = log.replayed.recovery_anchor_work.as_ref().map(|work| &work.checkpoint);
    assert_eq!(anchor, Some(&again.work.checkpoint), "the recovery anchors on B's link");
    let (sink, _queued) = mpsc::channel(64);
    let cfg = SequencerConfig {
        checkpoint_parent: parent,
        checkpoint_max_interval: Some(CAP),
        checkpoint_every: u64::MAX,
        ..config(&dir, &clock, sink, Registry::default(), None)
    };
    let (withdrawals, _signed) = mpsc::unbounded_channel();
    let mut seq = Sequencer::recover_from(log, cfg, new.clone(), broadcast::channel(16).0, withdrawals).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    for _ in 0..3 {
        seq.sequence(Command::Tick).unwrap().unwrap();
    }
    seq.flush().unwrap();
    let tip = seq.last_seq().unwrap();
    drop(seq);

    // The restart's walk starts at A's entry, where the seal chain restarts, and verifies the new key's MACs.
    assert_eq!(recover_tail(&dir, &own, &anchors).unwrap(), None, "the new key's commands stand");
    let log = recovered_under(&dir, &new, parent, domain, records(&log_entries(&dir))).unwrap();
    authenticate_end(&read_end(&log), &own, &anchors).expect("the read ends at the new key's MAC");
    assert_eq!(log.replayed.engine.last_seq(), Some(tip));
}

/// A cut a crash interrupted is finished from its marker, which carries the links: before the truncation, after it with
/// the last link's line torn, and after the links went back but before the marker went.
#[test]
fn an_interrupted_cut_to_a_link_is_finished_from_its_marker() {
    let mut node = capped(Node::new("takeover-link-crash"));
    withhold(&mut node, 2 * CAP + 2, CAP);
    let link = rebuilt(&mut node).pop().unwrap().checkpoint;
    node.seq.sequence(Command::Tick).unwrap().unwrap();
    node.seq.flush().unwrap();
    let Node { seq, dir, .. } = node;
    drop(seq);
    let to = Takeover { seq: link.seq, root: link.root.clone(), signer: AccountId([0x11; 20]) };
    let lines = crate::log::truncate::link_lines(&dir, link.seq, &link.root).unwrap().expect("the links");
    let line = lines.last().unwrap().clone();
    let whole = scratch_dir("takeover-link-crash-whole");
    copy_dir(&dir, &whole);
    crate::standby::cut_marked(&dir, &to).unwrap();
    let cut = log_entries(&dir);

    let marker = serde_json::json!({ "seq": to.seq, "root": to.root, "signer": to.signer, "links": lines });
    let interrupted = |label: &str, from: &Path, damage: &dyn Fn(&Path)| {
        let copy = scratch_dir(label);
        copy_dir(from, &copy);
        std::fs::write(copy.join("takeover.json"), marker.to_string()).unwrap();
        damage(&copy);
        crate::standby::finish_cut(&copy).unwrap();
        assert_eq!(log_entries(&copy), cut, "{label}");
        assert!(!copy.join("takeover.json").exists(), "{label}: the marker outlived its cut");
    };
    interrupted("takeover-link-crash-before", &whole, &|_| {});
    interrupted("takeover-link-crash-torn", &dir, &|copy| {
        drop_line(copy, &line);
        let (_, newest) = crate::log::list_segments(copy).unwrap().pop().unwrap();
        let mut file = std::fs::OpenOptions::new().append(true).open(newest).unwrap();
        std::io::Write::write_all(&mut file, &line.as_bytes()[..line.len() / 2]).unwrap();
    });
    interrupted("takeover-link-crash-after", &dir, &|_| {});
}

/// The cut keeps the chain of links the vault took up to its target, and no others. A cut to the first of two links
/// keeps it alone, and a target at a link's seq with another root is no link the log holds. A standby's takeover resumes from
/// the newest checkpoint of its copy that extends the vault's link. That is the checkpoint over the link when the copy
/// holds it, and else the link, which the standby's cut then keeps after its command. From the checkpoint over the
/// link, the new key's start then cuts back to the link.
#[test]
fn the_cut_keeps_the_links_up_to_its_target_and_a_standby_resumes_from_the_link() {
    let mut node = capped(Node::new("takeover-link-lines"));
    withhold(&mut node, 2 * CAP + 2, CAP);
    let links = rebuilt(&mut node);
    // A copy taken once the links are logged, before the next command's checkpoint over the last of them.
    node.seq.flush().unwrap();
    let unsigned = scratch_dir("takeover-link-lines-unsigned");
    copy_dir(&node.dir, &unsigned);
    node.seq.sequence(Command::Tick).unwrap().unwrap();
    node.seq.checkpoint().unwrap();
    node.seq.sequence(Command::Tick).unwrap().unwrap();
    node.seq.flush().unwrap();
    let Node { seq, dir, .. } = node;
    drop(seq);
    let (first, last) = (&links[0].checkpoint, &links[1].checkpoint);
    let kept = |at: &Checkpoint, root: &str| {
        let lines = crate::log::truncate::link_lines(&dir, at.seq, root).unwrap()?;
        let seqs = lines.iter().map(|line| match serde_json::from_str(line).unwrap() {
            LogEntry::Link(link) => link.work.checkpoint.seq,
            entry => panic!("a link line holds {entry:?}"),
        });
        Some(seqs.collect::<Vec<_>>())
    };
    assert_eq!(kept(first, &first.root), Some(vec![first.seq]), "a link past the target is left out");
    assert_eq!(kept(last, &last.root), Some(vec![first.seq, last.seq]), "both, in order");
    assert_eq!(kept(last, &first.root), None, "a target at the link's seq with another root");

    let outgoing = AccountId(EnclaveKey::test_key().address());
    let to = Takeover { seq: last.seq, root: last.root.clone(), signer: outgoing };
    let over = crate::standby::resume_checkpoint(&dir, &to).unwrap();
    assert!(over.0 > last.seq, "the checkpoint over the link, which the copy holds");
    assert_eq!(crate::standby::resume_checkpoint(&unsigned, &to).unwrap().0, last.seq, "the link itself");
    crate::standby::keep_rollback(&unsigned, &to).unwrap();
    crate::standby::cut_marked(&unsigned, &to).unwrap();
    let entries = log_entries(&unsigned);
    assert!(matches!(entries.last(), Some(LogEntry::Link(link)) if link.work.checkpoint == *last), "the link ends it");

    // A standby's cut to the checkpoint over the link, then the new key's start's cut back to the link, whose
    // rollback runs to the later end of the two.
    let (at, root) = over;
    let standby = Takeover { seq: at, root, signer: outgoing };
    crate::standby::keep_rollback(&dir, &standby).unwrap();
    crate::standby::cut_marked(&dir, &standby).unwrap();
    let first_end = crate::standby::pending_rollback(&dir).unwrap().expect("the standby's cut drops commands").to_ms;
    assert!(matches!(log_entries(&dir).last(), Some(LogEntry::Checkpoint(held)) if held.seq == at));
    crate::standby::keep_rollback(&dir, &to).unwrap();
    crate::standby::cut_marked(&dir, &to).unwrap();
    let rollback = crate::standby::pending_rollback(&dir).unwrap().expect("the start's cut drops commands");
    assert_eq!((rollback.checkpoint_seq, rollback.to_ms), (last.seq, first_end), "the link, to the later end");
    let entries = log_entries(&dir);
    assert!(matches!(entries.last(), Some(LogEntry::Link(link)) if link.work.checkpoint == *last), "the link ends it");
}

/// The cut keeps only the chain of links the vault took. A link at the target's seq and root that another key signed
/// later, as a promoted key's rebuild of it, stands in the chain in place of the earlier one. A link at an earlier seq
/// with another root than the chain's parent names stays out.
#[test]
fn the_cut_keeps_only_the_chain_of_links_the_vault_took() {
    let mut node = capped(Node::new("takeover-link-chain"));
    withhold(&mut node, 2 * CAP + 2, CAP);
    let links = rebuilt(&mut node);
    let (first, last) = (links[0].clone(), links[1].clone());
    let off = crate::checkpoints::Work {
        checkpoint: Checkpoint { root: format!("0x{}", hex::encode([7; 32])), ..first.checkpoint.clone() },
        ..first.clone()
    };
    let key = EnclaveKey::generate();
    let domain = CheckpointDomain { chain_id: node.seq.chain_id, vault: node.seq.vault };
    // Another key's copy of each, its checkpoint signed by that key too.
    let sign = |work: crate::checkpoints::Work| {
        let work = crate::checkpoints::Work { checkpoint: signed(&work.checkpoint, &key, domain), ..work };
        let entry = crate::log::LinkEntry::sign(work, &key).unwrap();
        entry.verify(None).expect("both halves under the key the entry carries");
        crate::checkpoints::signature::verify_domain(&entry.work.checkpoint, domain).expect("the key's checkpoint");
        entry
    };
    let again = sign(last.clone());
    node.seq.record(LogEntry::Link(sign(off))).unwrap();
    node.seq.record(LogEntry::Link(again.clone())).unwrap();
    node.seq.flush().unwrap();
    let Node { seq, dir, .. } = node;
    drop(seq);
    let lines = crate::log::truncate::link_lines(&dir, last.checkpoint.seq, &last.checkpoint.root).unwrap().unwrap();
    let kept: Vec<LogEntry> = lines.iter().map(|line| serde_json::from_str(line).unwrap()).collect();
    let [LogEntry::Link(on), LogEntry::Link(at)] = &kept[..] else { panic!("two links: {kept:?}") };
    assert_eq!(on.work.checkpoint, first.checkpoint, "the parent the chain names, not the link beside it");
    assert_eq!(*at, again, "the later signing of the link at the target");
    assert_eq!(at.work.checkpoint.signer.parse::<AccountId>().unwrap(), AccountId(key.address()), "the other key's");
}

// ── Helpers ──

/// The vault's checkpoint at `link` as a start names it.
fn anchors(link: &Checkpoint) -> Anchors {
    let checkpoints = vec![(link.seq, link.root.parse().unwrap())];
    Anchors { checkpoints, named: Some(link.seq), ..Anchors::default() }
}

/// The log in `dir`, holding `entries`, replayed as the start of `new`, the vault's signer in epoch 2, recovers it from
/// `parent`: the vault took `outgoing`'s checkpoints and links through `parent` in epoch 1.
fn recovered(
    dir: &Path,
    entries: &[LogEntry],
    (new, outgoing): (&EnclaveKey, &EnclaveKey),
    parent: CheckpointParent,
    domain: CheckpointDomain,
) -> ReplayedLog {
    let old = AccountId(outgoing.address());
    let accepted = |checkpoint: &Checkpoint| AcceptedCheckpoint {
        seq: checkpoint.seq,
        root: checkpoint.root.clone(),
        signer: old,
        signer_epoch: 1,
    };
    let checkpoints = entries.iter().filter_map(|entry| match entry {
        LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
        LogEntry::Link(link) => Some(&link.work.checkpoint),
        _ => None,
    });
    let checkpoints = checkpoints.filter(|checkpoint| checkpoint.seq <= parent.seq).map(accepted).collect();
    let epochs = BTreeMap::from([(1, old), (2, AccountId(new.address()))]);
    recovered_under(dir, new, parent, domain, (checkpoints, epochs)).unwrap()
}

/// The log in `dir` replayed as the start of `new`, the vault's signer, which recovers it from `parent`. The vault's
/// records are `checkpoints`, and its signers by epoch are `epochs`.
/// Error cases:
/// - the replay refuses the log
fn recovered_under(
    dir: &Path,
    new: &EnclaveKey,
    parent: CheckpointParent,
    domain: CheckpointDomain,
    (checkpoints, epochs): (Vec<AcceptedCheckpoint>, BTreeMap<u64, AccountId>),
) -> anyhow::Result<ReplayedLog> {
    let ours = AccountId(new.address());
    let journal = OwnJournal {
        key: new.journal_mac_key(),
        domain,
        signer: ours,
        ends: Vec::new(),
        anchored: vec![(parent.seq, parent.root)],
    };
    let history = SignerHistory {
        checkpoints,
        epochs,
        own_pq: Some(new.pq_public_key().clone()),
        own_journal: Some(Box::new(journal)),
    };
    let workers = ReplayWorkers::available();
    Sequencer::read_log_with_authorities(
        dir,
        Some(domain),
        Some(ours),
        Some(parent),
        history,
        |_| {},
        None,
        None,
        None,
        workers,
    )
}

/// Where `log`'s replay ended, as a start checks it.
fn read_end(log: &ReplayedLog) -> ReadEnd<'_> {
    let origin = &log.replayed.origin;
    ReadEnd { tail: origin.tail(), end: origin.end(), lines: log.log.lines(), broken: origin.journal_broken() }
}

/// Removes the line `line` from the log in `dir`, its listing going with it, as a host's copy that lacks it holds it.
fn drop_line(dir: &Path, line: &str) {
    drop_lines(dir, |held| held == line);
}

/// Removes every line of the log in `dir` that `dropped` picks, its segment's listing going with it.
fn drop_lines(dir: &Path, dropped: impl Fn(&str) -> bool) {
    for (_, path) in crate::log::list_segments(dir).unwrap() {
        let text = std::fs::read_to_string(&path).unwrap();
        let kept: String = text.lines().filter(|line| !dropped(line)).map(|line| format!("{line}\n")).collect();
        if kept != text {
            std::fs::write(&path, kept).unwrap();
            let manifest = crate::log::Manifest::load(dir).unwrap();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let listings = manifest.segments.iter().filter(|listed| listed.file != name);
            let text: String = listings.map(|listed| serde_json::to_string(&listed).unwrap() + "\n").collect();
            std::fs::write(dir.join(crate::log::MANIFEST), text).unwrap();
        }
    }
}

/// Edits the lines of the log in `dir`'s segments with `edit`, which changes a segment's lines where it returns `Some`.
/// A segment it changes loses its listing, as `drop_lines` leaves it.
fn edit_lines(dir: &Path, edit: impl Fn(&mut Vec<String>) -> Option<()>) {
    let segments = crate::log::list_segments(dir).unwrap();
    for (_, path) in segments.iter().rev() {
        let text = std::fs::read_to_string(path).unwrap();
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        if edit(&mut lines).is_some() {
            std::fs::write(path, lines.join("\n") + "\n").unwrap();
            let manifest = crate::log::Manifest::load(dir).unwrap();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let listings = manifest.segments.iter().filter(|listed| listed.file != name);
            let text: String = listings.map(|listed| serde_json::to_string(&listed).unwrap() + "\n").collect();
            std::fs::write(dir.join(crate::log::MANIFEST), text).unwrap();
            return;
        }
    }
}
