//! The cover's ML-DSA keys: those adopted, and the candidates `signer` entries carry until a seal of their signer
//! verifies under one (see the module above).

use std::collections::VecDeque;

use anyhow::{Context, bail, ensure};
use engine_core::types::AccountId;
use engine_wire::PqPublicKey;

use super::{CANDIDATES, Cover, Expected};
use crate::log::{PqSeal, SignerKey};

impl Cover {
    /// The candidate keys waiting, oldest first (`candidates`).
    pub(crate) fn candidates(&self) -> &VecDeque<(AccountId, PqPublicKey)> {
        &self.candidates
    }

    /// Takes the candidate keys a snapshot the replay goes on from carries, waiting at its checkpoint, oldest first.
    pub(crate) fn resume_candidates(&mut self, candidates: impl IntoIterator<Item = (AccountId, PqPublicKey)>) {
        for (signer, key) in candidates {
            self.take_candidate(signer, key);
        }
    }

    /// The key `seal` is to verify under: the expected or adopted one (`key`), or, for a signer with neither, the
    /// newest of its candidates that meet its expected id, if any, that `seal` verifies under, checked here when more
    /// than one waits, else the newest, under which it fails as it would under the log's one key.
    pub(crate) fn key_for(&self, seal: &PqSeal) -> Option<PqPublicKey> {
        if let Some(key) = self.key(&seal.signer) {
            return Some(key.clone());
        }
        if matches!(self.expected.get(&seal.signer), Some(Expected::Classical)) {
            return None;
        }
        let candidates: Vec<&PqPublicKey> = self.candidates_of(&seal.signer).collect();
        match candidates[..] {
            [] => None,
            [only] => Some(only.clone()),
            _ => {
                candidates.iter().find(|key| seal.verify(key).is_ok()).or(candidates.first()).map(|key| (*key).clone())
            }
        }
    }

    /// `signer`'s candidate keys that meet the id expected of it, if any, newest first.
    fn candidates_of<'a>(&'a self, signer: &'a AccountId) -> impl Iterator<Item = &'a PqPublicKey> {
        let expected = self.expected.get(signer);
        let meets_id = move |key: &PqPublicKey| expected.is_none_or(|expected| meets(signer, expected, key).is_ok());
        self.candidates.iter().rev().filter(move |(by, key)| by == signer && meets_id(key)).map(|(_, key)| key)
    }

    /// Takes a `signer` entry: its key as a candidate, for a signer with none adopted (`candidates`).
    /// Error cases:
    /// - the key does not decode
    pub(crate) fn signer(&mut self, entry: &SignerKey) -> anyhow::Result<()> {
        let key = entry.key().with_context(|| format!("the signer entry of {}", entry.signer))?;
        self.take_candidate(entry.signer, key);
        Ok(())
    }

    /// Holds `key` as a candidate for `signer`, as its newest, unless `signer` has a key adopted; past `CANDIDATES`, one
    /// gives way (`evicted`).
    fn take_candidate(&mut self, signer: AccountId, key: PqPublicKey) {
        if self.keys.contains_key(&signer) {
            return;
        }
        self.candidates.retain(|held| *held != (signer, key.clone()));
        self.candidates.push_back((signer, key));
        if self.candidates.len() > CANDIDATES {
            let signers: Vec<AccountId> = self.candidates.iter().map(|(by, _)| *by).collect();
            self.candidates.remove(evicted(&signers));
        }
    }

    /// Adopts `key` for `signer`, a seal of its having verified under it, when a `signer` entry carried it as a
    /// candidate: its other candidates go.
    pub(super) fn adopt(&mut self, signer: AccountId, key: PqPublicKey) {
        if !self.keys.contains_key(&signer) && self.candidates.iter().any(|held| *held == (signer, key.clone())) {
            self.candidates.retain(|(by, _)| *by != signer);
            self.keys.insert(signer, key);
        }
    }
}

/// Which of the candidates waiting, by their signers `signers`, oldest first, gives way once more than `CANDIDATES` wait:
/// the oldest whose signer has a newer one waiting, else the oldest. A flood of one signer's lines then takes only that
/// signer's own older candidates, never another signer's newest. It reads the entries alone, never an expectation, so
/// the fold and every replay of a log, whatever it expects, hold the same candidates (`Fold::entry`).
pub(crate) fn evicted(signers: &[AccountId]) -> usize {
    (0..signers.len()).find(|at| signers[at + 1..].contains(&signers[*at])).unwrap_or(0)
}

/// Whether `key` meets `expected`, the identity expected of `signer` from outside the log: the expected key itself,
/// or a key with the expected id, and for a classical identity none at all.
/// Error cases:
/// - `key` is another key than the expected one, or its id another than the expected id
/// - the identity names no ML-DSA key
pub(super) fn meets(signer: &AccountId, expected: &Expected, key: &PqPublicKey) -> anyhow::Result<()> {
    match expected {
        Expected::Key(expected) | Expected::Own(expected) => ensure!(
            key == expected,
            "ML-DSA key 0x{} of {signer} is not the expected 0x{}",
            hex::encode(key.key_id()),
            hex::encode(expected.key_id())
        ),
        Expected::KeyId(id) => ensure!(
            key.key_id() == *id,
            "ML-DSA key 0x{} of {signer} is not the expected 0x{}",
            hex::encode(key.key_id()),
            hex::encode(id)
        ),
        Expected::Classical => bail!("{signer} has an ML-DSA key, which its identity names none of"),
    }
    Ok(())
}
