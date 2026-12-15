//! The record a member keeps beside its keys of a turn a skip passed to it. The skip moves the turn to the member with
//! the signer key unchanged, and its mirror and the member's own `TurnTaken` reach the log only once the skip is final,
//! so the commands the member sequences before then follow the skipped member's `TurnTaken`. Should the member fail
//! then and be passed over, the record is what tells its restart those commands are its own
//! (`node::member::standby::orphans`). The record is the host's to forge or remove, which costs no more than the host
//! can already do: a forged one makes the member keep a tail it could have cut, a set-aside and a rebuild, and a
//! removed one makes it cut a tail the host could delete from its disk anyway.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use engine_core::types::AccountId;
use serde::{Deserialize, Serialize};

use crate::tee::sealing::Release;

/// The turn a skip passed to this member, written beside the keys sealed for it, in the same generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SkipTaken {
    /// The turn the skip passed on.
    pub turn: u64,
    /// The key the turn's commands are sealed under, which the skip leaves the vault's signer.
    pub key: AccountId,
}

/// The record's file for `release`'s keys in `generation` in `dir`, beside the sealed keys' own.
fn file(dir: &Path, release: &Release, generation: u64) -> PathBuf {
    dir.join(format!("{}-{generation}.skip.json", hex::encode(release.id())))
}

/// Writes `taken` for `release`'s keys in `generation` in `dir` before they are sealed there, as the directory's other
/// files are written (`write_replacing`).
/// Error cases:
/// - the file cannot be written, synced and put in place
pub(crate) fn write(dir: &Path, release: &Release, generation: u64, taken: SkipTaken) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(&taken).context("encoding the skip's record")?;
    crate::tee::sealing::write_replacing(&file(dir, release, generation), &bytes)
}

/// The record of the skip that passed this member the turn its newest sealed keys in `dir` were sealed for, as
/// `release`; `None` when those keys came by no skip, or no file can be read. A record of an earlier generation, whose
/// keys a later holding sealed over, names no turn this member holds.
pub(crate) fn newest(dir: &Path, release: &Release) -> Option<SkipTaken> {
    let prefix = format!("{}-", hex::encode(release.id()));
    let generations = std::fs::read_dir(dir).ok()?.filter_map(|file| {
        let name = file.ok()?.file_name().to_string_lossy().into_owned();
        name.strip_prefix(&prefix)?.strip_suffix(".sealed.json")?.parse::<u64>().ok()
    });
    let newest = generations.max()?;
    serde_json::from_slice(&std::fs::read(file(dir, release, newest)).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tee::keys::KeySet;
    use crate::tee::sealing::{KeyStore, MockSealer};
    use crate::test_support::scratch_dir;

    /// The newest sealed generation's record names the skip that passed this member its turn; an earlier
    /// generation's, beneath a later holding's keys, names none, nor does a generation sealed by no skip.
    #[test]
    fn only_the_newest_sealed_generations_record_names_a_skip() {
        let dir = scratch_dir("skip-taken");
        let sealer = MockSealer { launch_digest: [0x5e; 48] };
        let release = Release { launch_digest: [0x5e; 48], config_sha256: [0xc1; 32] };
        let seal = |generation| {
            KeyStore::create(&dir, &sealer, release.config_sha256, generation, KeySet::generate().unwrap()).unwrap()
        };
        assert_eq!(newest(&dir, &release), None, "no keys");
        let taken = SkipTaken { turn: 41, key: AccountId([7; 20]) };
        write(&dir, &release, 3, taken).unwrap();
        seal(3);
        assert_eq!(newest(&dir, &release), Some(taken), "the skip the newest keys were sealed for");
        // Another release's keys and record, sealed at a newer generation, are not this release's.
        let other = Release { config_sha256: [0xc2; 32], ..release };
        write(&dir, &other, 6, SkipTaken { turn: 42, ..taken }).unwrap();
        KeyStore::create(&dir, &sealer, other.config_sha256, 6, KeySet::generate().unwrap()).unwrap();
        assert_eq!(newest(&dir, &release), Some(taken), "another release's record");
        seal(5);
        assert_eq!(newest(&dir, &release), None, "a later holding by no skip");
    }
}
