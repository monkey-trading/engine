//! The challenger's kept transactions. Each transaction the quote check's challenger signs, a challenge, a bond's
//! approval or a transfer that replaces one, is kept in `nonces.json` before it is kept in memory or goes out, so a
//! restart never loses a nonce it may hold; any save of the file that fails stops the watcher (`Unsaved`). While the
//! nonce voted mined at a poll's agreed block has not passed the nonce of one kept, the challenger sends nothing new:
//! no two of its transactions take one nonce, and only the chain lets one go, never what a read of the vote shows of a
//! challenge. One every provider refused at its first send holds no nonce and is let go at once. What is done with one
//! that holds the others back is the checker's (`checker::held`). The file names the deployment it was kept for, and a
//! start refuses one that keeps transactions for another; those another account signed, whose key was changed since,
//! are let go.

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
/// How often a transaction that holds the others back is seen to, by the watcher's clock.
pub(crate) const RESEND_MS: Millis = 30_000;

/// What a kept transaction is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Approval,
    Challenge,
    /// A transfer of nothing to the challenger itself, in the place of a challenge that no longer stands.
    Transfer,
}

/// A transaction the challenger signed, kept until the chain passes its nonce.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Signed {
    pub sent: Sent,
    pub kind: Kind,
    /// The quote whose challenge it is, or was signed for, the checkpoint that covers the quote and the rule set that
    /// judged it.
    pub quote: Quoted,
    pub checkpoint: CheckpointId,
    pub rules: u64,
    /// When it, or the first it replaced, was kept, by the agreed block's time in seconds.
    pub kept_at: u64,
    /// The hashes of the challenge transactions it stands for: its own, or those it replaced.
    #[serde(default)]
    pub challenges: Vec<B256>,
    /// Whether the challenge it stands for is counted, or reverted, which counts nothing.
    #[serde(default)]
    pub counted: bool,
    /// What every provider said in refusing its last send, while they do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

/// What `nonces.json` keeps.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Kept {
    chain_id: u64,
    vault: Address,
    /// The account that signed them.
    account: Option<Address>,
    /// The transactions signed whose nonce the chain was last read not to have passed, in the order they were signed.
    sent: Vec<Signed>,
}

/// A save of the kept transactions that failed, which stops the watcher: one not on disk could be lost to a restart
/// while it holds its nonce.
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
    /// When those that hold the others back were last seen to, by the watcher's clock; none at a start, so the first
    /// poll sees to them.
    tended_ms: Option<Millis>,
    /// The nonces below the lowest kept one that the chain was last read not to have passed, which nothing kept holds,
    /// and when, by the watcher's clock, such a gap was first seen.
    gap: Option<(Range<u64>, Millis)>,
}

