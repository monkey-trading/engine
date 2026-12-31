//! This module sends the calls of the voter (`engine vote`) and of the watcher's availability challenger through their
//! stored transactions (`watch::nonces`).
//!
//! Before the sender broadcasts a call, it stores the signed transaction on disk. It then waits for the transaction's
//! receipt. A transaction that a receipt shows mined, landed or reverted, takes its nonce. Any other transaction may
//! still be pending at its nonce, because its broadcast went unanswered or its receipt did not show in time. While
//! such a transaction is stored, the sender signs nothing new (`Held`), so no call takes that nonce again. Each call is
//! signed above the nonce of every stored transaction, as well as at or above the nonce mined at its agreed block.
//!
//! At each poll (`Sender::tend`), the sender releases the transactions whose nonces the chain has passed. Every
//! `RESEND_MS`, it sends again each stored transaction that no receipt shows mined. It signs the transaction again at
//! higher fees once the chain's gas price has passed its fee cap. It also fills a gap below the stored nonces with
//! transfers of nothing to itself.

use std::path::Path;
use std::time::Duration;

use alloy::primitives::{Address, Bytes};
use anyhow::Context;
use engine_core::types::Millis;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::custody::BlockRef;
use crate::dispute::chain::Refusal;
use crate::watch::availability::account::{Failed, broadcast, sign_above};
use crate::watch::availability::chain::{AvailabilityChain, BroadcastRefused};
use crate::watch::nonces::{Holds, Nonces, TRANSFER_GAS, Unsaved, raised, receipts};
use crate::watch::prove::account::{Account, Gas, Sent};

/// A transaction that the sender signed, stored until the chain passes its nonce.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pending {
    pub sent: Sent,
    /// Whether a receipt that the providers agree on showed the transaction mined, landed or reverted. Such a
    /// transaction holds back nothing, though it stays stored until the chain passes its nonce.
    #[serde(default)]
    pub mined: bool,
}

impl Holds for Pending {
    fn sent(&self) -> &Sent {
        &self.sent
    }
}

/// A call that the sender did not sign, because a transaction that it signed may still be pending at the nonce named.
#[derive(Debug)]
pub(crate) struct Held(pub u64);

impl std::fmt::Display for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "a transaction this account signed may still be pending at nonce {}, so nothing new is signed until the chain \
             passes it",
            self.0
        )
    }
}

impl std::error::Error for Held {}

/// An account that sends calls, and the transactions it signed that may still hold a nonce.
pub(crate) struct Sender {
    pub account: Account,
    nonces: Nonces<Pending>,
    /// The start of the sender's clock, which `RESEND_MS` and a gap's wait count from.
    started: tokio::time::Instant,
}

impl Sender {
    /// Opens the sender of `account`, whose transactions `file` in the directory `dir` stores for the deployment of
    /// chain `chain_id` and contract `contract`. `owner` names the sender in an error.
    /// Error cases:
    /// - as `Nonces::open_file`'s
    pub(crate) fn open(
        account: Account,
        (dir, file): (&Path, &str),
        owner: &str,
        deployment: (u64, Address),
    ) -> anyhow::Result<Self> {
        let nonces = Nonces::open_file(dir, file, owner, deployment)?;
        Ok(Self { account, nonces, started: tokio::time::Instant::now() })
    }

    /// Returns the lowest nonce of a stored transaction that no receipt shows mined, `None` when there is none. While
    /// there is one, the sender signs nothing new.
    pub(crate) fn pending(&self) -> Option<u64> {
        self.nonces.kept().iter().filter(|pending| !pending.mined).map(|pending| pending.sent.nonce).min()
    }

    /// Sees to the stored transactions at the agreed block `at`, as the module doc describes. Returns whether a stored
    /// transaction may still be pending (`pending`). Releases every transaction that another account signed.
    /// Error cases:
    /// - The stored transactions cannot be saved (`Unsaved`).
    pub(crate) async fn tend(&mut self, chain: &impl AvailabilityChain, at: BlockRef) -> anyhow::Result<bool> {
        let account = self.account.address;
        if self.nonces.account().is_some_and(|signer| signer != account) && !self.nonces.kept().is_empty() {
            info!(signer = ?self.nonces.account(), %account, "the transactions another account signed hold back none");
            self.nonces.release(u64::MAX)?;
        }
        if self.nonces.kept().is_empty() {
            return Ok(false);
        }
        let mined = match chain.nonce(at, account).await {
            Ok(mined) => mined,
            Err(e) => {
                warn!(%account, "whether the account's kept transactions hold a nonce cannot be read: {e:#}");
                return Ok(self.pending().is_some());
            }
        };
        self.nonces.release(mined)?;
        let now_ms = self.now_ms();
        self.nonces.saw_mined(mined, now_ms);
        if !self.nonces.due(now_ms) {
            return Ok(self.pending().is_some());
        }
        for nonce in self.nonces.gap(now_ms).into_iter().flatten() {
            match self.fill(chain, nonce).await {
                Err(e) if e.is::<Unsaved>() => return Err(e),
                Err(e) => warn!(%account, nonce, "the nonce below the kept transactions is not filled: {e:#}"),
                Ok(()) => {}
            }
        }
        for pending in self.nonces.kept().to_vec() {
            match self.tend_one(chain, pending).await {
                Err(e) if e.is::<Unsaved>() => return Err(e),
                Err(e) => warn!(%account, "a kept transaction is not seen to this poll: {e:#}"),
                Ok(()) => {}
            }
        }
        Ok(self.pending().is_some())
    }

