//! This module stores the challenger's signed transactions in `nonces.json`.
//!
//! The quote check's challenger signs three kinds of transaction. They are a challenge, a bond's approval, and a
//! transfer of nothing that replaces one of those. Each signed transaction is saved to `nonces.json` before it is
//! stored in memory or sent. A restart therefore never loses a nonce that a transaction may hold. Any failed save of
//! the file stops the watcher (`Unsaved`).
//!
//! # How transactions are released
//!
//! The mined nonce is the challenger's nonce that a vote of the providers shows mined at a poll's agreed block. While
//! the mined nonce has not passed a stored transaction's nonce, the challenger sends nothing new. No two of its
//! transactions therefore take one nonce. Only the chain releases a stored transaction. A read of the vote that shows a
//! challenge does not release one. A transaction that every provider rejected at its first send holds no nonce, so it
//! is released at once.
//!
//! The checker sees to the stored transactions every `RESEND_MS`. A gap below the lowest stored nonce can open, for
//! example after a reorganisation undid a released transaction. Once such a gap has stood for `RESEND_MS`, the checker
//! fills it with transfers of nothing.
//!
//! The file records the deployment, by chain and vault, that it was stored for. A start rejects a file that stores
//! transactions for another deployment. When the challenger's key changes, the transactions that the old account signed
//! are released.
//!
//! This module only stores the transactions. The checker decides what to do with one that holds the others back
//! (`checker::held`).

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

use alloy::primitives::{Address, B256};
use anyhow::Context;
use engine_core::types::Millis;
use serde::{Deserialize, Serialize};

use crate::watch::prove::account::Sent;
use crate::watch::quotes::checker::Quoted;
use crate::watch::quotes::judged::CheckpointId;
use crate::watch::quotes::state::write_whole;

const FILE: &str = "nonces.json";
/// The most released challenges stored for their count, 64. Past it, the oldest is let go uncounted. Each needs a
/// receipt read that fails at its release, so the list stays short.
const MAX_UNCOUNTED: usize = 64;
/// How often the checker sees to the stored transactions that hold the others back, by the watcher's clock, 30 s. A gap
/// below the lowest stored nonce is filled once it has stood this long.
pub(crate) const RESEND_MS: Millis = 30_000;

/// The kind of a stored transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Approval,
    Challenge,
    /// A transfer of nothing to the challenger itself. It replaces a challenge that does not stand, or fills a nonce
    /// below the stored transactions that nothing holds.
    Transfer,
}

/// A transaction that the challenger signed, stored until the chain passes its nonce.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Signed {
    pub sent: Sent,
    pub kind: Kind,
    /// The quote that the transaction challenges, or was signed for. `checkpoint` is the checkpoint that covers the
    /// quote, and `rules` is the version of the rule set that judged it.
    pub quote: Quoted,
    pub checkpoint: CheckpointId,
    pub rules: u64,
    /// When this transaction, or the first transaction it replaced, was stored, by the agreed block's time in seconds.
    pub kept_at: u64,
    /// The hashes of the challenge transactions that this transaction stands for. They are its own hash, or the hashes
    /// of the transactions it replaced.
    #[serde(default)]
    pub challenges: Vec<B256>,
    /// Whether the challenge that this transaction stands for needs no further counting. That is the case once the
    /// challenge is counted, or once it reverted, which counts nothing.
    #[serde(default)]
    pub counted: bool,
    /// What every provider said in rejecting the transaction's last send, while they all reject it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

/// What `nonces.json` stores.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Kept {
    chain_id: u64,
    vault: Address,
    /// The account that signed the stored transactions.
    account: Option<Address>,
    /// The signed transactions whose nonce the chain had not passed at the last read, in the order in which they were
    /// signed.
    sent: Vec<Signed>,
    /// The released transactions that stand for an uncounted challenge whose landing no receipt read has settled.
    /// Each stays here until a receipt shows whether the challenge landed, or a search finds it on chain. The
    /// challenges metric therefore still counts a challenge whose receipt could not be read as its nonce passed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    uncounted: Vec<Signed>,
}

