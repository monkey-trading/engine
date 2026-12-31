//! This module sends the calls of the voter (`engine vote`) and of the watcher's availability challenger through their
//! stored transactions (`watch::nonces`).
//!
//! Before the sender broadcasts a call, it stores the signed transaction on disk. It then waits for the transaction's
//! receipt. A transaction that a receipt shows mined, landed or reverted, takes its nonce. Any other transaction may
//! still be pending at its nonce. Its broadcast went unanswered, or its receipt did not show in time. While such a
//! transaction is stored, the sender signs nothing new (`Held`), so no call takes that nonce again. Each call is
//! signed above the nonce of every stored transaction. It is also signed at or above the nonce mined at its agreed
//! block.
//!
//! At each poll (`Sender::tend`), the sender releases the transactions whose nonces the chain has passed. Every
//! `RESEND_MS`, it reads each stored transaction's receipt again. It sends again each transaction that no receipt
//! shows mined, a mined one whose receipt a reorganisation took away included. It signs a transaction again at higher
//! fees once the chain's gas price has passed its fee cap. It also fills a gap below the stored nonces with transfers
//! of nothing to itself. Once a transaction has held the sender back for `HELD_FOR`, it pages the alert that its caller
//! names, until the chain passes the nonce.
//!
//! The quote challenger's checker sees to its own stored transactions (`quotes::checker::held`), and differs in two
//! ways. It holds back new calls while any stored transaction's nonce is unpassed, a mined one included. This sender
//! holds back only while a transaction may be pending, so one poll can send several calls. The checker also reads the
//! balance before it fills a gap or raises fees. The availability chain gives no balance, so this sender sends
//! regardless, and logs a provider's rejection of a transaction that the balance cannot pay.
//!
//! This module only sends. Each caller decides what a held call means for its own steps.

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

/// How long a transaction that may still be pending holds the sender back, by block time, before the sender pages its
/// alert: ten minutes.
const HELD_FOR: u64 = 600;

/// A transaction that the sender signed, stored until the chain passes its nonce.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pending {
    pub sent: Sent,
    /// Whether a receipt that the providers agree on last showed the transaction mined, landed or reverted. Such a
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
    /// The sender's name in its logs, and the alert that a long hold pages.
    owner: &'static str,
    alert: &'static str,
    /// The nonce of the transaction that holds the sender back, and the block time when a poll first found it so.
    held_since: Option<(u64, u64)>,
    /// Whether the hold's alert is raised. It is `None` at a start, so the first poll resolves an episode that an
    /// earlier run left open.
    paged: Option<bool>,
}

impl Sender {
    /// Opens the sender of `account`, whose transactions `file` in the directory `dir` stores for the deployment of
    /// chain `chain_id` and contract `contract`. `owner` names the sender in its logs and errors, and `alert` is the
    /// alert that a long hold pages.
    /// Error cases:
    /// - as `Nonces::open_file`'s
    pub(crate) fn open(
        account: Account,
        (dir, file): (&Path, &str),
        (owner, alert): (&'static str, &'static str),
        deployment: (u64, Address),
    ) -> anyhow::Result<Self> {
        let nonces = Nonces::open_file(dir, file, owner, deployment)?;
        let started = tokio::time::Instant::now();
        Ok(Self { account, nonces, started, owner, alert, held_since: None, paged: None })
    }

    /// Returns the lowest nonce of a stored transaction that no receipt shows mined, `None` when there is none. While
    /// there is one, the sender signs nothing new.
    pub(crate) fn pending(&self) -> Option<u64> {
        self.nonces.kept().iter().filter(|pending| !pending.mined).map(|pending| pending.sent.nonce).min()
    }

