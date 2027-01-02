//! A restart's recovered approvals not yet loaded. One whose latest authorization had expired by the log's
//! last command is dormant: no signer epoch and no restart signs it again unasked, so it is due only on its
//! account's request, and no later approval waits for it. The others, never signed or holding an
//! authorization still usable, are live: nothing after the oldest live one is signed until it is loaded. The
//! live ones load first, in FIFO order, then the dormant ones, so a restart's first new withdrawal waits
//! for the approvals of the last authorization lifetime, not for every approval the log holds.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use engine_core::types::AccountId;

use crate::sequencer::checkpoints::BacklogEntry;
use crate::sequencer::{Sequencer, SignedWithdrawal};

/// The recovered approvals not yet loaded, each kind in FIFO order.
#[derive(Default)]
pub(in crate::sequencer) struct Backlog {
    live: VecDeque<BacklogEntry>,
    dormant: VecDeque<BacklogEntry>,
    /// The expiry of each waiting approval's latest authorization, in Unix seconds, or `None` when the log holds none.
    /// It holds the approvals in `live` and `dormant`, by key, for a payout reissue request's lookup.
    expiries: BTreeMap<(AccountId, u64), Option<u64>>,
    /// The approvals not yet loaded whose account's reissue request the log queued, in protocol version `V128` and
    /// later (`payouts::reissues`). Each is due for a new authorization once it loads.
    requested: BTreeSet<(AccountId, u64)>,
}

impl FromIterator<BacklogEntry> for Backlog {
    /// A backlog of `entries`, all live until `set_aside` sorts them.
    fn from_iter<I: IntoIterator<Item = BacklogEntry>>(entries: I) -> Self {
        let live: VecDeque<BacklogEntry> = entries.into_iter().collect();
        let expiries = live.iter().map(|(key, _, latest)| (*key, expiry(latest.as_ref()))).collect();
        Self { live, dormant: VecDeque::new(), expiries, requested: BTreeSet::new() }
    }
}

impl Backlog {
    /// Moves the live approvals whose latest authorization expired by `now`, in unix seconds, to the
    /// dormant ones, each kind keeping its order.
    fn set_aside(&mut self, now: u64) {
        let expired = |(_, _, latest): &BacklogEntry| {
            latest
                .as_ref()
                .and_then(|withdrawal| withdrawal.authorization.as_ref())
                .is_some_and(|auth| auth.expires_at <= now)
        };
        let (dormant, live) = std::mem::take(&mut self.live).into_iter().partition(expired);
        (self.live, self.dormant) = (live, dormant);
    }

    /// The next approval to load: the oldest live one, then the oldest dormant one.
    pub(in crate::sequencer) fn pop_front(&mut self) -> Option<BacklogEntry> {
        let entry = self.live.pop_front().or_else(|| self.dormant.pop_front())?;
        self.expiries.remove(&entry.0);
        Some(entry)
    }

    /// The oldest live approval not yet loaded, which every later release waits for.
    pub(in crate::sequencer) fn oldest_live(&self) -> Option<&BacklogEntry> {
        self.live.front()
    }

    /// Whether every recovered approval is loaded.
    pub(in crate::sequencer) fn is_empty(&self) -> bool {
        self.live.is_empty() && self.dormant.is_empty()
    }

    /// How many recovered approvals wait to be loaded.
    #[cfg(test)]
    pub(in crate::sequencer) fn len(&self) -> usize {
        self.live.len() + self.dormant.len()
    }

    /// The approvals waiting to be loaded, the live ones first.
    pub(in crate::sequencer) fn iter(&self) -> impl Iterator<Item = &BacklogEntry> {
        self.live.iter().chain(&self.dormant)
    }

    /// Returns the expiry of the latest authorization of the approval `key`, in Unix seconds, if the approval waits to
    /// be loaded. The inner value is `None` when the log holds no authorization for it. The outer value is `None` when
    /// the approval does not wait to be loaded.
    pub(in crate::sequencer) fn latest_expiry(&self, key: &(AccountId, u64)) -> Option<Option<u64>> {
        self.expiries.get(key).copied()
    }

    /// Records that the log queued a reissue request for the approval `key`, which waits to be loaded.
    pub(in crate::sequencer) fn request(&mut self, key: (AccountId, u64)) {
        self.requested.insert(key);
    }

    /// Returns whether the log queued a reissue request for the approval `key` since it was recovered.
    pub(in crate::sequencer) fn is_requested(&self, key: &(AccountId, u64)) -> bool {
        self.requested.contains(key)
    }

    /// Returns whether the log queued a reissue request for the approval `key`, and forgets the request, as the approval
    /// loads.
    pub(in crate::sequencer) fn take_request(&mut self, key: &(AccountId, u64)) -> bool {
        self.requested.remove(key)
    }
}

/// Returns the expiry of `latest`'s authorization, in Unix seconds, or `None` when it has none.
fn expiry(latest: Option<&SignedWithdrawal>) -> Option<u64> {
    latest.and_then(|withdrawal| withdrawal.authorization.as_ref()).map(|authorization| authorization.expires_at)
}

impl Sequencer {
    /// Sets the recovered backlog's dormant approvals behind its live ones, as of the engine's last
    /// command, then loads its first window (`load_backlog`).
    /// Error cases:
    /// - as `load_backlog`
    pub(in crate::sequencer) fn recover_backlog(&mut self) -> anyhow::Result<()> {
        if let Some(gate) = &mut self.gate {
            gate.backlog.set_aside(u64::try_from(self.engine.now() / 1_000).unwrap_or_default());
        }
        self.load_backlog()
    }
}
