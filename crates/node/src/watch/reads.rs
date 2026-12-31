//! What a poll does with what it reads from the chain. On a new signer epoch, the poll moves the follower to that
//! epoch's ML-DSA-65 key. It checks the posted head's ML-DSA half and reads what the checkpoint store stores for each
//! posting. After a read fails, nothing acts on the block that the last poll read.

use std::collections::{BTreeSet, VecDeque};

use alloy::primitives::Address;
use engine_core::eip712::B256;
use tracing::warn;

use super::chain::{self, WatchChain};
use super::following::operator_key_id;
use super::{Watcher, note_readable, note_unreadable};
use crate::custody::Observed;

impl<C: WatchChain> Watcher<'_, C> {
    /// Takes a poll's `read` of the chain: on a read, catches a trailing copy up from the bucket, checks the posted
    /// head, reads what the store keeps, judges and proves; on a failure, lets go of the last poll's block (`unread`).
    /// Error cases:
    /// - the progress, a head or the proofs' progress cannot be written
    pub(super) async fn take_read(&mut self, read: anyhow::Result<Observed>) -> anyhow::Result<()> {
        match read {
            Ok(observed) => {
                note_readable(&mut self.unreadable);
                self.signer = observed.signer;
                self.follow_epoch_key(&observed).await;
                self.observed = Some((observed.at, observed.time, observed.finalized));
                // With no operator serving, a copy that trails what the vault accepted catches up from the bucket.
                let posted: Vec<(u64, B256)> = self
                    .scan
                    .events()
                    .iter()
                    .map(|event| (event.seq, event.root))
                    .chain(observed.latest)
                    .chain(self.open_postings.keys().copied())
                    .collect();
                self.following.catch_up_from_bucket(&posted).await;
                self.check_head(&observed).await;
                self.read_stored(&observed).await;
                self.link_roots.poll();
                self.judge_inputs(&observed).await?;
                self.judge(&observed)?;
                self.prove(&observed).await?;
                self.prove_inputs(&observed).await
            }
            Err(e) => {
                self.unread(&e);
                Ok(())
            }
        }
    }
}

impl<C: WatchChain> Watcher<'_, C> {
    /// Moves the follower to the ML-DSA-65 key of the vault's signer epoch once the epoch changes. It does nothing when
    /// the config gives a key id. A promotion starts a new epoch under another key, so the watcher follows the new
    /// operator with no restart. A failed read keeps the old key, and the next poll reads again.
    pub(super) async fn follow_epoch_key(&mut self, observed: &Observed) {
        if observed.epoch == self.key_epoch || self.cfg.follow.pq_key_id.is_some() {
            return;
        }
        // `WatchConfig::validate` has parsed the vault, so a config the watcher runs on always holds an address.
        let vault: Address = self.cfg.custody.vault.parse().expect("WatchConfig::validate parses custody.vault");
        match operator_key_id(&self.chain, &self.cfg.follow, vault, observed).await {
            Ok(key_id) => {
                self.following.follow_key(key_id);
                self.key_epoch = observed.epoch;
            }
            Err(e) => warn!(
                epoch = observed.epoch,
                "the ML-DSA-65 key id of the vault's new signer epoch did not read: {e:#}"
            ),
        }
    }

    /// Checks the ML-DSA half of the head `LogHeads` holds, once per head, when the copy does not hold its link, under
    /// the key the copy's seals by the vault's signer verified under: a half that does not verify was signed by the
    /// ECDSA key alone. A head whose half cannot be checked is judged as posted, its page saying so, and checked again
    /// at the next poll.
    pub(super) async fn check_head(&mut self, observed: &Observed) {
        let Some((seq, link)) = observed.head else { return };
        let head = (observed.epoch, (seq, link));
        if self.head_checked.as_ref().is_some_and(|(checked, _)| *checked == head) {
            return;
        }
        let Some(follower) = self.following.follower() else { return };
        if follower.replica().link_at(seq).is_some_and(|held| held.link == link) {
            return;
        }
        let key = follower.replica().signer_pq_key(&observed.signer).cloned();
        match self.chain.head_verdict(observed.at, head, key.as_ref()).await {
            Ok(verdict) => (self.head_checked, self.head_unread) = (Some((head, verdict)), None),
            Err(e) if self.head_unread != Some(head) => {
                warn!(seq, "the posted head's ML-DSA half could not be checked, so it is judged as posted: {e:#}");
                self.head_unread = Some(head);
            }
            Err(_) => {}
        }
    }
}

impl<C: WatchChain> Watcher<'_, C> {
    /// Notes a poll whose chain read failed (`note_unreadable`), and lets go of the block the last poll read: nothing
    /// acts on it until a poll reads again, as a range filling the copy on a posting's standing there.
    pub(super) fn unread(&mut self, e: &anyhow::Error) {
        note_unreadable(&mut self.unreadable, self.cfg.log_grace, e);
        self.observed = None;
    }

    /// Reads what the checkpoint store keeps of each posting not yet matched or read, then again of each the judge
    /// asked to (`reread`), which keep up to half of the poll's reads: at most `chain::MAX_WINDOWS_PER_POLL` a poll, at
    /// the agreed block of `observed`, noting that block's finalized one beside each record. A read that fails is tried
    /// at the next poll, its posting judged only then on what it holds. What a posting no longer judged had is let go.
    pub(super) async fn read_stored(&mut self, observed: &Observed) {
        let mut postings: BTreeSet<(u64, B256)> =
            self.scan.events().iter().map(|event| (event.seq, event.root)).chain(observed.latest).collect();
        postings.extend(self.open_postings.keys().copied());
        self.stored.retain(|posting, _| postings.contains(posting));
        self.stored_final.retain(|posting, _| postings.contains(posting));
        // The postings read again keep up to half the budget, so first reads that keep failing hold none of them back.
        let kept = self.reread.len().min(chain::MAX_WINDOWS_PER_POLL / 2);
        let unread: Vec<(u64, B256)> = postings
            .iter()
            .filter(|posting| !self.matched.contains(*posting) && !self.stored.contains_key(*posting))
            .copied()
            .take(chain::MAX_WINDOWS_PER_POLL - kept)
            .collect();
        // A record read again replaces the one held only once the read succeeds.
        let again = rereads(&mut self.reread, &postings, chain::MAX_WINDOWS_PER_POLL - unread.len());
        for posting in unread.into_iter().chain(again) {
            match self.chain.stored(observed.at, posting.0).await {
                Ok(stored) => {
                    self.stored.insert(posting, stored);
                    match observed.finalized {
                        Some(finalized) => self.stored_final.insert(posting, finalized.number),
                        None => self.stored_final.remove(&posting),
                    };
                }
                Err(e) => warn!(seq = posting.0, "what the checkpoint store keeps could not be read: {e:#}"),
            }
        }
    }
}

/// Takes from the front of `queue` up to `budget` postings still among `postings`, and lets go of those no longer
/// judged: a posting read again goes to the back when the judge asks again, so each gets its turn however many wait.
pub(super) fn rereads(
    queue: &mut VecDeque<(u64, B256)>,
    postings: &BTreeSet<(u64, B256)>,
    budget: usize,
) -> Vec<(u64, B256)> {
    queue.retain(|posting| postings.contains(posting));
    let take = budget.min(queue.len());
    queue.drain(..take).collect()
}
