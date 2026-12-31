//! This module defines the transactions that the quote challenger stores in `nonces.json`, through the watcher's
//! shared store (`watch::nonces`).
//!
//! The quote check's challenger signs three kinds of transaction. They are a challenge, a bond's approval, and a
//! transfer of nothing that replaces one of those. While the mined nonce has not passed a stored transaction's nonce,
//! the challenger sends nothing new. No two of its transactions therefore take one nonce. A read of the vote that shows
//! a challenge does not release one. Any failed save of the file stops the watcher (`Unsaved`).
//!
//! This module only defines the transactions. The checker decides what to do with one that holds the others back
//! (`checker::held`).

use std::path::Path;

use alloy::primitives::{Address, B256};
use serde::{Deserialize, Serialize};

use crate::watch::nonces::Holds;
pub(crate) use crate::watch::nonces::Unsaved;
use crate::watch::prove::account::Sent;
use crate::watch::quotes::checker::Quoted;
use crate::watch::quotes::judged::CheckpointId;

const FILE: &str = "nonces.json";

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

impl Holds for Signed {
    fn sent(&self) -> &Sent {
        &self.sent
    }
}

/// The quote challenger's transactions that may still hold a nonce, stored in `nonces.json`.
pub(crate) type Nonces = crate::watch::nonces::Nonces<Signed>;

impl Nonces {
    /// Opens the transactions that the data directory `dir` stores for the deployment of chain `chain_id` and vault
    /// `vault`. A file stored for another deployment that holds no transaction is taken over.
    /// Error cases:
    /// - The file cannot be read or does not parse.
    /// - The file stores transactions for another chain or vault, which may still hold the challenger's nonces there.
    pub(crate) fn open(dir: &Path, deployment: (u64, Address)) -> anyhow::Result<Self> {
        Self::open_file(dir, FILE, "the quote challenger", deployment)
    }
}
