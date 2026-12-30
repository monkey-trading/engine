//! The watcher's challenger calls: each made from the challenger's own account, a key read once from the file its
//! config names (`watch::prove::account::Account`, the account type the watcher's proofs use), and signed as an
//! EIP-1559 transaction at the nonce voted at an agreed block and the chain's fees, sent to every custody provider and
//! waited for.

use std::time::Duration;

use alloy::primitives::{Address, B256, Bytes};
use anyhow::{Context, anyhow, bail};

use crate::custody::BlockRef;
use crate::watch::WatchConfig;
use crate::watch::availability::chain::{AvailabilityChain, BroadcastRefused};
use crate::watch::prove::account::{Account, Gas, Sent};

/// How often a sent transaction's receipt is asked for.
const RECEIPT_EVERY: Duration = Duration::from_millis(500);
/// The most gas a transaction's limit names, its margin included: Arbitrum's per-transaction limit.
const MAX_LIMIT: u64 = 32_000_000;

/// A transaction a receipt the providers agree on shows mined and reverted, inside a `Failed::Sent`, so a caller tells
/// it from one whose landing is not known.
#[derive(Debug)]
pub(crate) struct Reverted(pub B256);

/// A transaction whose broadcast no provider took and not every provider refused, the context of a `Failed::Unsent`: a
/// provider that did not answer may have taken it, so a caller that must not send it twice tells it from a refusal
/// (`BroadcastRefused`, which goes as it is).
#[derive(Debug)]
pub(crate) struct Unbroadcast(pub B256);

/// Why a call failed: before its transaction went out, which takes no nonce, or after, which takes the nonce it was
/// signed at whether it reverted or has not landed yet.
#[derive(Debug)]
pub(crate) enum Failed {
    Unsent(anyhow::Error),
    Sent(anyhow::Error),
}

impl std::fmt::Display for Reverted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "transaction {} reverted", self.0)
    }
}

impl std::error::Error for Reverted {}

impl std::fmt::Display for Unbroadcast {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "broadcasting transaction {}", self.0)
    }
}

impl Failed {
    /// The error, whichever side of the send it came from.
    pub(crate) fn into_error(self) -> anyhow::Error {
        match self {
            Failed::Unsent(e) | Failed::Sent(e) => e,
        }
    }
}

/// Calls `to` with `input` from `account` and waits up to `wait` for it to land, at the nonce voted at the agreed block
/// `at` and `earlier` more, for the calls it sent since that block that landed.
/// Error cases:
/// - the estimate shows the chain would refuse it, the nonce, fees or a send fail, it reverts, or it does not land
pub(crate) async fn call_from(
    account: &Account,
    chain: &impl AvailabilityChain,
    at: (BlockRef, u64),
    to: Address,
    input: Bytes,
    wait: Duration,
) -> anyhow::Result<()> {
    call_counted(account, chain, at, to, input, wait).await.map_err(Failed::into_error)
}

/// `call_from`, telling a failure after the transaction went out to the providers (`Failed::Sent`), which takes its
/// nonce, from one before (`Failed::Unsent`), which does not: a caller sending more from the same block counts every
/// call that went out in `earlier`.
/// Error cases:
/// - as `call_from`'s; from the send on, `Failed::Sent`, but for a send every provider refuses
pub(crate) async fn call_counted(
    account: &Account,
    chain: &impl AvailabilityChain,
    at: (BlockRef, u64),
    to: Address,
    input: Bytes,
    wait: Duration,
) -> Result<(), Failed> {
    let sent = sign_call(account, chain, at, to, input).await.map_err(Failed::Unsent)?;
    broadcast(chain, &sent, wait).await
}

/// The call `input` to `to` from `account`, signed and not yet sent: at the nonce voted at the agreed block `at` and
/// `earlier` more, the chain's fees and a quarter over the providers' estimate of its gas. A caller that keeps what it
/// signs before it goes out sends it with `broadcast`.
/// Error cases:
/// - the estimate shows the chain would refuse it, or the estimate, the nonce or the fees cannot be read
pub(crate) async fn sign_call(
    account: &Account,
    chain: &impl AvailabilityChain,
    (at, earlier): (BlockRef, u64),
    to: Address,
    input: Bytes,
) -> anyhow::Result<Sent> {
    let Some(gas) = chain.estimate(account.address, to, input.clone()).await? else {
        bail!("the chain would refuse the call to {to}");
    };
    let nonce = chain.nonce(at, account.address).await? + earlier;
    let (price, priority) = chain.fees().await?;
    let limit = gas.saturating_add(gas / 4).min(MAX_LIMIT);
    Ok(account.sign(nonce, Gas::at(price, priority, limit), to, input))
}

/// Sends `sent`, signed by `sign_call`, to every provider and waits up to `wait` for it to land.
/// Error cases:
/// - before it went out, `Failed::Unsent`: every provider refused it (`BroadcastRefused`), or none took it while not
///   every provider refused it (`Unbroadcast`); after, `Failed::Sent`: it reverted, its receipt cannot be read, or it
///   does not land
pub(crate) async fn broadcast(chain: &impl AvailabilityChain, sent: &Sent, wait: Duration) -> Result<(), Failed> {
    chain.send(&sent.raw).await.map_err(|e| match e.is::<BroadcastRefused>() {
        true => Failed::Unsent(e),
        false => Failed::Unsent(e.context(Unbroadcast(sent.hash))),
    })?;
    let until = tokio::time::Instant::now() + wait;
    loop {
        match chain.landed(sent.hash).await.map_err(Failed::Sent)? {
            Some(true) => return Ok(()),
            Some(false) => return Err(Failed::Sent(anyhow::Error::new(Reverted(sent.hash)))),
            None if tokio::time::Instant::now() >= until => {
                return Err(Failed::Sent(anyhow!("transaction {} has not landed", sent.hash)));
            }
            None => tokio::time::sleep(RECEIPT_EVERY).await,
        }
    }
}

/// Whether `cfg`'s challenger account is apart from the account its proofs submit from: two senders at one account
/// would take each other's nonces. Read from the key files before anything else the start reads.
/// Error cases:
/// - a key file cannot be read or holds no key, or both hold one account's key
pub(crate) fn apart(cfg: &WatchConfig) -> anyhow::Result<()> {
    let challenger = cfg.availability.as_ref().and_then(|section| section.challenger.as_ref());
    let (Some(prove), Some(challenger)) = (&cfg.prove, challenger) else {
        return Ok(());
    };
    let chain_id = cfg.custody.chain_id;
    let prover = Account::load(&prove.key_file, chain_id).context("prove.key_file")?.address;
    let ours = Account::load(&challenger.key_file, chain_id).context("availability.challenger.key_file")?.address;
    if prover == ours {
        bail!("[availability.challenger] names the account [prove] submits from, {prover}: give it a key of its own");
    }
    Ok(())
}
