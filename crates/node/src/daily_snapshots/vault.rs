//! The vault's word on a daily snapshot's checkpoint, as a start that reads the vault takes it: the root and signer
//! pair of the checkpoint the vault accepted at a snapshot's seq, each read alone, so a seq the vault accepted none at
//! leaves the others answered. A pair is the checkpoint's signer and the PQ key id the vault records for the signer
//! epoch it took the checkpoint under.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::Context;
use engine_core::eip712::B256;
use engine_core::types::AccountId;
use tracing::warn;

use crate::checkpoints::{CheckpointChain, Observation};
use crate::daily_snapshots::AcceptedRoots;
use crate::tee::SignerPair;

/// The roots and signers the vault accepted, read at the finalized observation `at`.
pub(crate) struct VaultRoots<'a, C> {
    pub(crate) vault: &'a C,
    pub(crate) at: &'a Observation,
}

impl<C: CheckpointChain> AcceptedRoots for VaultRoots<'_, C> {
    /// The root the vault accepted at `seq`; none where it accepted none there, or the read fails.
    async fn root_at(&self, seq: u64) -> Option<B256> {
        let accepted = self.vault.accepted_checkpoints(self.at, &[seq]).await.ok()?;
        accepted.into_iter().find(|checkpoint| checkpoint.seq == seq)?.root.parse().ok()
    }

    /// The pair of the checkpoint the vault accepted at `seq`, or, where it accepted none, of the one it finalized,
    /// which a snapshot before it rests on (`anchor_pair`).
    /// Error cases:
    /// - the epoch's PQ key id cannot be read, or, where the vault accepted none at `seq`, the anchor's epoch
    async fn signer_at(&self, seq: u64) -> anyhow::Result<SignerPair> {
        match accepted_signer(self.vault, self.at, seq).await {
            Some(signed) => epoch_pair(self.vault, self.at, signed).await,
            None => anchor_pair(self.vault, self.at).await,
        }
    }
}

/// The signer of the checkpoint the vault, read at `at`, accepted at `seq`, and the signer epoch it took it under;
/// none where it accepted none there, or the read fails.
async fn accepted_signer(vault: &impl CheckpointChain, at: &Observation, seq: u64) -> Option<(AccountId, u64)> {
    let accepted = vault.accepted_checkpoints(at, &[seq]).await.ok()?;
    let found = accepted.into_iter().find(|checkpoint| checkpoint.seq == seq)?;
    Some((found.signer, found.signer_epoch))
}

/// The pair of `signer`, as the vault, read at `at`, records it for `epoch`: the PQ key id of that epoch.
/// Error cases:
/// - the vault's PQ key id for `epoch` cannot be read
async fn epoch_pair(
    vault: &impl CheckpointChain,
    at: &Observation,
    (address, epoch): (AccountId, u64),
) -> anyhow::Result<SignerPair> {
    let ids =
        vault.epoch_pq_ids(at, &[epoch]).await.with_context(|| format!("reading signer epoch {epoch}'s PQ key id"))?;
    let id = ids.first().copied().with_context(|| format!("the vault read no PQ key id for signer epoch {epoch}"))?;
    Ok(SignerPair { address, pq_key_id: B256::from(id) })
}

/// The pair of the checkpoint the vault, read at `at`, finalized, or of its signer at `at` in the epoch in force where
/// it finalized none or the read fails.
/// Error cases:
/// - the vault's signer epoch at `at` is unread where it is needed, or an epoch's PQ key id cannot be read
pub(crate) async fn anchor_pair(vault: &impl CheckpointChain, at: &Observation) -> anyhow::Result<SignerPair> {
    let anchor = at.state.checkpoint.as_ref().map(|(anchor, _)| *anchor);
    let accepted = match anchor {
        Some(anchor) => accepted_signer(vault, at, anchor).await,
        None => None,
    };
    let signed = match accepted {
        Some(signed) => signed,
        None => {
            let epoch = at.lifecycle.as_ref().context("the vault's signer epoch is unread")?.signer_epoch;
            (at.state.signer, epoch)
        }
    };
    epoch_pair(vault, at, signed).await
}

/// The pair of the checkpoint the vault, read at `at`, accepted at each seq a start from the daily snapshots in
/// `snapshots` may go on from at or before `finalized` (`start::candidate_seqs`), and at `finalized` itself; none for a
/// seq whose checkpoint the vault accepted but whose epoch's PQ key id cannot be read, which refuses a snapshot of it;
/// a seq it accepted none at, or whose checkpoint cannot be read, is left out.
pub(crate) async fn accepted_signers(
    vault: &impl CheckpointChain,
    at: &Observation,
    (snapshots, finalized): (&Path, u64),
) -> BTreeMap<u64, Option<SignerPair>> {
    let mut accepted = BTreeMap::new();
    let mut seqs: BTreeSet<u64> = super::start::candidate_seqs(snapshots, finalized).into_iter().collect();
    seqs.insert(finalized);
    for seq in seqs {
        let Some(signed) = accepted_signer(vault, at, seq).await else { continue };
        let pair = epoch_pair(vault, at, signed)
            .await
            .inspect_err(|e| warn!(seq, epoch = signed.1, "the pair of a snapshot's checkpoint cannot be read: {e:#}"))
            .ok();
        accepted.insert(seq, pair);
    }
    accepted
}

