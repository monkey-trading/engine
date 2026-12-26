//! What a poll reads beside the walk of the vault's events: the ML-DSA half of the head `LogHeads` holds, and what the
//! checkpoint store keeps of each posting.

use std::collections::BTreeSet;

use alloy::primitives::B256;
use tracing::warn;

use crate::custody::Observed;
use crate::watch::Watcher;
use crate::watch::chain::{self, WatchChain};

impl<C: WatchChain> Watcher<'_, C> {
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
    /// Reads what the checkpoint store keeps of each posting not yet matched or read, at most
    /// `chain::MAX_WINDOWS_PER_POLL` a poll, at the agreed block of `observed`; a read that fails is tried at the next
    /// poll, its posting judged only then. What a posting no longer judged had is let go.
    pub(super) async fn read_stored(&mut self, observed: &Observed) {
        let mut postings: BTreeSet<(u64, B256)> =
            self.scan.events().iter().map(|event| (event.seq, event.root)).chain(observed.latest).collect();
        postings.extend(self.open_postings.keys().copied());
        self.stored.retain(|posting, _| postings.contains(posting));
        let unread =
            postings.iter().filter(|posting| !self.matched.contains(*posting) && !self.stored.contains_key(*posting));
        for posting in unread.copied().take(chain::MAX_WINDOWS_PER_POLL).collect::<Vec<_>>() {
            match self.chain.stored(observed.at, posting.0).await {
                Ok(stored) => _ = self.stored.insert(posting, stored),
                Err(e) => warn!(seq = posting.0, "what the checkpoint store keeps could not be read: {e:#}"),
            }
        }
    }
}
