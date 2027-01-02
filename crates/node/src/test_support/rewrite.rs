//! Rewrites a log's entries in place, every other line keeping its bytes, and relists their
//! segments, as an archive that serves its own manifest for the files it serves does: a copy that
//! spells what the writer wrote otherwise, or drops or replaces it.

use sha2::{Digest, Sha256};

use crate::log::{Checkpoint, CommandEntry, LogEntry, MANIFEST, SegmentInfo};

/// `signature` in upper-case hex.
pub fn upper_case(signature: &str) -> String {
    let spelt = format!("0x{}", signature.trim_start_matches("0x").to_uppercase());
    assert_ne!(spelt, signature, "the signature holds no letter to spell otherwise");
    spelt
}

/// `signature` without its `0x`.
pub fn unprefixed(signature: &str) -> String {
    signature.trim_start_matches("0x").to_owned()
}

/// The command's seal, its signature in upper-case hex.
pub fn upper_case_seal(command: &mut CommandEntry) {
    let seal = command.seal.as_mut().expect("the sequencer seals every command");
    seal.signature = upper_case(&seal.signature);
}

/// Rewrites, in the log in `dir`, the command at `seq` through `edit`, and lists the rewritten
/// segment under its new hash, as an archive serves a manifest that matches its own files.
pub fn rewrite_command(dir: &std::path::Path, seq: u64, edit: impl Fn(&mut CommandEntry)) {
    rewrite(dir, seq, |entry| match entry {
        LogEntry::Command(command) if command.sequenced.seq == seq => {
            edit(command);
            true
        }
        _ => false,
    });
}

/// Rewrites, in the log in `dir`, the checkpoint at `seq` through `edit`, and relists its segment.
pub fn rewrite_checkpoint(dir: &std::path::Path, seq: u64, edit: impl Fn(&mut Checkpoint)) {
    rewrite(dir, seq, |entry| match entry {
        LogEntry::Checkpoint(checkpoint) if checkpoint.seq == seq => {
            edit(checkpoint);
            true
        }
        _ => false,
    });
}

/// Leaves the deployment out of the log's last checkpoint in `dir`, as an archive may, since replay reads
/// it from the log and the signature binds it either way: the checkpoint, as it was.
pub fn drop_last_checkpoint_domain(dir: &std::path::Path) -> Checkpoint {
    let last = crate::test_support::log_entries(dir)
        .into_iter()
        .rev()
        .find_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
            _ => None,
        })
        .expect("the log holds a checkpoint");
    assert!(last.domain.is_some(), "the checkpoint names no deployment to leave out");
    rewrite(dir, last.seq, |entry| match entry {
        LogEntry::Checkpoint(checkpoint) if checkpoint.seq == last.seq => {
            checkpoint.domain = None;
            true
        }
        _ => false,
    });
    last
}

/// Spells the signer of the log's last checkpoint in `dir` in mixed case, as an archive may: the
/// checkpoint, as it was.
pub fn rewrite_last_checkpoint_signer(dir: &std::path::Path) -> Checkpoint {
    let anchor = crate::test_support::log_entries(dir)
        .into_iter()
        .rev()
        .find_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
            _ => None,
        })
        .expect("the log holds a checkpoint");
    rewrite(dir, anchor.seq, |entry| match entry {
        LogEntry::Checkpoint(checkpoint) if checkpoint.seq == anchor.seq => {
            let digits = checkpoint.signer.trim_start_matches("0x");
            let mixed: String = digits
                .chars()
                .enumerate()
                .map(|(n, digit)| if n % 2 == 0 { digit.to_ascii_uppercase() } else { digit })
                .collect();
            assert_ne!(mixed, digits, "the signer holds no letter to spell otherwise");
            checkpoint.signer = format!("0x{mixed}");
            true
        }
        _ => false,
    });
    anchor
}

