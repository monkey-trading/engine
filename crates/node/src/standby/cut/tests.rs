use super::*;

/// A marker that is there but cannot be read stops the open rather than reading as none, which would
/// let the copy grow under a cut that a later read would finish.
#[test]
fn a_marker_that_cannot_be_read_is_not_taken_for_none() {
    let dir = crate::test_support::scratch_dir("cut-unreadable-marker");
    std::fs::create_dir_all(dir.join("takeover.json")).unwrap();
    let refused = finish(&dir).expect_err("an unreadable marker read as none");
    assert!(format!("{refused:#}").contains("reading the interrupted takeover marker"), "{refused:#}");
    assert!(finish(&crate::test_support::scratch_dir("cut-no-marker")).is_ok(), "no marker refused the open");
}

/// A promotion's cut back to a seal keeps every entry at its seq, the seal among them, drops the first command
/// after it and everything later, leaves a log that opens, and finishes from its marker after a crash.
#[tokio::test]
async fn a_cut_to_a_seal_keeps_the_seals_seq_and_drops_the_rest() {
    use crate::log::LogEntry;
    use crate::test_support::log_entries;
    let dir = crate::test_support::scratch_dir("cut-to-seal");
    sealed_ticks(&dir, 6).await;
    let entries = log_entries(&dir);
    // A seal no command separates from its command, with commands after it.
    let mut last = None;
    let mut clean = Vec::new();
    for entry in &entries {
        match entry {
            LogEntry::Command(command) => last = Some(command.sequenced.seq),
            LogEntry::Pq(seal) if Some(seal.seq) == last => clean.push(seal.seq),
            _ => {}
        }
    }
    let to = *clean.iter().rev().nth(1).expect("two clean seals");
    assert!(to < last.unwrap(), "commands follow the seal");
    std::fs::write(dir.join("sealed-cut.json"), to.to_string()).unwrap();
    finish(&dir).unwrap();
    assert!(!dir.join("sealed-cut.json").exists(), "the marker is removed once the cut is done");
    let cut = log_entries(&dir);
    let kept: Vec<_> = entries.iter().take(cut.len()).collect();
    assert_eq!(cut.iter().collect::<Vec<_>>(), kept, "the cut keeps the log before it as it was");
    let commands = cut.iter().filter_map(|entry| match entry {
        LogEntry::Command(command) => Some(command.sequenced.seq),
        _ => None,
    });
    assert_eq!(commands.max(), Some(to), "the cut drops every command after the seal's");
    assert!(cut.iter().any(|entry| matches!(entry, LogEntry::Pq(seal) if seal.seq == to)), "the seal stays");
    let next = &entries[cut.len()];
    assert!(matches!(next, LogEntry::Command(command) if command.sequenced.seq == to + 1), "{next:?}");
    cut_to_seal(&dir, to).unwrap();
    assert_eq!(log_entries(&dir), cut, "a second cut changes nothing");
    crate::log::SegmentedLog::open(&dir, |_| Ok(())).expect("the cut log opens");
}

/// A provisional tail over more segments than the newest three, as a copy of a command a segment holds, is read
/// back to its signer's clean seal.
#[tokio::test]
async fn a_provisional_tail_over_many_segments_is_read_back_to_its_seal() {
    use crate::log::LogEntry;
    use crate::test_support::log_entries;
    let dir = crate::test_support::scratch_dir("cut-provisional-many");
    sealed_ticks(&dir, 2).await;
    let clean = log_entries(&dir).iter().rev().find_map(|entry| match entry {
        LogEntry::Command(command) => Some(command.sequenced.seq),
        _ => None,
    });
    for _ in 0..5 {
        crate::test_support::forge_command(&dir);
    }
    // The same entries, a segment a command.
    let split = crate::test_support::scratch_dir("cut-provisional-many-split");
    std::fs::create_dir_all(&split).unwrap();
    let mut segment: Option<(u64, String)> = None;
    for entry in log_entries(&dir) {
        if let LogEntry::Command(command) = &entry {
            if let Some((first, lines)) = segment.take() {
                std::fs::write(split.join(crate::log::segment_name(first)), lines).unwrap();
            }
            segment = Some((command.sequenced.seq, String::new()));
        }
        let (_, lines) = segment.as_mut().expect("the log starts with a command");
        lines.push_str(&(serde_json::to_string(&entry).unwrap() + "\n"));
    }
    let (first, lines) = segment.unwrap();
    std::fs::write(split.join(crate::log::segment_name(first)), lines).unwrap();
    let found = provisional_from(&split, AccountId([9; 20])).unwrap().map(|(seq, _)| seq);
    assert_eq!(found, clean, "the seal five segments back");
}

