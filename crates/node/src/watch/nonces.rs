//! This module stores a sender's signed transactions on disk until the chain passes their nonces.
//!
//! The watcher's quote challenger, its availability challenger and the voter (`engine vote`) each send from an account
//! of their own. Each saves every transaction that it signs to a file of its own before it stores the transaction in
//! memory or sends it. A restart therefore never loses a nonce that a transaction may hold. A failed save of the file
//! is an error (`Unsaved`), and a transaction that could not be stored is never sent. The two challengers stop the
//! watcher on a failed save. The voter's poll fails with `vote_failed`, and the poll after it tries again.
//!
//! # How transactions are released
//!
//! The mined nonce is the sender's nonce that a vote of the providers shows mined at an agreed block. Only the chain
//! releases a stored transaction, once its mined nonce passes the transaction's nonce. A transaction that every
//! provider rejected at its first send holds no nonce, so it is released at once.
//!
//! A sender sees to its stored transactions every `RESEND_MS`. A gap below the lowest stored nonce can open, for
//! example after a reorganisation undid a released transaction. Once such a gap has stood for `RESEND_MS`, the sender
//! fills it with transfers of nothing.
//!
//! The file records the deployment, by chain and vault or contract, that it was stored for. A start rejects a file that
//! stores transactions for another deployment. When the sender's key changes, the transactions that the old account
//! signed are released.
//!
//! This module only stores the transactions. Each sender decides what to do with one that holds the others back: the
//! quote challenger in `quotes::checker::held`, and the others in `nonces::sender`.

use std::ops::Range;
use std::path::{Path, PathBuf};

use alloy::primitives::{Address, B256};
use anyhow::Context;
use engine_core::types::Millis;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::watch::availability::chain::AvailabilityChain;
use crate::watch::prove::account::{Gas, Sent};
use crate::watch::quotes::state::write_whole;

pub(crate) mod sender;

/// How often a sender sees to the stored transactions that hold the others back, by its clock, 30 s. A gap below the
/// lowest stored nonce is filled once it has stood this long.
pub(crate) const RESEND_MS: Millis = 30_000;
/// The least gas that a transfer of nothing is given, 21,000, as a floor under the providers' estimate.
pub(crate) const TRANSFER_GAS: u64 = 21_000;

/// A stored transaction: the signed transaction itself, and whatever its sender records with it.
pub(crate) trait Holds: Clone + std::fmt::Debug + PartialEq + Serialize + DeserializeOwned {
    /// Returns the signed transaction.
    fn sent(&self) -> &Sent;
}

/// What a sender's file stores.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, bound = "S: Holds")]
struct Kept<S> {
    chain_id: u64,
    /// The vault for the quote challenger, and the contract that the sender calls for the others.
    #[serde(rename = "vault")]
    contract: Address,
    /// The account that signed the stored transactions.
    account: Option<Address>,
    /// The signed transactions whose nonce the chain had not passed at the last read, in the order in which they were
    /// signed.
    sent: Vec<S>,
}

impl<S> Kept<S> {
    /// Returns an empty store for the deployment of chain `chain_id` and vault or contract `contract`.
    fn empty((chain_id, contract): (u64, Address)) -> Self {
        Self { chain_id, contract, account: None, sent: Vec::new() }
    }
}

/// A failed save of the stored transactions. A transaction that is not on disk could be lost at a restart while it
/// holds its nonce, so a transaction that could not be stored is never sent.
#[derive(Debug)]
pub(crate) struct Unsaved;

impl std::fmt::Display for Unsaved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the sender's kept transactions could not be saved")
    }
}

/// A sender's transactions that may still hold a nonce.
pub(crate) struct Nonces<S> {
    path: PathBuf,
    kept: Kept<S>,
    /// When the sender last saw to the stored transactions, by its clock. It is `None` at a start, so the first poll
    /// sees to them.
    tended_ms: Option<Millis>,
    /// The nonces below the lowest stored nonce that the chain had not passed at the last read, which no stored
    /// transaction holds. They are paired with when such a gap was first seen, by the sender's clock.
    gap: Option<(Range<u64>, Millis)>,
}

impl<S: Holds> Nonces<S> {
    /// Opens the transactions that `file` in the directory `dir` stores for the deployment of chain `chain_id` and vault
    /// or contract `vault`. A file stored for another deployment that holds no transaction is taken over. `owner` names
    /// the sender in the error for a file stored for another deployment.
    /// Error cases:
    /// - The file cannot be read or does not parse.
    /// - The file stores transactions for another chain or vault, which may still hold the sender's nonces there.
    pub(crate) fn open_file(
        dir: &Path,
        file: &str,
        owner: &str,
        (chain_id, vault): (u64, Address),
    ) -> anyhow::Result<Self> {
        let path = dir.join(file);
        let mut kept = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Kept::empty((chain_id, vault)),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        if (kept.chain_id, kept.contract) != (chain_id, vault) {
            anyhow::ensure!(
                kept.sent.is_empty(),
                "{} keeps {owner}'s transactions for {} on chain {}, which may still hold its nonces there: once that \
                 chain has passed them, move it aside to watch {vault}",
                path.display(),
                kept.contract,
                kept.chain_id
            );
            kept = Kept::empty((chain_id, vault));
        }
        Ok(Self { path, kept, tended_ms: None, gap: None })
    }

    /// Returns the stored transactions, oldest first.
    pub(crate) fn kept(&self) -> &[S] {
        &self.kept.sent
    }