#[cfg(test)]
mod tests {
    use anyhow::Context;
    use engine_core::Fixed;

    use super::*;
    use crate::checkpoints::{AcceptedCheckpoint, LifecycleEvidence, VaultState, View};

    /// A vault that accepted a checkpoint at each seq it holds, signed by the key it names in the epoch it names, that
    /// refuses a read naming any other seq, as the vault's adapter refuses a page naming a seq it accepted none at, and
    /// that holds a PQ key id for each epoch it lists.
    struct Vault {
        accepted: BTreeMap<u64, (AccountId, u64)>,
        ids: BTreeMap<u64, [u8; 32]>,
    }

    impl CheckpointChain for Vault {
        async fn state(&self, _view: View) -> anyhow::Result<VaultState> {
            unreachable!("the snapshot's signer is read at the observation given")
        }

        async fn post(&self, _checkpoint: &crate::log::Checkpoint) -> anyhow::Result<()> {
            unreachable!("a start posts nothing")
        }

        async fn accepted_checkpoints(
            &self,
            _at: &Observation,
            sequences: &[u64],
        ) -> anyhow::Result<Vec<AcceptedCheckpoint>> {
            let accepted = |seq: &u64| {
                let (signer, signer_epoch) =
                    *self.accepted.get(seq).context("checkpoint was not accepted by the vault")?;
                anyhow::Ok(AcceptedCheckpoint { seq: *seq, root: String::new(), signer, signer_epoch })
            };
            sequences.iter().map(accepted).collect()
        }

        async fn epoch_pq_ids(&self, _at: &Observation, epochs: &[u64]) -> anyhow::Result<Vec<[u8; 32]>> {
            epochs.iter().map(|epoch| self.ids.get(epoch).copied().context("no PQ key id for the epoch")).collect()
        }
    }

    /// A snapshot's checkpoint must be by the pair that signed the checkpoint the vault accepted at its seq, an earlier
    /// signer's after a signer change too, with the PQ key id of the epoch the vault took it under, zero for one it
    /// records no ML-DSA key for; at a seq the vault accepted none at, by the finalized checkpoint's pair, which it rests on,
    /// though the read of its own seq is refused; by the vault's signer in the epoch in force when neither reads; and
    /// an epoch whose PQ key id does not read names no pair.
    #[tokio::test]
    async fn a_snapshot_is_by_the_pair_the_vault_accepted_at_its_seq_or_at_its_anchor() {
        let (earlier, promoted, finalized, now) =
            (AccountId([1; 20]), AccountId([4; 20]), AccountId([2; 20]), AccountId([3; 20]));
        let zero = Fixed::ZERO;
        let state = VaultState {
            height: 0,
            signer: now,
            checkpoint: Some((20, String::new())),
            balance: zero,
            deposits: 0,
            deposited: zero,
            distributions_paid: zero,
        };
        let lifecycle = LifecycleEvidence {
            height: 1,
            block_hash: B256::repeat_byte(1),
            signer: now,
            signer_epoch: 4,
            withdrawals_paused: false,
            total_withdrawn: zero,
            checkpoint_seq: None,
            checkpoint_root: None,
            approvals: Vec::new(),
        };
        let at = Observation { view: View::Finalized, state, lifecycle: Some(lifecycle) };
        let ids = BTreeMap::from([(1, [0x11; 32]), (2, [0; 32]), (3, [0x33; 32]), (4, [0x44; 32])]);
        let accepted = BTreeMap::from([(10, (earlier, 1)), (12, (promoted, 2)), (20, (finalized, 3)), (30, (now, 5))]);
        let vault = Vault { accepted, ids: ids.clone() };
        let roots = VaultRoots { vault: &vault, at: &at };
        let pair = |address, id: [u8; 32]| SignerPair { address, pq_key_id: B256::from(id) };
        assert_eq!(roots.signer_at(10).await.unwrap(), pair(earlier, [0x11; 32]), "the pair the vault accepted there");
        assert_eq!(roots.signer_at(12).await.unwrap(), pair(promoted, [0; 32]), "a promotion's epoch holds no key");
        assert_eq!(roots.signer_at(15).await.unwrap(), pair(finalized, [0x33; 32]), "a seq it accepted none at");
        assert!(roots.signer_at(30).await.is_err(), "an epoch whose PQ key id does not read names no pair");
        let unread = Vault { accepted: BTreeMap::new(), ids };
        let roots = VaultRoots { vault: &unread, at: &at };
        assert_eq!(roots.signer_at(15).await.unwrap(), pair(now, [0x44; 32]), "the vault's signer once neither reads");
        let accepted = accepted_signers(&vault, &at, (Path::new("/nonexistent"), 30)).await;
        assert_eq!(accepted, BTreeMap::from([(30, None)]), "an epoch whose PQ key id does not read names no pair");
        let accepted = accepted_signers(&vault, &at, (Path::new("/nonexistent"), 20)).await;
        assert_eq!(accepted, BTreeMap::from([(20, Some(pair(finalized, [0x33; 32])))]), "the finalized seq's own pair");
    }
}