/// Signs the checkpoint at `seq` of the log in `dir` again under `key`, naming `parent` as its signed parent when one is
/// given, every other line keeping its bytes: what a forger of ECDSA makes of a checkpoint another key signed, or a
/// takeover copy whose outgoing key chained it to the vault's. Returns the checkpoint as it now stands.
pub fn resign_checkpoint(
    dir: &std::path::Path,
    seq: u64,
    key: &crate::tee::EnclaveKey,
    parent: Option<crate::log::CheckpointParent>,
) -> Checkpoint {
    let found = crate::test_support::log_entries(dir).into_iter().find_map(|entry| match entry {
        LogEntry::Checkpoint(checkpoint) if checkpoint.seq == seq => Some(checkpoint),
        _ => None,
    });
    let mut resigned = found.expect("a checkpoint at the seq");
    let vault = engine_core::types::AccountId([0; 20]);
    let domain = resigned.domain.unwrap_or(crate::log::CheckpointDomain { chain_id: 31_337, vault });
    let root: engine_core::eip712::B256 = resigned.root.parse().unwrap();
    resigned.parent = parent.or(resigned.parent);
    resigned.signer = key.address_hex();
    (resigned.signature, resigned.pq_signature) = match (resigned.parent, &resigned.v3) {
        (Some(parent), Some(v3)) => key.sign_checkpoint_v3(domain, seq, &root.0, parent, v3).unwrap().fields(),
        (Some(parent), None) => {
            key.sign_checkpoint_v2(domain.chain_id, &domain.vault.0, seq, &root.0, parent).unwrap().fields()
        }
        (None, _) => (key.sign_checkpoint(domain.chain_id, &domain.vault.0, seq, &root.0), None),
    };
    rewrite(dir, seq, |entry| match entry {
        LogEntry::Checkpoint(checkpoint) if checkpoint.seq == seq => {
            *checkpoint = resigned.clone();
            true
        }
        _ => false,
    });
    resigned
}

/// Removes the ML-DSA half of the log's checkpoint at `seq` in `dir`, as a copy of the public log may.
pub fn strip_checkpoint_pq(dir: &std::path::Path, seq: u64) {
    rewrite(dir, seq, |entry| match entry {
        LogEntry::Checkpoint(checkpoint) if checkpoint.seq == seq && checkpoint.pq_signature.is_some() => {
            checkpoint.pq_signature = None;
            true
        }
        _ => false,
    });
}

/// Removes the last checkpoint of the log in `dir`, every other line keeping its bytes, and relists its
/// segment: the commands since the checkpoint before it become a tail no checkpoint covers.
pub fn drop_last_checkpoint(dir: &std::path::Path) {
    let last = crate::test_support::log_entries(dir)
        .into_iter()
        .rev()
        .find_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some(checkpoint.seq),
            _ => None,
        })
        .expect("the log holds a checkpoint");
    let file = segment_of(dir, last);
    let bytes: Vec<u8> = std::fs::read(dir.join(&file))
        .unwrap()
        .split_inclusive(|byte| *byte == b'\n')
        .filter(|line| !matches!(serde_json::from_slice(line), Ok(LogEntry::Checkpoint(checkpoint)) if checkpoint.seq == last))
        .flatten()
        .copied()
        .collect();
    relist(dir, &file, &bytes);
}

/// Removes every journal entry from the log in `dir`, every other line keeping its bytes, and relists its segments:
/// the log a release from before the journal writes, for a test of the command seals alone.
pub fn strip_journal(dir: &std::path::Path) {
    strip(dir, crate::test_support::is_journal);
}

/// Removes every `pq` seal from the log in `dir`, its `signer` entries and MACs and every other line keeping their
/// bytes, and relists its segments: a host that stripped the seals and left the signers' keys in place.
pub fn strip_seals(dir: &std::path::Path) {
    strip(dir, |entry| matches!(entry, LogEntry::Pq(_)));
}

/// Removes every `pq` seal over the command at `seq` from the log in `dir`, every other line keeping its bytes, and
/// relists its segments. With `seq` the genesis credit's, the log holds no genesis end.
pub fn strip_seals_of(dir: &std::path::Path, seq: u64) {
    strip(dir, |entry| matches!(entry, LogEntry::Pq(seal) if seal.seq == seq));
}

