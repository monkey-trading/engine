//! The challenger's nonces. Each transaction the quote check's challenger signs, a challenge or a bond's approval, is
//! kept in `nonces.json` before it goes out, and while the nonce voted mined at a poll's agreed block has not passed
//! the nonce of one kept, the challenger sends nothing new: no two of its transactions take one nonce, and only the
//! chain lets one go, never what a read of the vote shows of a challenge. A transaction kept is let go once the mined
//! nonce passes its own, or at once where every provider refused its broadcast, which holds no nonce. While one holds
//! the others back it is sent again every `RESEND_MS` while no receipt shows it mined, so one no provider took is mined
//! all the same. Those of another account than the challenger's, whose key was changed since, hold nothing back.

use std::path::{Path, PathBuf};

use alloy::primitives::{Address, B256};
use anyhow::Context;
use engine_core::types::Millis;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::custody::BlockRef;
use crate::watch::availability::chain::AvailabilityChain;
use crate::watch::prove::account::Sent;
use crate::watch::quotes::state::write_whole;

const FILE: &str = "nonces.json";
/// How often a transaction that holds the others back is sent again, by the watcher's clock.
const RESEND_MS: Millis = 30_000;

/// What `nonces.json` keeps.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Kept {
    /// The account that signed them.
    account: Option<Address>,
    /// The transactions signed whose nonce the chain was last read not to have passed, in the order they were signed.
    sent: Vec<Sent>,
}

/// The challenger's transactions that may still hold a nonce.
pub(crate) struct Nonces {
    path: PathBuf,
    kept: Kept,
    /// When those that hold the others back were last sent again, or first found holding them, by the watcher's clock.
    resent_ms: Option<Millis>,
}

impl Nonces {
    /// The transactions the data directory `dir` keeps.
    /// Error cases:
    /// - the file cannot be read or does not parse
    pub(crate) fn open(dir: &Path) -> anyhow::Result<Self> {
        let path = dir.join(FILE);
        let kept = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Kept::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        Ok(Self { path, kept, resent_ms: None })
    }

    /// Keeps `sent`, which `account` signed, before it goes out; those another account signed are let go.
    /// Error cases:
    /// - the file cannot be written
    pub(crate) fn keep(&mut self, account: Address, sent: &Sent) -> anyhow::Result<()> {
        if self.kept.account != Some(account) {
            self.kept = Kept { account: Some(account), sent: Vec::new() };
        }
        self.kept.sent.push(sent.clone());
        self.write()
    }

    /// Lets go of the transaction `hash`, which every provider refused, so it holds no nonce.
    /// Error cases:
    /// - the file cannot be written
    pub(crate) fn forget(&mut self, hash: B256) -> anyhow::Result<()> {
        self.kept.sent.retain(|sent| sent.hash != hash);
        self.write()
    }

    /// Whether a transaction `account` signed may still hold its nonce, as the nonce voted mined at the agreed block
    /// `at` shows, at `now_ms` by the watcher's clock: those it passed are let go, and those left are sent again once
    /// `RESEND_MS` has passed since they last were, unless a receipt shows them mined.
    /// Error cases:
    /// - the mined nonce cannot be read, or the file cannot be written
    pub(crate) async fn hold(
        &mut self,
        chain: &impl AvailabilityChain,
        at: BlockRef,
        account: Address,
        now_ms: Millis,
    ) -> anyhow::Result<bool> {
        if self.kept.sent.is_empty() {
            self.resent_ms = None;
            return Ok(false);
        }
        if self.kept.account != Some(account) {
            info!(
                signer = ?self.kept.account,
                challenger = %account,
                "the transactions another challenger account signed hold back none of this one's"
            );
            self.kept = Kept { account: Some(account), sent: Vec::new() };
            self.write()?;
            return Ok(false);
        }
        let mined = chain.nonce(at, account).await?;
        let before = self.kept.sent.len();
        self.kept.sent.retain(|sent| sent.nonce >= mined);
        if self.kept.sent.len() != before {
            self.write()?;
        }
        if self.kept.sent.is_empty() {
            self.resent_ms = None;
            return Ok(false);
        }
        let last = *self.resent_ms.get_or_insert(now_ms);
        if now_ms.saturating_sub(last) >= RESEND_MS {
            self.resent_ms = Some(now_ms);
            for sent in &self.kept.sent {
                // One a receipt shows mined holds its nonce only until the agreed block reaches it.
                if matches!(chain.landed(sent.hash).await, Ok(Some(_))) {
                    continue;
                }
                info!(
                    nonce = sent.nonce,
                    hash = %sent.hash,
                    "the challenger's transaction is not mined yet: it is sent again, and the challenger sends nothing \
                     new until the chain passes its nonce"
                );
                if let Err(e) = chain.send(&sent.raw).await {
                    let (nonce, hash) = (sent.nonce, sent.hash);
                    warn!(nonce, hash = %hash, "the challenger's transaction did not go out again: {e:#}");
                }
            }
        }
        Ok(true)
    }

    /// The transactions kept.
    #[cfg(test)]
    pub(crate) fn kept(&self) -> &[Sent] {
        &self.kept.sent
    }

    /// Writes the file whole.
    /// Error cases:
    /// - it cannot be written
    fn write(&self) -> anyhow::Result<()> {
        write_whole(&self.path, &serde_json::to_vec(&self.kept)?)
    }
}
