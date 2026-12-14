//! The ML-DSA keys the seal-ahead reader pairs `pq` seals with: those the replay gives it, and those it learns
//! from the log's `signer` entries, which the host writes and so are bounded as the replay's candidates are.

use std::collections::{BTreeMap, VecDeque};

use engine_core::types::AccountId;
use engine_wire::PqPublicKey;

use crate::sequencer::origin::pq::CANDIDATES;

/// The keys the replay gave, held whole, and the newest key of each signer learned since, at most `CANDIDATES`,
/// the oldest learned giving way first. A seal whose key gave way is checked in place, as is one checked under a
/// key the replay does not take, so the bound costs only checks ahead, never a verdict.
pub(super) struct Keys {
    given: BTreeMap<AccountId, PqPublicKey>,
    learned: VecDeque<(AccountId, PqPublicKey)>,
}

impl Keys {
    pub(super) fn new(given: BTreeMap<AccountId, PqPublicKey>) -> Self {
        Self { given, learned: VecDeque::new() }
    }

    /// Learns `key` as `signer`'s newest, unless the replay gave `signer` one.
    pub(super) fn learn(&mut self, signer: AccountId, key: PqPublicKey) {
        if self.given.contains_key(&signer) {
            return;
        }
        self.learned.retain(|(held, _)| *held != signer);
        self.learned.push_back((signer, key));
        if self.learned.len() > CANDIDATES {
            self.learned.pop_front();
        }
    }

    /// The key `signer`'s seals pair with: the one the replay gave, else the newest learned.
    pub(super) fn get(&self, signer: &AccountId) -> Option<&PqPublicKey> {
        self.given.get(signer).or_else(|| self.learned.iter().find(|(held, _)| held == signer).map(|(_, key)| key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tee::EnclaveKey;

    /// A flood of `signer` lines holds no more than `CANDIDATES` learned keys, the oldest giving way first, a signer's
    /// newer line replacing its older one, and never a key the replay gave.
    #[test]
    fn the_learned_keys_are_bounded_and_the_given_ones_kept() {
        let given = (AccountId([1; 20]), EnclaveKey::generate().pq_public_key().clone());
        let mut keys = Keys::new([given.clone()].into());
        let signer = |at: usize| {
            let mut address = [0; 20];
            address[12..].copy_from_slice(&(at as u64).to_be_bytes());
            AccountId(address)
        };
        let flood: Vec<_> = (0..CANDIDATES + 8).map(|at| (signer(at), given.1.clone())).collect();
        let other = EnclaveKey::generate().pq_public_key().clone();
        keys.learn(given.0, other.clone());
        for (signer, key) in &flood {
            keys.learn(*signer, key.clone());
        }
        assert_eq!(keys.learned.len(), CANDIDATES, "the learned keys are bounded");
        assert_eq!(keys.get(&given.0), Some(&given.1), "a line replaced a key the replay gave");
        assert!(flood[..8].iter().all(|(signer, _)| keys.get(signer).is_none()), "the oldest did not give way");
        assert!(flood[8..].iter().all(|(signer, key)| keys.get(signer) == Some(key)));

        // A signer learned again is the newest: the next line past the bound takes another's place.
        let (again, newer) = (flood[8].0, other);
        keys.learn(again, newer.clone());
        keys.learn(AccountId([2; 20]), given.1.clone());
        assert_eq!(keys.get(&again), Some(&newer));
        assert_eq!(keys.learned.len(), CANDIDATES);
        assert!(keys.get(&flood[9].0).is_none(), "the oldest learned did not give way");
    }
}
