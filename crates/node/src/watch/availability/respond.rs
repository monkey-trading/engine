//! The watcher's answers to availability challenges, with `[availability.responder]`. The node's responder
//! (`crate::availability::Responder`) runs over the watcher's copy of the log, as a copy, so it answers once a third of
//! a challenge's deadline has passed and stops once another publisher's range stands. It reads the chain through the
//! custody quorum, and sends from an account of the watcher's own: a key read once from the file the section names,
//! each call signed at the nonce voted at an agreed block and the chain's fees, sent to every custody provider and
//! waited for.

use std::path::PathBuf;
use std::sync::Mutex;

use alloy::primitives::{Address, B256, Bytes};
use anyhow::{Context, anyhow, bail};
use serde::Deserialize;
use tokio::time::{Instant, sleep};

use crate::availability::chain::{PENDING_LIMIT, RECEIPT_POLL, RECEIPT_WAIT, Sending};
use crate::availability::{Feed, LogSource, Responder};
use crate::custody::{StandbyReader, WatchReader};
use crate::standby::Follower;
use crate::watch::WatchConfig;
use crate::watch::availability::chain::AvailabilityChain;
use crate::watch::prove::account::{Account, Gas};

/// The most gas a transaction's limit names, its margin included: Arbitrum's per-transaction limit.
const MAX_LIMIT: u64 = 32_000_000;

/// The account the watcher publishes challenged ranges from: funded with ether for gas.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResponderSection {
    /// A file holding the account's secp256k1 private key in hex, read once at the start and never logged: an account
    /// apart from every other the watcher sends from, which the start refuses to share (`apart`).
    pub key_file: PathBuf,
}

/// The watcher's responder and the feed that hands it the copy.
pub(crate) struct WatchResponder {
    responder: Responder<StandbyReader, AccountSending>,
    feed: Feed,
}

impl WatchResponder {
    /// The responder `cfg`'s `[availability.responder]` names, if any.
    /// Error cases:
    /// - the key file cannot be read, or the custody section does not build a reader
    pub(crate) fn for_config(cfg: &WatchConfig) -> anyhow::Result<Option<Self>> {
        let Some(section) = &cfg.availability else { return Ok(None) };
        let Some(responder) = &section.responder else { return Ok(None) };
        let account =
            Account::load(&responder.key_file, cfg.custody.chain_id).context("[availability.responder] key_file")?;
        let relayer = account.address;
        let reader = StandbyReader::connect_named(&cfg.custody, cfg.log_heads, "availability")?;
        let chain = WatchReader::connect(&cfg.custody, cfg.log_heads).context("the custody quorum")?;
        let sending = AccountSending { account, chain, last: Mutex::new(None), pending: Mutex::new(None) };
        let (feed, fed) = tokio::sync::watch::channel(None);
        // The watcher's loop paces the polls.
        let poll = std::time::Duration::ZERO;
        Ok(Some(Self {
            responder: Responder::following(reader, sending, (section.contract, relayer), fed, poll),
            feed,
        }))
    }

    /// One poll over `follower`'s copy, or over none while the watcher follows nothing. The feed changes only when the
    /// copy does, so the responder keeps what it read of the copy between polls.
    pub(crate) async fn step(&mut self, follower: Option<&Follower>) {
        let log = follower.map(|follower| {
            let (dir, manifest) = follower.log_source();
            LogSource::copy(dir, manifest)
        });
        self.feed.send_if_modified(|held| {
            let same = match (&*held, &log) {
                (Some(held), Some(log)) => held.dir == log.dir && held.manifest.same_channel(&log.manifest),
                (None, None) => true,
                _ => false,
            };
            if !same {
                *held = log;
            }
            !same
        });
        if let Err(e) = self.responder.step().await {
            tracing::warn!("the watcher's availability responder's poll failed: {e:#}");
        }
    }
}

/// Sends from the watcher's responder account. A call that has not landed when its wait ends stays pending, and no
/// later call goes out until it lands or counts as dropped (`settle`).
pub(crate) struct AccountSending {
    account: Account,
    chain: WatchReader,
    /// The nonce of the last call that landed, which the voted nonce of a block before it may not count yet.
    last: Mutex<Option<u64>>,
    /// The call sent that has not landed, with its nonce and when it went out.
    pending: Mutex<Option<(B256, u64, Instant)>>,
}

impl AccountSending {
    /// Records that the call at `nonce` landed, or that none is pending.
    fn landed(&self, nonce: Option<u64>) {
        *self.pending.lock().expect("the pending call's lock is never poisoned") = None;
        if let Some(nonce) = nonce {
            let mut last = self.last.lock().expect("the last nonce's lock is never poisoned");
            *last = Some(last.map_or(nonce, |last| last.max(nonce)));
        }
    }
}

impl Sending for AccountSending {
    async fn send(&self, to: Address, data: Vec<u8>) -> anyhow::Result<u64> {
        let input = Bytes::from(data);
        let from = self.account.address;
        let gas = self.chain.estimate(from, to, input.clone()).await?;
        let gas = gas.ok_or_else(|| anyhow!("the chain would refuse the call to {to}"))?;
        let at = self.chain.observe().await?.at;
        let voted = self.chain.nonce(at, from).await?;
        let after_last = self.last.lock().expect("the last nonce's lock is never poisoned").map(|last| last + 1);
        let nonce = after_last.map_or(voted, |after| after.max(voted));
        let (price, priority) = self.chain.fees().await?;
        let limit = gas.saturating_add(gas / 4).min(MAX_LIMIT);
        let sent = self.account.sign(nonce, Gas::at(price, priority, limit), to, input);
        self.chain.send(&sent.raw).await?;
        let waited = Instant::now();
        *self.pending.lock().expect("the pending call's lock is never poisoned") = Some((sent.hash, nonce, waited));
        loop {
            match self.chain.landed(sent.hash).await? {
                Some((ok, block)) => {
                    self.landed(Some(nonce));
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

    async fn settle(&self) -> anyhow::Result<Option<u64>> {
        let pending = *self.pending.lock().expect("the pending call's lock is never poisoned");
        let Some((hash, nonce, sent)) = pending else { return Ok(None) };
        match self.chain.landed(hash).await? {
            Some((_, block)) => {
                self.landed(Some(nonce));
                Ok(Some(block))
            }
            None if sent.elapsed() >= PENDING_LIMIT => {
                // A dropped call took no nonce, so the next goes out at the voted nonce again.
                self.landed(None);
                *self.last.lock().expect("the last nonce's lock is never poisoned") = nonce.checked_sub(1);
                tracing::warn!(%hash, "a publication call never landed: it counts as dropped");
                Ok(None)
            }
            None => bail!("the publication's transaction {hash} is still pending"),
        }
    }
}