/// The operator in effect's own tip is read from the copy's newest segment alone: no earlier segment is read, as
/// one that cannot be read shows, however far back a read for another signer's seal would go.
#[tokio::test]
async fn the_operator_in_effects_own_tip_is_read_from_the_newest_segment_alone() {
    let dir = crate::test_support::scratch_dir("cut-provisional-own-tip");
    sealed_ticks(&dir, 4).await;
    // No seal is left for a read back to stop at.
    crate::test_support::strip_seals(&dir);
    let segments = crate::log::list_segments(&dir).unwrap();
    assert!(segments.len() > 1, "the copy holds earlier segments");
    // Each earlier segment is a directory in place of its file, which no read gets through.
    for (_, path) in &segments[..segments.len() - 1] {
        std::fs::remove_file(path).unwrap();
        std::fs::create_dir(path).unwrap();
    }
    let sealer = AccountId(crate::tee::EnclaveKey::test_key().address());
    assert_eq!(provisional_from(&dir, sealer).unwrap(), None, "the operator in effect's own tip");
    assert!(provisional_from(&dir, AccountId([9; 20])).is_err(), "another signer's tip reads back");
}

/// What a read for a provisional tail found is kept by the copy's end and the operator in effect: a retry on the
/// copy unchanged reads nothing again, while another operator, or a copy whose end moved, is read afresh.
#[tokio::test]
async fn a_scan_of_an_unchanged_copy_is_not_read_again() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = crate::test_support::scratch_dir("cut-provisional-scan");
    sealed_ticks(&dir, 4).await;
    let clean = crate::test_support::log_entries(&dir).iter().rev().find_map(|entry| match entry {
        LogEntry::Command(command) => Some(command.sequenced.seq),
        _ => None,
    });
    crate::test_support::forge_command(&dir);
    let other = AccountId([9; 20]);
    let mut scan = ProvisionalScan::default();
    let of = |scan: &mut ProvisionalScan, by| scan.cut(&dir, by, None, || false);
    assert_eq!(of(&mut scan, other), clean, "another signer's tail past its seal");
    // From here on no segment can be read, but each can be listed and its length read.
    let readable = |mode| {
        for (_, path) in crate::log::list_segments(&dir).unwrap() {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
    };
    readable(0o000);
    assert_eq!(of(&mut scan, other), clean, "kept for the copy's end");
    assert_eq!(of(&mut ProvisionalScan::default(), other), None, "a fresh read fails");
    assert_eq!(of(&mut scan, AccountId([8; 20])), None, "another operator's is read afresh");
    readable(0o644);
    crate::test_support::forge_command(&dir);
    readable(0o000);
    assert_eq!(of(&mut scan, other), None, "a copy whose end moved is read afresh");
    readable(0o644);
}

/// A provisional cut stands no lower than the last clean seal the follower took from its operator: a host that took
/// the copy's seals after an earlier one out of its disk, so a read finds the earlier one, cuts nothing below the
/// seal the live replica verified, or the standby's chain took (`standby_cut`), and the rollback pages; and a tail
/// this node's own, a replaced operator's acknowledged commands, is never cut.
#[tokio::test]
async fn a_cut_holds_to_the_seal_its_follower_took_and_never_to_this_nodes_own_tail() {
    use crate::log::LogEntry;
    let dir = crate::test_support::scratch_dir("cut-provisional-verified");
    sealed_ticks(&dir, 6).await;
    crate::test_support::forge_command(&dir);
    let (sealer, other) = (AccountId(crate::tee::EnclaveKey::test_key().address()), AccountId([9; 20]));
    let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };
    // What the follower took before the host's change: the replica's verified clean seal, and the standby's chain.
    let replica = super::super::Follower::open(&dir, 1024, domain, sealer, [sealer].into(), None, |_| {}).unwrap();
    let verified = replica.replica().clean().map(|clean| clean.seq);
    drop(replica);
    let (_writer, chain) = super::super::open_copy(&dir, 1024, super::super::Chain::new(domain, sealer)).unwrap();
    assert_eq!(chain.clean(), verified, "the chain took the replica's clean seal");
    let cut = |verified| ProvisionalScan::default().cut(&dir, other, verified, || false);
    assert_eq!(cut(verified), verified, "the honest cut");
    assert_eq!(standby_cut(&mut ProvisionalScan::default(), &dir, other, &chain), verified, "the standby's");
    // The host takes the last seal out of the copy's disk.
    let newest = crate::log::list_segments(&dir).unwrap().pop().unwrap().1;
    let bytes = std::fs::read(&newest).unwrap();
    let lines: Vec<&[u8]> = bytes.split_inclusive(|byte| *byte == b'\n').collect();
    let last_seal = lines.iter().rposition(|line| matches!(serde_json::from_slice(line), Ok(LogEntry::Pq(_))));
    let kept: Vec<&[u8]> = lines.iter().enumerate().filter(|(at, _)| Some(*at) != last_seal).map(|(_, l)| *l).collect();
    std::fs::write(&newest, kept.concat()).unwrap();
    let stripped = cut(None);
    assert!(stripped.is_some_and(|seq| Some(seq) < verified), "the disk now shows an earlier seal: {stripped:?}");
    assert_eq!(cut(verified), None, "the replica's seal holds");
    assert_eq!(standby_cut(&mut ProvisionalScan::default(), &dir, other, &chain), None, "the chain's seal holds");
    // A tail this node's own.
    assert_eq!(ProvisionalScan::default().cut(&dir, other, None, || true), None, "this node's own tail");
}