/// A failed save of the stored transactions, which stops the watcher. A transaction that is not on disk could be lost
/// at a restart while it holds its nonce.
#[derive(Debug)]
pub(crate) struct Unsaved;

impl std::fmt::Display for Unsaved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the challenger's kept transactions could not be saved")
    }
}

/// The challenger's transactions that may still hold a nonce.
pub(crate) struct Nonces {
    path: PathBuf,
    kept: Kept,
    /// When the checker last saw to the stored transactions, by the watcher's clock. It is `None` at a start, so the
    /// first poll sees to them.
    tended_ms: Option<Millis>,
    /// The nonces below the lowest stored nonce that the chain had not passed at the last read, which no stored
    /// transaction holds. They are paired with when such a gap was first seen, by the watcher's clock.
    gap: Option<(Range<u64>, Millis)>,
    /// The stored challenges whose wait for the checked copy has been logged, by hash. Each wait is logged once.
    waits_logged: BTreeSet<B256>,
}

impl Nonces {
    /// Opens the transactions that the data directory `dir` stores for the deployment of chain `chain_id` and vault
    /// `vault`. A file stored for another deployment that holds no transaction is taken over.
    /// Error cases:
    /// - The file cannot be read or does not parse.
    /// - The file stores transactions for another chain or vault, which may still hold the challenger's nonces there.
    pub(crate) fn open(dir: &Path, (chain_id, vault): (u64, Address)) -> anyhow::Result<Self> {
        let path = dir.join(FILE);
        let mut kept = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Kept { chain_id, vault, ..Kept::default() },
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        if (kept.chain_id, kept.vault) != (chain_id, vault) {
            anyhow::ensure!(
                kept.sent.is_empty(),
                "{} keeps the quote challenger's transactions for vault {} on chain {}, which may still hold its \
                 nonces there: once that chain has passed them, move it aside to watch vault {vault}",
                path.display(),
                kept.vault,
                kept.chain_id
            );
            kept = Kept { chain_id, vault, ..Kept::default() };
        }
        Ok(Self { path, kept, tended_ms: None, gap: None, waits_logged: BTreeSet::new() })
    }

    /// Returns the stored transactions, oldest first.
    pub(crate) fn kept(&self) -> &[Signed] {
        &self.kept.sent
    }

    /// Stores `signed`, which `account` signed, on disk and then in memory, before it is sent. Releases the
    /// transactions that another account signed.
    /// Error cases:
    /// - The file cannot be written (`Unsaved`). Nothing is then stored.
    pub(crate) fn keep(&mut self, account: Address, signed: Signed) -> anyhow::Result<()> {
        let mut kept = self.kept.clone();
        if kept.account != Some(account) {
            (kept.account, kept.sent) = (Some(account), Vec::new());
        }
        kept.sent.push(signed);
        self.commit(kept)
    }

    /// Puts `signed` in the place of the stored transaction `hash`, on disk and then in memory, before it is sent.
    /// Error cases:
    /// - No stored transaction has the hash `hash`.
    /// - The file cannot be written (`Unsaved`). Nothing then changes.
    pub(crate) fn replace(&mut self, hash: B256, signed: Signed) -> anyhow::Result<()> {
        let mut kept = self.kept.clone();
        let place = kept.sent.iter_mut().find(|kept| kept.sent.hash == hash).context("no such kept transaction")?;
        *place = signed;
        self.commit(kept)
    }

    /// Releases the transactions whose nonce is below `mined`, because the chain has passed those nonces. Returns the
    /// released transactions.
    /// Error cases:
    /// - The file cannot be written (`Unsaved`). Nothing is then released.
    pub(crate) fn release(&mut self, mined: u64) -> anyhow::Result<Vec<Signed>> {
        let mut kept = self.kept.clone();
        let (released, held) = kept.sent.into_iter().partition(|signed| signed.sent.nonce < mined);
        kept.sent = held;
        if self.kept.sent.len() != kept.sent.len() {
            self.commit(kept)?;
        }
        Ok(released)
    }