    /// Calls `to` with `input` and waits up to `wait` for it to land. Returns the block that it landed in. The nonce is
    /// the one voted at the agreed block `at`, plus `earlier`, and above every stored transaction's. The transaction is
    /// stored before it is sent.
    /// Error cases:
    /// - A stored transaction may still be pending (`Failed::Unsent` with `Held`). Nothing is then signed.
    /// - The transaction cannot be stored (`Failed::Unsent` with `Unsaved`). Nothing is then sent.
    /// - What happened to the transaction cannot be stored (`Failed::Sent` with `Unsaved`).
    /// - The other cases of `account::broadcast`.
    pub(crate) async fn call(
        &mut self,
        chain: &impl AvailabilityChain,
        at: (BlockRef, u64),
        to: Address,
        input: Bytes,
        wait: Duration,
    ) -> Result<u64, Failed> {
        if let Some(nonce) = self.pending() {
            return Err(Failed::Unsent(Held(nonce).into()));
        }
        let floor = self.nonces.kept().iter().map(|kept| kept.sent.nonce + 1).max().unwrap_or(0);
        let sent = sign_above(&self.account, chain, at, floor, to, input).await.map_err(Failed::Unsent)?;
        let hash = sent.hash;
        self.nonces.keep(self.account.address, Pending { sent: sent.clone(), mined: false }).map_err(Failed::Unsent)?;
        self.nonces.sent_at(self.now_ms());
        let landed = broadcast(chain, &sent, wait).await;
        let stored = match &landed {
            Ok(_) => self.nonces.note(hash, |kept| kept.mined = true),
            Err(Failed::Sent(e)) if e.is::<Refusal>() => self.nonces.note(hash, |kept| kept.mined = true),
            Err(Failed::Unsent(e)) if e.is::<BroadcastRefused>() => self.nonces.forget(hash),
            Err(_) => Ok(()),
        };
        stored.map_err(Failed::Sent)?;
        landed
    }

    /// Fills `nonce`, below every stored transaction, with a transfer of nothing to the account itself at the chain's
    /// fees. No stored transaction holds that nonce, and nothing sends again the transaction there that a
    /// reorganisation undid, so the transfer takes its place. The transfer is stored before it is sent.
    /// Error cases:
    /// - The fees or a transfer's estimate cannot be read.
    /// - The transfer cannot be stored (`Unsaved`).
    async fn fill(&mut self, chain: &impl AvailabilityChain, nonce: u64) -> anyhow::Result<()> {
        let account = self.account.address;
        let (price, priority) = chain.fees().await?;
        let estimate = chain.estimate(account, account, Bytes::new()).await?.context("a transfer the chain refuses")?;
        let gas = Gas::at(price, priority, TRANSFER_GAS.max(estimate.saturating_add(estimate / 4)));
        let sent = self.account.sign(nonce, gas, account, Bytes::new());
        let hash = sent.hash;
        warn!(%account, nonce, %hash, "a nonce below the kept transactions that nothing holds is filled with a transfer of nothing");
        self.nonces.keep(account, Pending { sent: sent.clone(), mined: false })?;
        if let Err(e) = chain.send(&sent.raw).await {
            warn!(%account, nonce, %hash, "the transfer that fills a nonce did not go out: {e:#}");
        }
        Ok(())
    }

    /// Sends the stored transaction `pending` again, unless a receipt shows it mined. Signs it again at higher fees
    /// first once the chain's gas price has passed its fee cap. The replacement is stored before it is sent.
    /// Error cases:
    /// - The fees cannot be read, or the transaction cannot be signed again.
    /// - The receipt's outcome or the replacement cannot be stored (`Unsaved`).
    async fn tend_one(&mut self, chain: &impl AvailabilityChain, pending: Pending) -> anyhow::Result<()> {
        if pending.mined {
            return Ok(());
        }
        let (account, hash, nonce) = (self.account.address, pending.sent.hash, pending.sent.nonce);
        let hashes: Vec<_> = std::iter::once(hash).chain(pending.sent.superseded.iter().copied()).collect();
        if receipts(chain, &hashes).await.0 {
            return self.nonces.note(hash, |kept| kept.mined = true);
        }
        let kept = Account::gas_of(&pending.sent)?;
        let fees = chain.fees().await?;
        let out = if kept.max_fee >= fees.0 {
            pending.sent
        } else {
            let (max_fee, priority) = raised(kept, fees, kept.limit);
            let resigned = self.account.resign(&pending.sent, (max_fee, priority))?;
            info!(%account, nonce, max_fee, "the chain's gas price has passed a kept transaction's fee cap: it is signed again at higher fees");
            self.nonces.replace(hash, Pending { sent: resigned.clone(), mined: false })?;
            resigned
        };
        info!(%account, nonce, hash = %out.hash, "a kept transaction is not mined yet: it is sent again");
        if let Err(e) = chain.send(&out.raw).await {
            warn!(%account, nonce, hash = %out.hash, "a kept transaction did not go out again: {e:#}");
        }
        Ok(())
    }

    /// Returns the time since the sender opened, in milliseconds.
    fn now_ms(&self) -> Millis {
        Millis::try_from(self.started.elapsed().as_millis()).unwrap_or(Millis::MAX)
    }
}

#[cfg(test)]
mod tests;