/// Puts the `signer` entry before it in its segment in place of the log's last `pq` seal in `dir`, every other line
/// keeping its bytes and every entry its offset, and relists the segment: a host that took the seal away without
/// moving what follows it. Returns the seq the seal named.
pub fn replace_last_seal(dir: &std::path::Path) -> u64 {
    for (_, path) in crate::log::list_segments(dir).unwrap().iter().rev() {
        let bytes = std::fs::read(path).unwrap();
        let lines: Vec<&[u8]> = bytes.split_inclusive(|byte| *byte == b'\n').collect();
        let entries: Vec<Option<LogEntry>> = lines.iter().map(|line| serde_json::from_slice(line).ok()).collect();
        let Some(at) = entries.iter().rposition(|entry| matches!(entry, Some(LogEntry::Pq(_)))) else { continue };
        let Some(LogEntry::Pq(seal)) = &entries[at] else { unreachable!("the seal found above") };
        let filler = (0..at).rev().find(|before| matches!(entries[*before], Some(LogEntry::Signer(_))));
        let filler = lines[filler.expect("a segment holding a seal holds its signer's entry before it")];
        let replaced = lines.iter().enumerate().flat_map(|(n, line)| if n == at { filler } else { *line });
        let replaced: Vec<u8> = replaced.copied().collect();
        relist(dir, &path.file_name().unwrap().to_string_lossy(), &replaced);
        return seal.seq;
    }
    panic!("the log holds no seal")
}

/// Cuts the log in `dir` right after the line of its checkpoint at `seq`, dropping every later entry, the journal MACs
/// after it included: a host that cut the log back to a line an anchor names.
pub fn cut_after_checkpoint(dir: &std::path::Path, seq: u64) {
    let files = crate::log::list_segments(dir).unwrap();
    for (index, (_, path)) in files.iter().enumerate() {
        let mut end = 0;
        for line in std::fs::read(path).unwrap().split_inclusive(|byte| *byte == b'\n') {
            end += line.len() as u64;
            if matches!(serde_json::from_slice(line), Ok(LogEntry::Checkpoint(checkpoint)) if checkpoint.seq == seq) {
                crate::log::truncate::cut_after(dir, &files, index, end).unwrap();
                return;
            }
        }
    }
    panic!("the log holds no checkpoint at seq {seq}")
}

/// Puts, in place of each `pq` seal of `signer` in the log in `dir`, a copy of the `signer` entry of `signer` before it
/// in its segment, every other line keeping its bytes and every entry its offset, and relists the segments: a host that
/// took the signer's seals away and left its genuine key in their places.
pub fn swap_seals_for_signer_entries(dir: &std::path::Path, signer: engine_core::types::AccountId) {
    for (_, path) in crate::log::list_segments(dir).unwrap() {
        let (mut bytes, mut entry_line) = (Vec::new(), None);
        for line in std::fs::read(&path).unwrap().split_inclusive(|byte| *byte == b'\n') {
            match serde_json::from_slice(line) {
                Ok(LogEntry::Signer(entry)) if entry.signer == signer => entry_line = Some(line.to_vec()),
                Ok(LogEntry::Pq(seal)) if seal.signer == signer => {
                    bytes.extend(entry_line.as_ref().expect("the signer's entry comes before its seals in a segment"));
                    continue;
                }
                _ => {}
            }
            bytes.extend_from_slice(line);
        }
        relist(dir, &path.file_name().unwrap().to_string_lossy(), &bytes);
    }
}

/// Puts in place of the signature of the `pq` seal of the log in `dir` that names `seq` the one `key` makes over another
/// digest, every other line keeping its bytes, and relists its segment: a seal that only a check of its own signature
/// refuses.
pub fn missign_seal(dir: &std::path::Path, seq: u64, key: &crate::tee::EnclaveKey) {
    rewrite(dir, seq, |entry| match entry {
        LogEntry::Pq(seal) if seal.seq == seq => {
            seal.signature = key.sign_pq([9; 32]).unwrap();
            true
        }
        _ => false,
    });
}