    /// Sees to the stored transactions at the agreed block `at`, whose time is `time` in seconds, as the module doc
    /// describes. Returns whether a stored transaction may still be pending (`pending`). Releases every transaction
    /// that another account signed.
    /// Error cases:
    /// - The stored transactions cannot be saved (`Unsaved`).
    pub(crate) async fn tend(
        &mut self,
        chain: &impl AvailabilityChain,
        (at, time): (BlockRef, u64),
    ) -> anyhow::Result<bool> {
        let tended = self.see_to(chain, at).await;
        self.page_held(time);
        tended?;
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

    /// Releases, fills and sends again the stored transactions at the agreed block `at`, as the module doc describes.
    /// `tend` then pages or resolves the alert.
    /// Error cases:
    /// - The stored transactions cannot be saved (`Unsaved`).
    async fn see_to(&mut self, chain: &impl AvailabilityChain, at: BlockRef) -> anyhow::Result<()> {
        let account = self.account.address;
        let owner = self.owner;
        if self.nonces.account().is_some_and(|signer| signer != account) && !self.nonces.kept().is_empty() {
            info!(signer = ?self.nonces.account(), %account, "the transactions that another account of {owner} signed hold back none");
            self.nonces.release(u64::MAX)?;
        }
        if self.nonces.kept().is_empty() {
            return Ok(());
        }
        let mined = match chain.nonce(at, account).await {
            Ok(mined) => mined,
            Err(e) => {
                warn!(%account, "whether the kept transactions of {owner} hold a nonce cannot be read: {e:#}");
                return Ok(());
            }
        };
        self.nonces.release(mined)?;
        let now_ms = self.now_ms();
        self.nonces.saw_mined(mined, now_ms);
        if !self.nonces.due(now_ms) {
            return Ok(());
        }
        for nonce in self.nonces.gap(now_ms).into_iter().flatten() {
            match self.fill(chain, nonce).await {
                Err(e) if e.is::<Unsaved>() => return Err(e),
                Err(e) => {
                    warn!(%account, nonce, "the nonce below the kept transactions of {owner} is not filled: {e:#}")
                }
                Ok(()) => {}
            }
        }
        for pending in self.nonces.kept().to_vec() {
            match self.tend_one(chain, pending).await {
                Err(e) if e.is::<Unsaved>() => return Err(e),
                Err(e) => warn!(%account, "a kept transaction of {owner} is not seen to this poll: {e:#}"),
                Ok(()) => {}
            }
        }
        Ok(())
    }

    /// Pages the sender's alert once a transaction that may still be pending has held it back for `HELD_FOR` by block
    /// time `time`, in seconds. Resolves it once none holds the sender back.
    fn page_held(&mut self, time: u64) {
        let (account, owner, alert) = (self.account.address, self.owner, self.alert);
        let Some(nonce) = self.pending() else {
            if self.paged.replace(false) != Some(false) {
                info!(alert_resolved = alert, %account, "no transaction that {owner} signed holds back its calls");
            }
            self.held_since = None;
            return;
        };
        let since = match self.held_since {
            Some((held, since)) if held == nonce => since,
            _ => time,
        };
        self.held_since = Some((nonce, since));
        let held_for = time.saturating_sub(since);
        if held_for >= HELD_FOR && self.paged.replace(true) != Some(true) {
            warn!(
                alert,
                %account,
                nonce,
                "a transaction that {owner} signed has held back every new call for {held_for} s, since the chain has \
                 not used its nonce {nonce}"
            );
        }
    }

    /// Fills `nonce`, below every stored transaction, with a transfer of nothing to the account itself at the chain's
    /// fees. No stored transaction holds that nonce, and nothing sends again the transaction there that a
    /// reorganisation undid. The transfer therefore takes its place. It is stored before it is sent.
    /// Error cases:
    /// - The fees or a transfer's estimate cannot be read.
    /// - The transfer cannot be stored (`Unsaved`).
    async fn fill(&mut self, chain: &impl AvailabilityChain, nonce: u64) -> anyhow::Result<()> {
        let (account, owner) = (self.account.address, self.owner);
        let (price, priority) = chain.fees().await?;
        let estimate = chain.estimate(account, account, Bytes::new()).await?.context("a transfer the chain refuses")?;
        let gas = Gas::at(price, priority, TRANSFER_GAS.max(estimate.saturating_add(estimate / 4)));
        let sent = self.account.sign(nonce, gas, account, Bytes::new());
        let hash = sent.hash;
        warn!(
            %account,
            nonce,
            %hash,
            "a nonce below the kept transactions of {owner} that nothing holds is filled with a transfer of nothing"
        );
        self.nonces.keep(account, Pending { sent: sent.clone(), mined: false })?;
        if let Err(e) = chain.send(&sent.raw).await {
            warn!(%account, nonce, %hash, "the transfer that fills a nonce did not go out: {e:#}");
        }
        Ok(())
    }

    /// Reads the receipts of the stored transaction `pending` again, and sends it again unless a receipt shows it
    /// mined. A transaction stored as mined whose receipt is gone, as after a reorganisation, may be pending again. It
    /// is signed again at higher fees first once the chain's gas price has passed its fee cap. The replacement is
    /// stored before it is sent.
    /// Error cases:
    /// - The fees cannot be read, or the transaction cannot be signed again.
    /// - The receipt's outcome or the replacement cannot be stored (`Unsaved`).
    async fn tend_one(&mut self, chain: &impl AvailabilityChain, pending: Pending) -> anyhow::Result<()> {
        let (account, owner, hash, nonce) = (self.account.address, self.owner, pending.sent.hash, pending.sent.nonce);
        let hashes: Vec<_> = std::iter::once(hash).chain(pending.sent.superseded.iter().copied()).collect();
        let mined = receipts(chain, &hashes).await.0;
        if mined != pending.mined {
            if !mined {
                warn!(%account, nonce, %hash, "a kept transaction of {owner} shows no receipt any more: it may be pending again");
            }
            self.nonces.note(hash, |kept| kept.mined = mined)?;
        }
        if mined {
            return Ok(());
        }
        let kept = Account::gas_of(&pending.sent)?;
        let fees = chain.fees().await?;
        let out = if kept.max_fee >= fees.0 {
            pending.sent
        } else {
            let (max_fee, priority) = raised(kept, fees, kept.limit);
            let resigned = self.account.resign(&pending.sent, (max_fee, priority))?;
            info!(
                %account,
                nonce,
                max_fee,
                "the chain's gas price has passed the fee cap of a kept transaction of {owner}: it is signed again at \
                 higher fees"
            );
            self.nonces.replace(hash, Pending { sent: resigned.clone(), mined: false })?;
            resigned
        };
        info!(%account, nonce, hash = %out.hash, "a kept transaction of {owner} is not mined yet: it is sent again");
        if let Err(e) = chain.send(&out.raw).await {
            warn!(%account, nonce, hash = %out.hash, "a kept transaction of {owner} did not go out again: {e:#}");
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