/// Whether a tail is this node's own is asked only once a tail is found, and once a read: a copy that holds none,
/// or one whose seal the follower holds a later one than, asks nothing, and a retry on an unchanged copy keeps the
/// answer, while a copy whose end moved asks again.
#[tokio::test]
async fn a_scan_asks_whether_a_tail_is_this_nodes_own_only_for_a_tail_and_once_a_read() {
    let dir = crate::test_support::scratch_dir("cut-provisional-own-asked");
    sealed_ticks(&dir, 4).await;
    let (sealer, other) = (AccountId(crate::tee::EnclaveKey::test_key().address()), AccountId([9; 20]));
    let asked = std::cell::Cell::new(0);
    let own = |answer| {
        asked.set(asked.get() + 1);
        answer
    };
    let mut scan = ProvisionalScan::default();
    assert_eq!(scan.cut(&dir, sealer, None, || own(false)), None, "the operator in effect's own tip");
    assert_eq!(scan.cut(&dir, other, None, || own(false)), None, "a tip its seal follows");
    assert_eq!(asked.get(), 0, "asked with no tail");
    let clean = crate::test_support::forge_command(&dir) - 1;
    assert_eq!(scan.cut(&dir, other, Some(clean + 1), || own(false)), None, "below the follower's seal");
    assert_eq!(asked.get(), 0, "asked for a tail it cuts nothing of");
    assert_eq!(scan.cut(&dir, other, None, || own(true)), None, "this node's own tail");
    assert_eq!(scan.cut(&dir, other, None, || own(false)), None, "the answer kept for the copy's end");
    assert_eq!(asked.get(), 1);
    crate::test_support::forge_command(&dir);
    assert_eq!(scan.cut(&dir, other, None, || own(false)), Some(clean), "asked again past a moved end");
    assert_eq!(asked.get(), 2);
}

/// A copy whose signer seals every batch, `ticks` ticks after its genesis.
async fn sealed_ticks(dir: &Path, ticks: usize) {
    let node = crate::test_support::TestSequencer::start_sealing_every_batch(dir, 1024);
    for _ in 0..ticks {
        node.submit(engine_core::command::Command::Tick).await;
    }
    node.stop().await;
}

/// A tail is provisional only past the last clean seal of a signer other than the operator in effect: the
/// operator's own tail past its seal is evidence of a rollback, never cut, and a tip its seal follows cuts
/// nothing; and a standby that cuts a provisional tail opens the copy again at the seal.
#[tokio::test]
async fn only_another_signers_tail_past_its_clean_seal_is_provisional() {
    use crate::log::LogEntry;
    use crate::test_support::log_entries;
    let dir = crate::test_support::scratch_dir("cut-provisional-from");
    sealed_ticks(&dir, 4).await;
    let (sealer, other) = (AccountId(crate::tee::EnclaveKey::test_key().address()), AccountId([9; 20]));
    assert_eq!(provisional_from(&dir, other).unwrap(), None, "a tip its seal follows is not provisional");
    let clean = log_entries(&dir).iter().rev().find_map(|entry| match entry {
        LogEntry::Command(command) => Some(command.sequenced.seq),
        _ => None,
    });
    crate::test_support::forge_command(&dir);
    assert_eq!(provisional_from(&dir, sealer).unwrap(), None, "the operator in effect's own tail was cut");
    let found = provisional_from(&dir, other).unwrap();
    assert_eq!(found, clean.map(|seq| (seq, sealer)), "another signer's tail past its seal stood, with its signer");
    let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };
    let (_writer, _chain) =
        reopen_at_seal(&dir, clean.unwrap(), 1024, super::super::Chain::new(domain, other)).unwrap();
    let last = log_entries(&dir).iter().rev().find_map(|entry| match entry {
        LogEntry::Command(command) => Some(command.sequenced.seq),
        _ => None,
    });
    assert_eq!(last, clean, "the reopened copy goes on from the seal");
}