/// Puts `entry` before the last command of the oldest segment of the log in `dir` that holds one after its first line,
/// every other line keeping its bytes and every later entry its offset and seal link, and relists that segment: a host
/// that put a key of its own among the enclave's writes, before the newest segments a start's walk reads. Returns that
/// segment's first seq.
pub fn plant_signer_entry(dir: &std::path::Path, entry: &crate::log::SignerKey) -> u64 {
    let last = |lines: &[&[u8]]| lines.iter().rposition(|line| matches!(entry_of(line), Some(LogEntry::Command(_))));
    plant(dir, entry, last).expect("no segment holds a command after its first line")
}

/// Puts `entry` before the command at `seq` of the log in `dir`, as `plant_signer_entry` does, unless that command
/// starts its segment or is not there. Returns whether it did.
pub fn plant_signer_entry_before(dir: &std::path::Path, entry: &crate::log::SignerKey, seq: u64) -> bool {
    let at_seq = |lines: &[&[u8]]| {
        lines
            .iter()
            .position(|line| matches!(entry_of(line), Some(LogEntry::Command(command)) if command.sequenced.seq == seq))
    };
    plant(dir, entry, at_seq).is_some()
}

/// Puts `entry` right before `target`, an entry of the log in `dir` that does not start its segment, as
/// `plant_signer_entry` does. Returns whether it did.
pub fn plant_signer_entry_before_entry(
    dir: &std::path::Path,
    entry: &crate::log::SignerKey,
    target: &LogEntry,
) -> bool {
    plant(dir, entry, |lines| lines.iter().position(|line| entry_of(line).as_ref() == Some(target))).is_some()
}

/// Spells the first `pq` seal of the oldest segment of the log in `dir` that holds one otherwise, a space after its
/// first comma, which a reader parses as the same entry, and relists that segment: a copy one byte apart from the
/// writer's. Returns the seq the seal names.
pub fn respell_first_seal(dir: &std::path::Path) -> u64 {
    for (_, path) in crate::log::list_segments(dir).unwrap() {
        let bytes = std::fs::read(&path).unwrap();
        let mut lines: Vec<Vec<u8>> = bytes.split_inclusive(|byte| *byte == b'\n').map(<[u8]>::to_vec).collect();
        let Some((at, seq)) = lines.iter().enumerate().find_map(|(at, line)| match entry_of(line) {
            Some(LogEntry::Pq(seal)) => Some((at, seal.seq)),
            _ => None,
        }) else {
            continue;
        };
        let comma = lines[at].iter().position(|byte| *byte == b',').expect("a comma");
        lines[at].insert(comma + 1, b' ');
        assert_eq!(entry_of(&lines[at]).map(|entry| matches!(entry, LogEntry::Pq(_))), Some(true), "still a seal");
        relist(dir, &path.file_name().unwrap().to_string_lossy(), &lines.concat());
        return seq;
    }
    panic!("no segment holds a seal")
}

/// Puts `entry` before the line `at` finds in the oldest segment of the log in `dir` where it finds one after the
/// segment's first line, and relists that segment; returns the segment's first seq.
fn plant(dir: &std::path::Path, entry: &crate::log::SignerKey, at: impl Fn(&[&[u8]]) -> Option<usize>) -> Option<u64> {
    let planted = [serde_json::to_vec(&LogEntry::Signer(entry.clone())).unwrap(), b"\n".to_vec()].concat();
    for (seq, path) in crate::log::list_segments(dir).unwrap() {
        let bytes = std::fs::read(&path).unwrap();
        let mut lines: Vec<&[u8]> = bytes.split_inclusive(|byte| *byte == b'\n').collect();
        let Some(at) = at(&lines).filter(|at| *at > 0) else { continue };
        lines.insert(at, &planted);
        relist(dir, &path.file_name().unwrap().to_string_lossy(), &lines.concat());
        return Some(seq);
    }
    None
}