    /// Stores `released`, transactions whose nonce the chain has passed, until their challenges' count is settled. Only
    /// those that stand for an uncounted challenge are stored. Past `MAX_UNCOUNTED`, the oldest are let go.
    /// Error cases:
    /// - The file cannot be written (`Unsaved`). Nothing is then stored.
    pub(crate) fn hold_uncounted(&mut self, released: impl IntoIterator<Item = Signed>) -> anyhow::Result<()> {
        let mut kept = self.kept.clone();
        let before = kept.uncounted.len();
        kept.uncounted.extend(released.into_iter().filter(|signed| !signed.counted && !signed.challenges.is_empty()));
        if kept.uncounted.len() == before {
            return Ok(());
        }
        let excess = kept.uncounted.len().saturating_sub(MAX_UNCOUNTED);
        kept.uncounted.drain(..excess);
        self.commit(kept)
    }

    /// Returns the released transactions whose challenges' count is not settled, oldest first.
    pub(crate) fn uncounted(&self) -> &[Signed] {
        &self.kept.uncounted
    }

    /// Lets go the released transaction `hash` once its challenge's count is settled.
    /// Error cases:
    /// - The file cannot be written (`Unsaved`). Nothing is then let go.
    pub(crate) fn settle_count(&mut self, hash: B256) -> anyhow::Result<()> {
        let mut kept = self.kept.clone();
        kept.uncounted.retain(|signed| signed.sent.hash != hash);
        self.commit(kept)
    }

    /// Releases the transaction `hash`, which every provider rejected. Such a transaction holds no nonce.
    /// Error cases:
    /// - The file cannot be written (`Unsaved`). Nothing is then released.
    pub(crate) fn forget(&mut self, hash: B256) -> anyhow::Result<()> {
        let mut kept = self.kept.clone();
        kept.sent.retain(|signed| signed.sent.hash != hash);
        self.commit(kept)
    }

    /// Applies `change` to the stored transaction `hash`, in memory and then on disk. Does nothing when no stored
    /// transaction has that hash. The fields that `change` sets are the count and the refusal, which hold no nonce.
    /// Memory therefore changes first, so the count is never taken twice.
    /// Error cases:
    /// - The file cannot be written (`Unsaved`).
    pub(crate) fn note(&mut self, hash: B256, change: impl FnOnce(&mut Signed)) -> anyhow::Result<()> {
        let Some(signed) = self.kept.sent.iter_mut().find(|signed| signed.sent.hash == hash) else { return Ok(()) };
        change(signed);
        write_whole(&self.path, &serde_json::to_vec(&self.kept)?).context(Unsaved)
    }

    /// Returns whether the stored transactions are due to be seen to at `now_ms`, by the watcher's clock. They are due
    /// every `RESEND_MS`, and a due result records them as seen to at `now_ms`. Returns false when nothing is stored.
    pub(crate) fn due(&mut self, now_ms: Millis) -> bool {
        if self.kept.sent.is_empty() {
            self.tended_ms = None;
            return false;
        }
        let due = self.tended_ms.is_none_or(|last| now_ms.saturating_sub(last) >= RESEND_MS);
        if due {
            self.tended_ms = Some(now_ms);
        }
        due
    }

    /// Records that a read at `now_ms`, by the watcher's clock, showed the chain past the nonces below `mined`. A gap
    /// that no stored transaction holds can lie between `mined` and the lowest stored nonce. That happens, for example,
    /// after a reorganisation undid a released transaction. The gap is timed from when it was first seen.
    pub(crate) fn saw_mined(&mut self, mined: u64, now_ms: Millis) {
        let lowest = self.kept.sent.iter().map(|signed| signed.sent.nonce).min();
        self.gap = lowest.filter(|lowest| mined < *lowest).map(|lowest| {
            let since = self.gap.as_ref().map_or(now_ms, |(_, since)| *since);
            (mined..lowest, since)
        });
    }

    /// Removes `nonce` from the gap, once a transfer of nothing fills it. The checker fills a gap in ascending order,
    /// so the filled nonce is the gap's first. The gap ends once its last nonce is filled.
    pub(crate) fn filled(&mut self, nonce: u64) {
        if let Some((gap, _)) = &mut self.gap
            && gap.start == nonce
        {
            gap.start += 1;
        }
        if self.gap.as_ref().is_some_and(|(gap, _)| gap.is_empty()) {
            self.gap = None;
        }
    }

