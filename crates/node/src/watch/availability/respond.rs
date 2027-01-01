//! The watcher's answers to availability challenges, with `[availability.responder]`.
//!
//! The node's responder (`crate::availability::Responder`) runs over the watcher's copy of the log, as a copy. So it
//! answers once a third of a challenge's deadline has passed, and it stops once another publisher's range stands. It
//! reads the chain through the custody quorum. It sends from an account of the watcher's own, whose key it reads once
//! from the file the section names. Each call is signed at a voted nonce and the chain's fees, sent to every custody
//! provider and waited for.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use alloy::primitives::{Address, B256, Bytes};
use anyhow::{Context, anyhow, bail};
use serde::Deserialize;
use tokio::time::{Instant, sleep};
use tracing::warn;

use crate::availability::chain::{PENDING_LIMIT, RECEIPT_POLL, RECEIPT_WAIT, Sending};
use crate::availability::{Feed, Responder};
use crate::custody::{StandbyReader, WatchReader};
use crate::vote::chain::VoteChain;
use crate::watch::WatchConfig;
use crate::watch::availability::account::MAX_LIMIT;
use crate::watch::prove::account::{Account, Gas};

/// The account the watcher publishes challenged ranges from. It is funded with ether for gas.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResponderSection {
    /// A file holding the account's secp256k1 private key in hex, read once at the start and never logged. The account
    /// must differ from every other account the watcher sends from. The watcher does not start when it does not
    /// (`apart`).
    pub key_file: PathBuf,
}

/// How long publications may fail one after another before the watcher's status shows the responder as failing: ten
/// minutes, more than the wait of several calls. A call that fails now and then, as one that lands late does, is no
/// failure for the status.
pub(in crate::watch) const FAILING_AFTER: Duration = Duration::from_secs(10 * 60);

/// What the watcher's status shows of the responder: whether its last publication landed and when, and since when
/// publications have failed. The sender writes it, and the watcher's status reads it.
#[derive(Debug, Default)]
pub(crate) struct Health(Mutex<Outcome>);

#[derive(Debug, Default)]
struct Outcome {
    /// When the last publication landed, in milliseconds since the Unix epoch, none before the first.
    landed_at_ms: Option<u64>,
    /// When the publications began to fail one after another, and why the last one failed.
    failing: Option<(Instant, String)>,
}

impl Health {
    /// Notes that a publication call landed.
    pub(in crate::watch) fn landed(&self) {
        let mut outcome = self.0.lock().expect("the responder's health lock is never poisoned");
        outcome.landed_at_ms = Some(crate::watch::status::unix_ms(std::time::SystemTime::now()));
        outcome.failing = None;
    }

    /// Notes that a publication call failed, for `why`. The failures that follow one another keep the first's time.
    pub(in crate::watch) fn failed(&self, why: String, now: Instant) {
        let mut outcome = self.0.lock().expect("the responder's health lock is never poisoned");
        let since = outcome.failing.as_ref().map_or(now, |(since, _)| *since);
        outcome.failing = Some((since, why));
    }

    /// Returns why the responder's check is failing at `now`, for the watcher's status, or none while it works. It
    /// fails while publications have failed one after another for `FAILING_AFTER`.
    pub(in crate::watch) fn failing(&self, now: Instant) -> Option<String> {
        let outcome = self.0.lock().expect("the responder's health lock is never poisoned");
        let (since, why) = outcome.failing.as_ref()?;
        let failed_for = now.saturating_duration_since(*since);
        (failed_for >= FAILING_AFTER).then(|| {
            let landed = outcome
                .landed_at_ms
                .map_or_else(|| "none has landed".to_owned(), |at| format!("the last landed at {at} ms"));
            format!("the responder's publications have failed for {} s, and {landed}: {why}", failed_for.as_secs())
        })
    }
}

/// The watcher's responder, with the feed that each step hands the watcher's copy through (`Watcher::step`). The
/// watcher spawns the responder as a task of its own. A publication that waits for its calls to land therefore delays
/// none of the loop's work. The loop's blocking work delays none of the responder's either.
pub(crate) type WatchResponder = (Responder<StandbyReader, AccountSending>, Feed, Arc<Health>);

/// Returns the responder that `cfg`'s `[availability.responder]` section configures, if any. It polls at the
/// watcher's `poll_interval`.
/// Error cases:
/// - the key file cannot be read, or the custody section does not build a reader
pub(crate) fn for_config(cfg: &WatchConfig) -> anyhow::Result<Option<WatchResponder>> {
    let Some(section) = &cfg.availability else { return Ok(None) };
    let Some(responder) = &section.responder else { return Ok(None) };
    let account =
        Account::load(&responder.key_file, cfg.custody.chain_id).context("[availability.responder] key_file")?;
    let relayer = account.address;
    let reader = StandbyReader::connect_named(&cfg.custody, cfg.log_heads, "availability")?;
    let chain = WatchReader::connect(&cfg.custody, cfg.log_heads).context("the custody quorum")?;
    let sending = AccountSending::new(account, chain);
    let health = sending.health.clone();
    let (feed, fed) = tokio::sync::watch::channel(None);
    let addresses = (section.contract, relayer);
    Ok(Some((Responder::following(reader, sending, addresses, fed, cfg.poll_interval), feed, health)))
}