/// Puts `entry` in place of the entry right before the checkpoint at `seq` of the log in `dir`, every other line keeping
/// its bytes and every entry its offset, and relists that segment: a host that took away what the writer put there.
/// Returns the entry it replaced.
pub fn replace_before_checkpoint(dir: &std::path::Path, seq: u64, entry: &LogEntry) -> LogEntry {
    let replacing = [serde_json::to_vec(entry).unwrap(), b"\n".to_vec()].concat();
    let file = segment_of(dir, seq);
    let bytes = std::fs::read(dir.join(&file)).unwrap();
    let mut lines: Vec<&[u8]> = bytes.split_inclusive(|byte| *byte == b'\n').collect();
    let at = lines
        .iter()
        .position(|line| matches!(entry_of(line), Some(LogEntry::Checkpoint(checkpoint)) if checkpoint.seq == seq))
        .filter(|at| *at > 0)
        .expect("a checkpoint at the seq after an entry of its segment");
    let replaced = entry_of(lines[at - 1]).expect("an entry before the checkpoint");
    lines[at - 1] = &replacing;
    relist(dir, &file, &lines.concat());
    replaced
}

/// The entry `line` holds, if it holds one.
fn entry_of(line: &[u8]) -> Option<LogEntry> {
    serde_json::from_slice(line).ok()
}

/// Gives every `signer` entry of the log in `dir` `forger`'s ML-DSA key and signs every `pq` seal again with it, under
/// the same signers, every other line keeping its bytes, and relists its segments: a host that substituted the key.
pub fn substitute_pq_key(dir: &std::path::Path, forger: &crate::tee::EnclaveKey) {
    for (_, path) in crate::log::list_segments(dir).unwrap() {
        let mut bytes = Vec::new();
        for line in std::fs::read(&path).unwrap().split_inclusive(|byte| *byte == b'\n') {
            let entry = match serde_json::from_slice(line).unwrap() {
                LogEntry::Signer(entry) => {
                    LogEntry::Signer(crate::log::SignerKey::of(entry.signer, forger.pq_public_key()))
                }
                LogEntry::Pq(mut seal) => {
                    seal.signature = forger.sign_pq(seal.digest()).unwrap();
                    LogEntry::Pq(seal)
                }
                _ => {
                    bytes.extend_from_slice(line);
                    continue;
                }
            };
            bytes.extend(serde_json::to_vec(&entry).unwrap());
            bytes.push(b'\n');
        }
        relist(dir, &path.file_name().unwrap().to_string_lossy(), &bytes);
    }
}

/// Removes the `pq` seal right before the last checkpoint of the log in `dir`, the log's last seal, every other line
/// keeping its bytes, relists its segment and makes the log's journal MACs again with the test key's, as its stripped
/// line moved the MAC after it and changed the lines it binds (`end_with_mac`); returns the checkpoint's seq. A host that stripped a run end's seal that no later
/// seal names as its previous, so only the run-end rule of an identity that requires the signer's seals refuses it.
pub fn strip_last_checkpoint_seal(dir: &std::path::Path) -> u64 {
    // Read from the segments the host holds, which a start from a snapshot need not hold from the log's start.
    let entries: Vec<LogEntry> = crate::log::list_segments(dir)
        .unwrap()
        .iter()
        .flat_map(|(_, path)| {
            std::fs::read(path).unwrap().split_inclusive(|byte| *byte == b'\n').map(<[u8]>::to_vec).collect::<Vec<_>>()
        })
        .filter_map(|line| serde_json::from_slice(&line).ok())
        .collect();
    let last = entries.iter().rposition(|entry| matches!(entry, LogEntry::Checkpoint(_))).expect("a checkpoint");
    let LogEntry::Checkpoint(checkpoint) = &entries[last] else { unreachable!("the last checkpoint") };
    // The checkpoint's seal follows its command, a MAC or more between them.
    let seal =
        entries[..last].iter().rev().take_while(|entry| !matches!(entry, LogEntry::Command(_))).find_map(|entry| {
            match entry {
                LogEntry::Pq(seal) if seal.seq == checkpoint.seq => Some(seal.clone()),
                _ => None,
            }
        });
    let seal = seal.expect("the last checkpoint's command is sealed");
    assert!(!entries[last..].iter().any(|entry| matches!(entry, LogEntry::Pq(_))), "a seal after the last checkpoint");
    let line = serde_json::to_vec(&LogEntry::Pq(seal.clone())).unwrap();
    for (_, path) in crate::log::list_segments(dir).unwrap() {
        let bytes = std::fs::read(&path).unwrap();
        let kept: Vec<u8> = bytes
            .split_inclusive(|byte| *byte == b'\n')
            .filter(|kept| kept.strip_suffix(b"\n") != Some(line.as_slice()))
            .flatten()
            .copied()
            .collect();
        if kept.len() != bytes.len() {
            relist(dir, &path.file_name().unwrap().to_string_lossy(), &kept);
            crate::test_support::end_with_mac(dir);
            let (_, newest) = crate::log::list_segments(dir).unwrap().pop().expect("a segment");
            relist(dir, &newest.file_name().unwrap().to_string_lossy(), &std::fs::read(&newest).unwrap());
            return seal.seq;
        }
    }
    panic!("the seal's line is in no segment")
}