    /// Forgets the gap after a read of the mined nonce failed. A gap from an earlier read may be filled already, so the
    /// checker fills nothing until a read shows the gap again.
    pub(crate) fn mined_unread(&mut self) {
        self.gap = None;
    }

    /// Returns the gap below the lowest stored nonce, once it has stood for `RESEND_MS` at `now_ms`, by the watcher's
    /// clock. Such a gap held a transaction that landed and was released, and that a reorganisation then undid.
    /// Nothing sends that transaction again.
    pub(crate) fn gap(&self, now_ms: Millis) -> Option<Range<u64>> {
        let (gap, since) = self.gap.as_ref()?;
        (now_ms.saturating_sub(*since) >= RESEND_MS).then(|| gap.clone())
    }

    /// Records that the stored challenge `hash` waits for the checked copy. Returns true the first time for that
    /// challenge, so the caller logs each wait once. Forgets the waits of transactions that are no longer stored.
    pub(crate) fn note_wait(&mut self, hash: B256) -> bool {
        let stored: BTreeSet<B256> = self.kept.sent.iter().map(|signed| signed.sent.hash).collect();
        self.waits_logged.retain(|logged| stored.contains(logged));
        self.waits_logged.insert(hash)
    }

    /// Records that a transaction was sent at `now_ms`. The stored transactions are next seen to `RESEND_MS` later.
    pub(crate) fn sent_at(&mut self, now_ms: Millis) {
        self.tended_ms = Some(now_ms);
    }

    /// Returns the account that signed the stored transactions.
    pub(crate) fn account(&self) -> Option<Address> {
        self.kept.account
    }

    /// Writes `kept` whole, then holds it in memory as what is stored.
    /// Error cases:
    /// - The file cannot be written (`Unsaved`). What was stored before then stays.
    fn commit(&mut self, kept: Kept) -> anyhow::Result<()> {
        write_whole(&self.path, &serde_json::to_vec(&kept)?).context(Unsaved)?;
        self.kept = kept;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use alloy::primitives::Bytes;
    use k256::ecdsa::SigningKey;

    use super::*;
    use crate::watch::prove::account::{Account, Gas};

    /// Returns a transfer of nothing that the test's account signs at `nonce`.
    fn transfer(account: &Account, nonce: u64) -> Signed {
        let sent = account.sign(nonce, Gas::at(10, 1, 21_000), account.address, Bytes::new());
        let checkpoint = CheckpointId { seq: 5, root: B256::ZERO, prefix: B256::ZERO };
        let quote = (1, 1, "coinbase".to_owned(), "1".to_owned(), 0, None);
        let (challenges, counted, refused) = (Vec::new(), false, None);
        Signed { sent, kind: Kind::Transfer, quote, checkpoint, rules: 1, kept_at: 0, challenges, counted, refused }
    }

    #[test]
    fn a_filled_nonce_leaves_the_gap_and_a_failed_nonce_read_forgets_the_gap() {
        let dir = crate::test_support::scratch_dir("quote-nonces-gap");
        std::fs::create_dir_all(&dir).unwrap();
        let account = Account::from_key(SigningKey::from_slice(&[0x71; 32]).unwrap(), 31_337);
        let mut nonces = Nonces::open(&dir, (31_337, Address::ZERO)).unwrap();
        nonces.keep(account.address, transfer(&account, 2)).unwrap();
        nonces.saw_mined(0, 0);
        assert_eq!(nonces.gap(RESEND_MS), Some(0..2));
        nonces.filled(0);
        assert_eq!(nonces.gap(RESEND_MS), Some(1..2), "the filled nonce leaves the gap");
        nonces.filled(1);
        assert_eq!(nonces.gap(RESEND_MS), None, "the gap ends once its last nonce is filled");
        nonces.saw_mined(0, 0);
        nonces.mined_unread();
        assert_eq!(nonces.gap(RESEND_MS), None, "a failed nonce read forgets the gap");
    }
}
