//! The watcher's challenger calls: each made from the challenger's own account, a key read once from the file its
//! config names (`watch::prove::account::Account`, the account type the watcher's proofs use), and signed as an
//! EIP-1559 transaction at the nonce voted at an agreed block and the chain's fees, sent to every custody provider and
//! waited for.

use std::time::Duration;

use alloy::primitives::{Address, B256, Bytes};
use anyhow::{Context, anyhow, bail};

use crate::custody::BlockRef;
use crate::dispute::chain::Refusal;
use crate::watch::WatchConfig;
use crate::watch::availability::chain::{AvailabilityChain, BroadcastRefused};
use crate::watch::prove::account::{Account, Gas, Sent};

/// How often a sent transaction's receipt is asked for.
const RECEIPT_EVERY: Duration = Duration::from_millis(500);
/// The most gas a transaction's limit names, its margin included: Arbitrum's per-transaction limit.
const MAX_LIMIT: u64 = 32_000_000;

/// The hash of a transaction whose broadcast no provider took, while not every provider rejected it. It is added as
/// context to a `Failed::Unsent`. A provider that did not answer may have taken the transaction. A caller that must not
/// send a transaction twice therefore tells this case apart from a rejection, which stays a plain `BroadcastRefused`.
#[derive(Debug)]
pub(crate) struct Unbroadcast(pub B256);

/// Why a call failed: before its transaction went out, which takes no nonce, or after, which takes the nonce it was
/// signed at whether it reverted or has not landed yet.
#[derive(Debug)]
pub(crate) enum Failed {
    Unsent(anyhow::Error),
    Sent(anyhow::Error),
}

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
/// `at` and `earlier` more, for the calls it sent since that block that landed. Returns the block that the transaction
/// landed in. A failure after the transaction went out to the providers (`Failed::Sent`) takes its nonce, and one
/// before (`Failed::Unsent`) does not: a caller sending more from the same block counts every call that went out in
/// `earlier`. A call the chain refuses, at the estimate or by reverting, is a `Refusal`. The voter and the availability
/// challenger send through `nonces::sender::Sender` instead, which stores each transaction until the chain passes it.
/// Error cases:
/// - The estimate shows that the chain would refuse the call, or the call reverts (`Refusal`).
/// - The nonce, the fees or a send fail, or the call does not land. From the send on, the error is `Failed::Sent`, but
///   for a send every provider refuses.
pub(crate) async fn call_counted(
    account: &Account,
    chain: &impl AvailabilityChain,
    at: (BlockRef, u64),
    to: Address,
    input: Bytes,
    wait: Duration,
) -> Result<u64, Failed> {
    let sent = sign_call(account, chain, at, to, input).await.map_err(Failed::Unsent)?;
    broadcast(chain, &sent, wait).await
}

/// Returns the call `input` to `to` from `account`, signed and not yet sent. The nonce is the one voted at the agreed
/// block `at`, plus `earlier`. The fees are the chain's. The gas limit is a quarter over the providers' estimate, and
/// at most `MAX_LIMIT`. A caller that stores what it signs before sending it sends it with `broadcast`.
/// Error cases:
/// - The estimate shows that the chain would reject the call (`Refusal`).
/// - The estimate, the nonce or the fees cannot be read.
pub(crate) async fn sign_call(
    account: &Account,
    chain: &impl AvailabilityChain,
    (at, earlier): (BlockRef, u64),
    to: Address,
    input: Bytes,
) -> anyhow::Result<Sent> {
    sign_above(account, chain, (at, earlier), 0, to, input).await
}

/// Returns the call `input` to `to` from `account`, signed and not yet sent, as `sign_call` signs it. The nonce is the
/// one voted at the agreed block `at`, plus `earlier`, and at least `floor`.
/// Error cases:
/// - as `sign_call`'s
pub(crate) async fn sign_above(
    account: &Account,
    chain: &impl AvailabilityChain,
    (at, earlier): (BlockRef, u64),
    floor: u64,
    to: Address,
    input: Bytes,
) -> anyhow::Result<Sent> {
    let Some(gas) = chain.estimate(account.address, to, input.clone()).await? else {
        return Err(Refusal(format!("the chain would refuse the call to {to}")).into());
    };
    let nonce = (chain.nonce(at, account.address).await? + earlier).max(floor);
    let (price, priority) = chain.fees().await?;
    let limit = gas.saturating_add(gas / 4).min(MAX_LIMIT);
    Ok(account.sign(nonce, Gas::at(price, priority, limit), to, input))
}

/// Sends `sent`, signed by `sign_call`, to every provider, and waits up to `wait` for it to land. Returns the block
/// that it landed in.
/// Error cases:
/// - Every provider rejected the transaction. The error is `Failed::Unsent` with `BroadcastRefused`.
/// - No provider took the transaction, while not every provider rejected it. The error is `Failed::Unsent` with
///   `Unbroadcast` as context.
/// - The transaction went out and reverted. The error is `Failed::Sent` with `Refusal`.
/// - The transaction went out, and its receipt cannot be read or it does not land in time. The error is
///   `Failed::Sent`.
pub(crate) async fn broadcast(chain: &impl AvailabilityChain, sent: &Sent, wait: Duration) -> Result<u64, Failed> {
    chain.send(&sent.raw).await.map_err(|e| match e.is::<BroadcastRefused>() {
        true => Failed::Unsent(e),
        false => Failed::Unsent(e.context(Unbroadcast(sent.hash))),
    })?;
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

/// Checks that each account that one of `cfg`'s senders sends from is apart from the others. The senders are the
/// proofs (`[prove]`), the availability challenges (`[availability.challenger]`), the replay disputes (`[dispute]`)
/// and the quote challenges (`[quotes.challenger]`). Two senders at one account would take each other's nonces. The
/// start reads the key files for this check before it reads anything else.
/// Error cases:
/// - a key file cannot be read or holds no key, or two hold one account's key
pub(crate) fn apart(cfg: &WatchConfig) -> anyhow::Result<()> {
    let challenger = cfg.availability.as_ref().and_then(|section| section.challenger.as_ref());
    let quotes = cfg.quotes.as_ref().and_then(|section| section.challenger.as_ref());
    let senders = [
        ("[prove]", cfg.prove.as_ref().map(|prove| &prove.key_file)),
        ("[availability.challenger]", challenger.map(|challenger| &challenger.key_file)),
        ("[dispute]", cfg.dispute.as_ref().map(|dispute| &dispute.key_file)),
        ("[quotes.challenger]", quotes.map(|challenger| &challenger.key_file)),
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