    /// Stores `signed`, which `account` signed, on disk and then in memory, before it is sent. Releases the
    /// transactions that another account signed.
    /// Error cases:
    /// - The file cannot be written (`Unsaved`). Nothing is then stored.
    pub(crate) fn keep(&mut self, account: Address, signed: S) -> anyhow::Result<()> {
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
    pub(crate) fn replace(&mut self, hash: B256, signed: S) -> anyhow::Result<()> {
        let mut kept = self.kept.clone();
        let place = kept.sent.iter_mut().find(|kept| kept.sent().hash == hash).context("no such kept transaction")?;
        *place = signed;
        self.commit(kept)
    }

    /// Releases the transactions whose nonce is below `mined`, because the chain has passed those nonces. Returns the
    /// released transactions.
    /// Error cases:
    /// - The file cannot be written (`Unsaved`). Nothing is then released.
    pub(crate) fn release(&mut self, mined: u64) -> anyhow::Result<Vec<S>> {
        let mut kept = self.kept.clone();
        let (released, held) = kept.sent.into_iter().partition(|signed| signed.sent().nonce < mined);
        kept.sent = held;
        if self.kept.sent.len() != kept.sent.len() {
            self.commit(kept)?;
        }
        Ok(released)
    }

    /// Releases the transaction `hash`, which every provider rejected. Such a transaction holds no nonce.
    /// Error cases:
    /// - The file cannot be written (`Unsaved`). Nothing is then released.
    pub(crate) fn forget(&mut self, hash: B256) -> anyhow::Result<()> {
        let mut kept = self.kept.clone();
        kept.sent.retain(|signed| signed.sent().hash != hash);
        self.commit(kept)
    }

    /// Applies `change` to the stored transaction `hash`, in memory and then on disk. Does nothing when no stored
    /// transaction has that hash. `change` sets only what a sender records with a transaction, which holds no nonce.
    /// Memory therefore changes first, so a quote challenger's count is never taken twice.
    /// Error cases:
    /// - The file cannot be written (`Unsaved`).
    pub(crate) fn note(&mut self, hash: B256, change: impl FnOnce(&mut S)) -> anyhow::Result<()> {
        let Some(signed) = self.kept.sent.iter_mut().find(|signed| signed.sent().hash == hash) else { return Ok(()) };
        change(signed);
        write_whole(&self.path, &serde_json::to_vec(&self.kept)?).context(Unsaved)
    }

    /// Returns whether the stored transactions are due to be seen to at `now_ms`, by the sender's clock. They are due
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

    /// Records that a read at `now_ms`, by the sender's clock, showed the chain past the nonces below `mined`. A gap
    /// that no stored transaction holds can lie between `mined` and the lowest stored nonce. That happens, for example,
    /// after a reorganisation undid a released transaction. The gap is timed from when it was first seen.
    pub(crate) fn saw_mined(&mut self, mined: u64, now_ms: Millis) {
        let lowest = self.kept.sent.iter().map(|signed| signed.sent().nonce).min();
        self.gap = lowest.filter(|lowest| mined < *lowest).map(|lowest| {
            let since = self.gap.as_ref().map_or(now_ms, |(_, since)| *since);
            (mined..lowest, since)
        });
    }

    /// Returns the gap below the lowest stored nonce, once it has stood for `RESEND_MS` at `now_ms`, by the sender's
    /// clock. Such a gap held a transaction that landed and was released, and that a reorganisation then undid.
    /// Nothing sends that transaction again.
    pub(crate) fn gap(&self, now_ms: Millis) -> Option<Range<u64>> {
        let (gap, since) = self.gap.as_ref()?;
        (now_ms.saturating_sub(*since) >= RESEND_MS).then(|| gap.clone())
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
    fn commit(&mut self, kept: Kept<S>) -> anyhow::Result<()> {
        write_whole(&self.path, &serde_json::to_vec(&kept)?).context(Unsaved)?;
        self.kept = kept;
        Ok(())
    }
}

/// Returns the fees of a replacement for a transaction that paid `kept`, at gas limit `limit`, given the chain's gas
/// price and priority fee `(price, priority)`. The fees are an eighth more than the transaction paid, plus one. An
/// eighth more is the least that a provider accepts as a replacement. Where the chain's fees at that time are more,
/// the fees are the chain's. The priority fee is at most the fee cap.
pub(crate) fn raised(kept: Gas, (price, priority): (u128, u128), limit: u64) -> (u128, u128) {
    let bump = |fee: u128| fee.saturating_add(fee / 8).saturating_add(1);
    let max_fee = Gas::at(price, priority, limit).max_fee.max(bump(kept.max_fee));
    (max_fee, priority.max(bump(kept.priority)).min(max_fee))
}

/// Returns whether a receipt that the providers agree on shows any of `hashes` mined, reverted or not. Also returns
/// the first hash that a receipt shows landed. A read that fails counts as no receipt.
pub(crate) async fn receipts(chain: &impl AvailabilityChain, hashes: &[B256]) -> (bool, Option<B256>) {
    let (mut mined, mut succeeded) = (false, None);
    for hash in hashes {
        match chain.landed(*hash).await {
            Ok(Some((true, _))) => {
                mined = true;
                succeeded = succeeded.or(Some(*hash));
            }
            Ok(Some((false, _))) => mined = true,
            Ok(None) | Err(_) => {}
        }
    }
    (mined, succeeded)
}