/// Removes every entry `stripped` names from the log in `dir`, every other line keeping its bytes, and relists its segments.
fn strip(dir: &std::path::Path, stripped: impl Fn(&LogEntry) -> bool) {
    for (_, path) in crate::log::list_segments(dir).unwrap() {
        let bytes: Vec<u8> = std::fs::read(&path)
            .unwrap()
            .split_inclusive(|byte| *byte == b'\n')
            .filter(|line| !serde_json::from_slice(line).is_ok_and(|entry| stripped(&entry)))
            .flatten()
            .copied()
            .collect();
        relist(dir, &path.file_name().unwrap().to_string_lossy(), &bytes);
    }
}

/// Rewrites the first entry `edit` changes in the segment of the log in `dir` holding `seq`, every
/// other line keeping its bytes, and relists the segment.
fn rewrite(dir: &std::path::Path, seq: u64, edit: impl Fn(&mut LogEntry) -> bool) {
    let file = segment_of(dir, seq);
    let (mut bytes, mut found) = (Vec::new(), false);
    for line in std::fs::read(dir.join(&file)).unwrap().split_inclusive(|byte| *byte == b'\n') {
        let mut entry: LogEntry = serde_json::from_slice(line).unwrap();
        if !found && edit(&mut entry) {
            bytes.extend(serde_json::to_vec(&entry).unwrap());
            bytes.push(b'\n');
            found = true;
        } else {
            bytes.extend_from_slice(line);
        }
    }
    assert!(found, "nothing at seq {seq} in {file} to rewrite");
    relist(dir, &file, &bytes);
}

/// The name of the segment of the log in `dir` that holds `seq`.
fn segment_of(dir: &std::path::Path, seq: u64) -> String {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|file| file.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| crate::log::segment_seq(name).is_some_and(|first| first <= seq))
        .collect();
    files.sort();
    files.pop().expect("a segment holds the seq")
}

/// Writes `bytes` as the segment `file` of the log in `dir`, and lists it under them if it is listed.
pub(super) fn relist(dir: &std::path::Path, file: &str, bytes: &[u8]) {
    std::fs::write(dir.join(file), bytes).unwrap();
    let mut listings: Vec<SegmentInfo> = std::fs::read_to_string(dir.join(MANIFEST))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    if let Some(listed) = listings.iter_mut().find(|listed| listed.file == file) {
        listed.bytes = bytes.len() as u64;
        listed.sha256 = hex::encode(Sha256::digest(bytes));
        let text: String = listings.iter().map(|listed| serde_json::to_string(listed).unwrap() + "\n").collect();
        std::fs::write(dir.join(MANIFEST), text).unwrap();
    }
}