/// Sends from the watcher's responder account over `chain`.
///
/// A call that has not landed when its wait ends stays pending. No later call goes out until it lands or counts as
/// dropped (`settle`). Each call's nonce is voted at an agreed block no older than the block the last call landed in,
/// so a call never reuses the nonce of one that landed. After a reorganisation or a dropped call, the voted nonce is
/// the chain's own, so a nonce left unused is used again.
pub(crate) struct AccountSending<C = WatchReader> {
    account: Account,
    chain: C,
    /// The block the last call landed in.
    landed_at: Mutex<u64>,
    /// The call that may have gone out and has not landed, with when it was sent and how long it may stay pending.
    pending: Mutex<Option<(B256, Instant, Duration)>>,
    /// Whether the publications land, for the watcher's status.
    health: Arc<Health>,
}

impl<C: VoteChain + Send + Sync> AccountSending<C> {
    /// Returns a sender from `account` over `chain` that has sent nothing yet.
    pub(crate) fn new(account: Account, chain: C) -> Self {
        Self { account, chain, landed_at: Mutex::new(0), pending: Mutex::new(None), health: Arc::default() }
    }

    /// Records that a call landed in `block`, or with none that no call is pending.
    fn landed(&self, block: Option<u64>) {
        *self.pending.lock().expect("the pending call's lock is never poisoned") = None;
        if let Some(block) = block {
            let mut landed_at = self.landed_at.lock().expect("the landed block's lock is never poisoned");
            *landed_at = (*landed_at).max(block);
        }
    }

    /// Returns the account's nonce, voted at the first agreed block at or past the one the last call landed in.
    /// Error cases:
    /// - no agreed block reaches it within a call's wait, or no quorum on the nonce
    async fn nonce(&self) -> anyhow::Result<u64> {
        let floor = *self.landed_at.lock().expect("the landed block's lock is never poisoned");
        let waited = Instant::now();
        loop {
            let (at, _) = self.chain.agreed().await?;
            if at.number >= floor {
                return self.chain.nonce(at, self.account.address).await;
            }
            if waited.elapsed() >= RECEIPT_WAIT {
                bail!("the agreed block {} trails block {floor}, where the last publication call landed", at.number);
            }
            sleep(RECEIPT_POLL).await;
        }
    }
}

impl<C: VoteChain + Send + Sync> Sending for AccountSending<C> {
    async fn send(&self, to: Address, data: Vec<u8>) -> anyhow::Result<u64> {
        let sent = self.publish(to, data).await;
        match &sent {
            Ok(_) => self.health.landed(),
            Err(e) => self.health.failed(format!("{e:#}"), Instant::now()),
        }
        sent
    }

    async fn settle(&self) -> anyhow::Result<Option<u64>> {
        let pending = *self.pending.lock().expect("the pending call's lock is never poisoned");
        let Some((hash, sent, limit)) = pending else { return Ok(None) };
        match self.chain.landed(hash).await? {
            Some((_, block)) => {
                self.landed(Some(block));
                Ok(Some(block))
            }
            None if sent.elapsed() >= limit => {
                self.landed(None);
                warn!(%hash, "a publication call never landed: it counts as dropped");
                Ok(None)
            }
            None => bail!("the publication's transaction {hash} is still pending"),
        }
    }
}

impl<C: VoteChain + Send + Sync> AccountSending<C> {
    /// Signs a call of `data` to `to`, sends it and waits for it to land; the block it landed in.
    /// Error cases:
    /// - the chain would refuse the call, the nonce, fees or send fail, the call reverts, or it has not landed in a
    ///   call's wait
    async fn publish(&self, to: Address, data: Vec<u8>) -> anyhow::Result<u64> {
        let input = Bytes::from(data);
        let gas = self.chain.estimate(self.account.address, to, input.clone()).await?;
        let gas = gas.ok_or_else(|| anyhow!("the chain would refuse the call to {to}"))?;
        let nonce = self.nonce().await?;
        let (price, priority) = self.chain.fees().await?;
        let limit = gas.saturating_add(gas / 4).min(MAX_LIMIT);
        let sent = self.account.sign(nonce, Gas::at(price, priority, limit), to, input);
        // The call is recorded before it goes out. A provider can accept the call even though every reply is an error,
        // and the call may land later.
        let waited = Instant::now();
        *self.pending.lock().expect("the pending call's lock is never poisoned") =
            Some((sent.hash, waited, PENDING_LIMIT));
        if let Err(e) = self.chain.send(&sent.raw).await {
            // Every provider rejected the call, so it most likely never went out. It counts as dropped once a call's
            // wait passes with no receipt.
            *self.pending.lock().expect("the pending call's lock is never poisoned") =
                Some((sent.hash, waited, RECEIPT_WAIT));
            return Err(e);
        }
        loop {
            match self.chain.landed(sent.hash).await? {
                Some((ok, block)) => {
                    self.landed(Some(block));
                    if !ok {
                        bail!("the publication's transaction {} reverted", sent.hash);
                    }
                    return Ok(block);
                }
                None if waited.elapsed() >= RECEIPT_WAIT => {
                    bail!("the publication's transaction {} has not landed", sent.hash)
                }
                None => sleep(RECEIPT_POLL).await,
            }
        }
    }
}

#[cfg(test)]
mod tests;
