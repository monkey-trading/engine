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
    for (_, path) in crate::log::list_segments(dir).unwrap() {
        let bytes: Vec<u8> = std::fs::read(&path)
            .unwrap()
            .split_inclusive(|byte| *byte == b'\n')
            .filter(|line| !serde_json::from_slice(line).is_ok_and(|entry| crate::test_support::is_journal(&entry)))
            .flatten()
            .copied()
            .collect();
        relist(dir, &path.file_name().unwrap().to_string_lossy(), &bytes);
    }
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
/// keeping its bytes, relists its segment and ends the log with the test key's journal MAC again, as its stripped
/// line moved the MAC after it; returns the checkpoint's seq. A host that stripped a run end's seal that no later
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
fn relist(dir: &std::path::Path, file: &str, bytes: &[u8]) {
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
