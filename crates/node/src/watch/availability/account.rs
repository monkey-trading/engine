//! The watcher's challenger calls: each made from the challenger's own account, a key read once from the file its
//! config names (`watch::prove::account::Account`, the account type the watcher's proofs use), and signed as an
//! EIP-1559 transaction at the nonce voted at an agreed block and the chain's fees, sent to every custody provider and
//! waited for.

use std::time::Duration;

use alloy::primitives::{Address, Bytes};
use anyhow::{Context, anyhow, bail};

use crate::custody::BlockRef;
use crate::dispute::chain::Refusal;
use crate::watch::WatchConfig;
use crate::watch::availability::chain::AvailabilityChain;
use crate::watch::prove::account::{Account, Gas};

/// How often a sent transaction's receipt is asked for.
const RECEIPT_EVERY: Duration = Duration::from_millis(500);
/// The most gas a transaction's limit names, its margin included: Arbitrum's per-transaction limit.
pub(crate) const MAX_LIMIT: u64 = 32_000_000;

/// Why a call failed: before its transaction went out, which takes no nonce, or after, which takes the nonce it was
/// signed at whether it reverted or has not landed yet.
#[derive(Debug)]
pub(crate) enum Failed {
    Unsent(anyhow::Error),
    Sent(anyhow::Error),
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
/// - the estimate shows the chain would refuse it, or it reverts (`Refusal`), the nonce, fees or a send fail, or it does
///   not land
pub(crate) async fn call_from(
    account: &Account,
    chain: &impl AvailabilityChain,
    at: (BlockRef, u64),
    to: Address,
    input: Bytes,
    wait: Duration,
) -> anyhow::Result<()> {
    call_counted(account, chain, at, to, input, wait).await.map(|_| ()).map_err(Failed::into_error)
}

/// `call_from`, returning the block the transaction landed in and telling a failure after the transaction went out to
/// the providers (`Failed::Sent`), which takes its nonce, from one before (`Failed::Unsent`), which does not: a caller
/// sending more from the same block counts every call that went out in `earlier`. A call the chain refuses, at the
/// estimate or by reverting, is a `Refusal`.
/// Error cases:
/// - as `call_from`'s; from the send on, `Failed::Sent`, but for a send every provider refuses
pub(crate) async fn call_counted(
    account: &Account,
    chain: &impl AvailabilityChain,
    (at, earlier): (BlockRef, u64),
    to: Address,
    input: Bytes,
    wait: Duration,
) -> Result<u64, Failed> {
    let Some(gas) = chain.estimate(account.address, to, input.clone()).await.map_err(Failed::Unsent)? else {
        return Err(Failed::Unsent(Refusal(format!("the chain would refuse the call to {to}")).into()));
    };
    let nonce = chain.nonce(at, account.address).await.map_err(Failed::Unsent)? + earlier;
    let (price, priority) = chain.fees().await.map_err(Failed::Unsent)?;
    let limit = gas.saturating_add(gas / 4).min(MAX_LIMIT);
    let sent = account.sign(nonce, Gas::at(price, priority, limit), to, input);
    chain.send(&sent.raw).await.map_err(Failed::Unsent)?;
    let until = tokio::time::Instant::now() + wait;
    loop {
        match chain.landed(sent.hash).await.map_err(Failed::Sent)? {
            Some((true, block)) => return Ok(block),
            Some((false, _)) => {
                return Err(Failed::Sent(Refusal(format!("transaction {} reverted", sent.hash)).into()));
            }
            None if tokio::time::Instant::now() >= until => {
                return Err(Failed::Sent(anyhow!("transaction {} has not landed", sent.hash)));
            }
            None => tokio::time::sleep(RECEIPT_EVERY).await,
        }
    }
}

/// Checks that each account `cfg`'s senders send from is apart from the others. Two senders at one account would take
/// each other's nonces. The senders are the proofs' (`[prove]`), the availability challenges'
/// (`[availability.challenger]`), the availability answers' (`[availability.responder]`) and the replay disputes'
/// (`[dispute]`). The start reads the key files for this before it reads anything else.
/// Error cases:
/// - a key file cannot be read or holds no key, or two hold one account's key
pub(crate) fn apart(cfg: &WatchConfig) -> anyhow::Result<()> {
    let challenger = cfg.availability.as_ref().and_then(|section| section.challenger.as_ref());
    let responder = cfg.availability.as_ref().and_then(|section| section.responder.as_ref());
    let senders = [
        ("[prove]", cfg.prove.as_ref().map(|prove| &prove.key_file)),
        ("[availability.challenger]", challenger.map(|challenger| &challenger.key_file)),
        ("[availability.responder]", responder.map(|responder| &responder.key_file)),
        ("[dispute]", cfg.dispute.as_ref().map(|dispute| &dispute.key_file)),
    ];
    let mut accounts: Vec<(&str, Address)> = Vec::new();
    for (section, key_file) in senders {
        let Some(key_file) = key_file else { continue };
        let address =
            Account::load(key_file, cfg.custody.chain_id).with_context(|| format!("{section} key_file"))?.address;
        if let Some((other, _)) = accounts.iter().find(|(_, taken)| *taken == address) {
            bail!("{section} names the account {other} sends from, {address}: give it a key of its own");
        }
        accounts.push((section, address));
    }
    Ok(())
}
