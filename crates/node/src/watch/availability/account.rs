//! The watcher's challenger calls: each made from the challenger's own account, a key read once from the file its
//! config names (`watch::prove::account::Account`, the account type the watcher's proofs use), and signed as an
//! EIP-1559 transaction at the nonce voted at an agreed block and the chain's fees, sent to every custody provider and
//! waited for.

use std::time::Duration;

use alloy::primitives::{Address, Bytes};
use anyhow::{Context, bail};

use crate::custody::BlockRef;
use crate::watch::WatchConfig;
use crate::watch::availability::chain::AvailabilityChain;
use crate::watch::prove::account::{Account, Gas};

/// How often a sent transaction's receipt is asked for.
const RECEIPT_EVERY: Duration = Duration::from_millis(500);
/// The most gas a transaction's limit names, its margin included: Arbitrum's per-transaction limit.
const MAX_LIMIT: u64 = 32_000_000;

/// Calls `to` with `input` from `account` and waits up to `wait` for it to land, at the nonce voted at the agreed block
/// `at` and `earlier` more, for the calls it sent since that block that landed.
/// Error cases:
/// - the estimate shows the chain would refuse it, the nonce, fees or a send fail, it reverts, or it does not land
pub(crate) async fn call_from(
    account: &Account,
    chain: &impl AvailabilityChain,
    (at, earlier): (BlockRef, u64),
    to: Address,
    input: Bytes,
    wait: Duration,
) -> anyhow::Result<()> {
    let Some(gas) = chain.estimate(account.address, to, input.clone()).await? else {
        bail!("the chain would refuse the call to {to}");
    };
    let nonce = chain.nonce(at, account.address).await? + earlier;
    let (price, priority) = chain.fees().await?;
    let limit = gas.saturating_add(gas / 4).min(MAX_LIMIT);
    let sent = account.sign(nonce, Gas::at(price, priority, limit), to, input);
    chain.send(&sent.raw).await?;
    let until = tokio::time::Instant::now() + wait;
    loop {
        match chain.landed(sent.hash).await? {
            Some(true) => return Ok(()),
            Some(false) => bail!("transaction {} reverted", sent.hash),
            None if tokio::time::Instant::now() >= until => bail!("transaction {} has not landed", sent.hash),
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