impl Nonces {
    /// The transactions the data directory `dir` keeps for the deployment of chain `chain_id` and vault `vault`. A file
    /// kept for another deployment that keeps none is taken over.
    /// Error cases:
    /// - the file cannot be read or does not parse, or keeps transactions for another chain or vault, which may still
    ///   hold the challenger's nonces there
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
        Ok(Self { path, kept, tended_ms: None, gap: None })
    }

    /// The transactions kept, oldest first.
    pub(crate) fn kept(&self) -> &[Signed] {
        &self.kept.sent
    }

    /// Keeps `signed`, which `account` signed, on disk and then in memory, before it goes out; those another account
    /// signed are let go.
    /// Error cases:
    /// - the file cannot be written (`Unsaved`), which keeps nothing
    pub(crate) fn keep(&mut self, account: Address, signed: Signed) -> anyhow::Result<()> {
        let mut kept = self.kept.clone();
        if kept.account != Some(account) {
            (kept.account, kept.sent) = (Some(account), Vec::new());
        }
        kept.sent.push(signed);
        self.commit(kept)
    }

    /// Puts `signed` in the place of the kept transaction `hash`, on disk and then in memory, before it goes out.
    /// Error cases:
    /// - the file cannot be written (`Unsaved`), which changes nothing
    pub(crate) fn replace(&mut self, hash: B256, signed: Signed) -> anyhow::Result<()> {
        let mut kept = self.kept.clone();
        let place = kept.sent.iter_mut().find(|kept| kept.sent.hash == hash).context("no such kept transaction")?;
        *place = signed;
        self.commit(kept)
    }

    /// Lets go of the transactions whose nonce is below `mined`, the nonce the chain has passed: those it lets go.
    /// Error cases:
    /// - the file cannot be written (`Unsaved`), which lets nothing go
    pub(crate) fn release(&mut self, mined: u64) -> anyhow::Result<Vec<Signed>> {
        let mut kept = self.kept.clone();
        let (released, held) = kept.sent.into_iter().partition(|signed| signed.sent.nonce < mined);
        kept.sent = held;
        if self.kept.sent.len() != kept.sent.len() {
            self.commit(kept)?;
        }
        Ok(released)
    }

    /// Lets go of the transaction `hash`, which every provider refused, so it holds no nonce.
    /// Error cases:
    /// - the file cannot be written (`Unsaved`), which lets nothing go
    pub(crate) fn forget(&mut self, hash: B256) -> anyhow::Result<()> {
        let mut kept = self.kept.clone();
        kept.sent.retain(|signed| signed.sent.hash != hash);
        self.commit(kept)
    }

    /// Changes the kept transaction `hash` as `change` does, in memory and then on disk: what it changes, its count and
    /// its refusal, holds no nonce, so memory goes first, and the count is never taken twice.
    /// Error cases:
    /// - the file cannot be written (`Unsaved`)
    pub(crate) fn note(&mut self, hash: B256, change: impl FnOnce(&mut Signed)) -> anyhow::Result<()> {
        let Some(signed) = self.kept.sent.iter_mut().find(|signed| signed.sent.hash == hash) else { return Ok(()) };
        change(signed);
        write_whole(&self.path, &serde_json::to_vec(&self.kept)?).context(Unsaved)
    }

    /// Whether the transactions that hold the others back are due to be seen to at `now_ms`, by the watcher's clock,
    /// every `RESEND_MS`; noted as seen to when they are.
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

    /// Notes that the chain was read at `now_ms`, by the watcher's clock, to have passed the nonces below `mined`: a
    /// gap between it and the lowest kept nonce, which nothing kept holds, as after a reorganisation undid a
    /// transaction let go, is timed from when it was first seen.
    pub(crate) fn saw_mined(&mut self, mined: u64, now_ms: Millis) {
        let lowest = self.kept.sent.iter().map(|signed| signed.sent.nonce).min();
        self.gap = lowest.filter(|lowest| mined < *lowest).map(|lowest| {
            let since = self.gap.as_ref().map_or(now_ms, |(_, since)| *since);
            (mined..lowest, since)
        });
    }

    /// The gap below the lowest kept nonce, once it has stood `RESEND_MS` by `now_ms`, the watcher's clock: a
    /// transaction landed and let go that a reorganisation undid, which nothing sends again.
    pub(crate) fn gap(&self, now_ms: Millis) -> Option<Range<u64>> {
        let (gap, since) = self.gap.as_ref()?;
        (now_ms.saturating_sub(*since) >= RESEND_MS).then(|| gap.clone())
    }

    /// Notes that a transaction just went out, so those kept are next seen to `RESEND_MS` from `now_ms`.
    pub(crate) fn sent_at(&mut self, now_ms: Millis) {
        self.tended_ms = Some(now_ms);
    }

    /// The account that signed the kept transactions.
    pub(crate) fn account(&self) -> Option<Address> {
        self.kept.account
    }

    /// Writes `kept` whole, then takes it as what is kept.
    /// Error cases:
    /// - the file cannot be written (`Unsaved`), which keeps what was kept
    fn commit(&mut self, kept: Kept) -> anyhow::Result<()> {
        write_whole(&self.path, &serde_json::to_vec(&kept)?).context(Unsaved)?;
        self.kept = kept;
        Ok(())
    }
}
