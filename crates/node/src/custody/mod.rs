//! Collateral custody. USDC sits in a vault contract on an EVM L2. The chain handles custody only
//! and never touches execution:
//! - deposits: from V20, sequence exact quorum-proven receipts on confirmation, lock principal
//!   against withdrawals until Ethereum finality, and reconcile canonical reversals; from V24 each
//!   new receipt carries its funding payer's screening and is credited, left pending, or held
//!   uncredited; older logs retain their legacy credit commands and cursor semantics;
//! - withdrawals: the engine approves, the enclave signs, and the vault pays out against the
//!   enclave signature;
//! - staking: from V25, mirror the staking contract's finalised Staked/UnstakeCompleted events
//!   into the engine once `InitStaking` has applied (see `staking.rs`), and from V37 the operator
//!   registry's rotation switches and elections with them (`registry.rs`);
//! - checkpoints: post the signed state roots so anyone can check the enclave against the public
//!   log.
//!
//! The checkpoint service gates withdrawal authorizations; accounts or relayers claim them at the vault.

use std::sync::Arc;

use alloy::primitives::{Address, Bytes, U256};
use anyhow::Context;
use engine_core::Engine;
use engine_core::Fixed;
use engine_core::deposits::LegacyDeposit;
use engine_core::fixed::DECIMALS;
use std::collections::BTreeMap;
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

use crate::access::AccessClient;
use crate::config::{CustodyProvider, CustodySection};
mod chain;
mod credit;
pub(crate) mod cursor;
mod evm;
mod input_proof;
pub(crate) use input_proof::{input_lag, warn_unconfigured as warn_input_proof_unconfigured};
pub(crate) mod minter;
mod mock_frontier;
pub(crate) mod pending;
use crate::custody::evm::DepositWatcher;
mod quorum;
pub(crate) use crate::custody::quorum::Quorum;
pub(crate) use crate::custody::quorum::retry::until_answered;
#[cfg(test)]
pub(crate) use crate::custody::quorum::retry::{BUDGET as RETRY_BUDGET, TooFewAnswers};
mod operators;
#[cfg(test)]
pub(crate) use operators::tests as tests_support;
pub use operators::{OperatorList, OperatorsFeed, OperatorsReader, Unavailable};
mod record;
pub(crate) use crate::custody::evm::GovernanceRecord;
pub(crate) use record::RecordReader;
mod registry;
mod release_reads;
pub(crate) use release_reads::ReleaseReader;
mod provable;
mod rpc;
pub(crate) use provable::{Provable, ProvableSources, STALE_AFTER as SOURCES_STALE_AFTER};
pub(crate) use rpc::transactions::Receipt;
mod scan_time;
pub(crate) use scan_time::ScanTime;
pub(crate) mod staking;
mod staking_terms;
pub(crate) use crate::custody::evm::VaultReader;
pub(crate) use crate::custody::evm::{BlockRef, PostedCheckpoint};
pub(crate) use crate::custody::rpc::VaultRpc;
pub use staking_terms::{ContractTerms, Refused as StakingTermsRefused, StakingTerms};
mod sizing;
mod stall;
pub(crate) mod standby_keys;
pub(crate) mod store_cap;
pub(crate) mod sub_accounts;
pub(crate) use standby_keys::{QuorumBlock, StandbyReader};
mod watch_reader;
pub(crate) use watch_reader::{Observed, WatchReader};
mod watchdog;
use crate::sequencer::{Request, SignedWithdrawal};

/// USDC's decimals on every chain Circle issues it on.
const USDC_DECIMALS: u32 = 6;

/// Proves the finality needed to redeliver an old approval before writable recovery.
/// Error cases:
/// - invalid custody configuration, missing quorum or canonical finality evidence
pub(crate) async fn prove_legacy_withdrawals(
    cfg: &CustodySection,
    engine: &Engine,
    ledger: &BTreeMap<String, LegacyDeposit>,
    approvals: &crate::sequencer::legacy::Approvals,
) -> anyhow::Result<crate::sequencer::legacy::Authorizations> {
    let evm = cfg.evm.as_ref().context("legacy EVM finality proof needs custody.evm")?;
    let vault = cfg.vault.parse().context("custody.vault")?;
    DepositWatcher::prove_legacy_withdrawals(
        Quorum::connect(evm, vault)?,
        evm,
        cfg.chain_id,
        vault,
        engine,
        ledger,
        approvals,
    )
    .await
}

/// The custody providers' agreed view of one account's native balance, for an account the vault
/// does not hold, such as the checkpoint relayer. It has its own quorum state, apart from the
/// deposit watcher's, and raises its quorum alerts as `quorum=relayer_balance` at Warning: a lost
/// balance read pauses no crediting.
pub(crate) struct BalanceQuorum(Quorum<VaultRpc>);

impl BalanceQuorum {
    /// Builds clients without accessing the network.
    /// Error cases:
    /// - fewer than three providers, or `custody.vault` or a client does not parse
    pub(crate) fn connect(cfg: &CustodySection) -> anyhow::Result<Self> {
        let evm = cfg.evm.as_ref().context("custody.provider = \"evm\" needs [custody.evm]")?;
        Ok(Self(Quorum::connect(evm, cfg.vault.parse().context("custody.vault")?)?.named("relayer_balance", false)))
    }

    /// `account`'s balance in the highest block a majority of providers declares final.
    /// Error cases:
    /// - the providers lack an identity, finality or balance quorum
    pub(crate) async fn balance(&self, account: Address) -> anyhow::Result<U256> {
        self.0.finalized_balance(account).await
    }
}

/// Builds the strict-majority vault reader the log-head check polls independently of the custody
/// deposit watcher; it runs its own identity admission and votes reads across the same providers.
/// Its quorum alerts carry `quorum=log_heads` at Warning: a lost log-head read pauses no crediting,
/// and the poster's own `log_head_read_failed` and startup's `log_heads_startup_failed` carry the
/// impact.
/// Error cases:
/// - EVM custody without its `[custody.evm]` section, or `custody.vault` does not parse
pub(crate) fn heads_reader(cfg: &CustodySection) -> anyhow::Result<Quorum<VaultRpc>> {
    let evm = cfg.evm.as_ref().context("log heads need [custody.evm]")?;
    Ok(Quorum::connect(evm, cfg.vault.parse().context("custody.vault")?)?.named("log_heads", false))
}

/// The custody providers' agreed reads of one contract the vault does not hold, such as the seed
/// receiver: every call at one block of the credit tag (`latest` in production), with that block's
/// time. It has its
/// own quorum state, and its alerts are Warnings under its own name, since nothing it reads credits
/// or pays.
pub(crate) struct ContractQuorum(Quorum<VaultRpc>);

impl ContractQuorum {
    /// Builds clients without accessing the network.
    /// Error cases:
    /// - fewer than three providers, or `custody.vault` or a client does not parse
    pub(crate) fn connect(cfg: &CustodySection, name: &'static str) -> anyhow::Result<Self> {
        let evm = cfg.evm.as_ref().context("custody.provider = \"evm\" needs [custody.evm]")?;
        Ok(Self(Quorum::connect(evm, cfg.vault.parse().context("custody.vault")?)?.named(name, false)))
    }

    /// The quorum, for reads of several contracts at one block.
    pub(crate) fn quorum(&self) -> &Quorum<VaultRpc> {
        &self.0
    }

    /// The credit tag's block's time, in seconds, and each of the calls to `to` that `calls` names for
    /// that time, made there under its operation name.
    /// Error cases:
    /// - the providers lack an identity, finality, header or call quorum, or name no final block
    pub(crate) async fn read(
        &self,
        to: Address,
        calls: impl FnOnce(u64) -> Vec<(&'static str, Bytes)>,
    ) -> anyhow::Result<(u64, Vec<Bytes>)> {
        read_final(&self.0, to, calls).await
    }
}

/// `ContractQuorum::read` over any quorum.
/// Error cases:
/// - see `ContractQuorum::read`
async fn read_final<R: crate::custody::evm::VaultReader + Sync>(
    quorum: &Quorum<R>,
    to: Address,
    calls: impl FnOnce(u64) -> Vec<(&'static str, Bytes)>,
) -> anyhow::Result<(u64, Vec<Bytes>)> {
    let calls = |time| calls(time).into_iter().map(|(operation, data)| (operation, to, data)).collect();
    let (_, time, answers) = read_final_on(quorum, |_| Ok(()), calls).await?;
    Ok((time, answers))
}

/// `read_final` for a read bound to an identity, each call to the contract it names: the one vote that admits
/// the providers is passed to `admit` before any other read, so the providers that answer the calls are the
/// ones whose chain and token it checked. Also names the final block the calls were made in.
/// Error cases:
/// - `admit` refuses the identity
/// - see `ContractQuorum::read`
pub(in crate::custody) async fn read_final_on<R: crate::custody::evm::VaultReader + Sync>(
    quorum: &Quorum<R>,
    admit: impl FnOnce(&crate::custody::evm::VaultIdentity) -> anyhow::Result<()>,
    calls: impl FnOnce(u64) -> Vec<(&'static str, Address, Bytes)>,
) -> anyhow::Result<(crate::custody::evm::BlockRef, u64, Vec<Bytes>)> {
    admit(&quorum.identity().await?)?;
    let finality = quorum.finality().await?;
    read_tagged_on(quorum, finality, calls).await
}

/// `read_final_on`'s reads at the block the withdrawal-finality tag names, which no reorganisation moves, for a read
/// the providers' credit tag may name too new a block for.
/// Error cases:
/// - see `ContractQuorum::read`
pub(in crate::custody) async fn read_released_on<R: crate::custody::evm::VaultReader + Sync>(
    quorum: &Quorum<R>,
    calls: impl FnOnce(u64) -> Vec<(&'static str, Address, Bytes)>,
) -> anyhow::Result<(crate::custody::evm::BlockRef, u64, Vec<Bytes>)> {
    quorum.identity().await?;
    let finality = quorum.withdrawal_finality().await?;
    read_tagged_on(quorum, finality, calls).await
}

/// `calls` at the block `finality`'s tag names, with that block's time.
/// Error cases:
/// - the tag names no block, or a read lacks a quorum
async fn read_tagged_on<R: crate::custody::evm::VaultReader + Sync>(
    quorum: &Quorum<R>,
    finality: crate::custody::evm::Finality,
    calls: impl FnOnce(u64) -> Vec<(&'static str, Address, Bytes)>,
) -> anyhow::Result<(crate::custody::evm::BlockRef, u64, Vec<Bytes>)> {
    let block = finality.tagged.context("custody providers name no final block")?;
    let header = quorum.headers(block.number, block.number).await?;
    let time = header.first().filter(|link| link.hash == block.hash).context("the final block's header")?.timestamp;
    let calls = calls(time);
    let mut answers = Vec::with_capacity(calls.len());
    for (operation, to, data) in calls {
        answers.push(quorum.call_as(operation, block, to, data).await?);
    }
    Ok((block, time, answers))
}

/// A connected custody provider, ready to run.
pub struct Custody {
    /// Credits quorum-proven vault deposits and reconciles their principal finality; `None` is the
    /// mock, whose deposits come from the dev endpoint, whose withdrawals are only logged, and which
    /// from `V75` records a staking frontier at each epoch's end (`mock_frontier`).
    evm: Option<Box<DepositWatcher<Quorum<VaultRpc>>>>,
    access: Option<Arc<AccessClient>>,
}

impl Custody {
    /// Gives the watcher independent screening capacity.
    pub(crate) fn with_access(mut self, access: Option<Arc<AccessClient>>) -> Self {
        if let Some(watcher) = &mut self.evm {
            watcher.access = access.clone();
        }
        self.access = access;
        self
    }

    /// Publishes each governance record the deposit watcher reads to `published`, and what the input hold reads to
    /// `inputs`, the block time its deposit scan has read through and the input proof's sources, all of which the
    /// sequencer holds.
    pub(crate) fn publishing(
        mut self,
        published: Option<watch::Sender<GovernanceRecord>>,
        inputs: &crate::sequencer::InputHold,
    ) -> Self {
        if let Some(watcher) = &mut self.evm {
            watcher.governance_record = published;
            watcher.inputs.hold = inputs.clone();
        }
        self
    }
    /// Sets up the configured provider without touching the network: the deposit watcher checks
    /// the providers' chain and the vault's token on every poll. `log_seq` is the last seq of
    /// the recovered log, which the deposit cursor must not have read past.
    /// Error cases:
    /// - EVM custody without its `[custody.evm]` section, which config validation rules out
    /// - `custody.vault` or the RPC URL does not parse
    /// - the deposit cursor is unreadable, belongs to another chain or vault, or is ahead of the
    ///   log (see `Cursor::load`)
    pub fn connect(cfg: &CustodySection, log_seq: Option<u64>) -> anyhow::Result<Self> {
        if cfg.provider == CustodyProvider::Mock {
            return Ok(Custody { evm: None, access: None });
        }
        let evm = cfg.evm.as_ref().context("custody.provider = \"evm\" needs [custody.evm]")?;
        let vault: Address = cfg.vault.parse().context("custody.vault")?;
        let rpc = Quorum::connect(evm, vault)?;
        let watcher = DepositWatcher::start(rpc, evm, cfg.chain_id, vault, log_seq)?;
        warn!("EVM custody requires finalized checkpoint inclusion before withdrawal authorization");
        Ok(Custody { evm: Some(Box::new(watcher)), access: None })
    }

    /// Runs until the sequencer stops sending withdrawals or the deposit watcher fails.
    /// Error cases:
    /// - the deposit watcher fails (see `DepositWatcher::run`)
    pub async fn run(
        self,
        withdrawals: mpsc::UnboundedReceiver<SignedWithdrawal>,
        tx: mpsc::Sender<Request>,
    ) -> anyhow::Result<()> {
        let retry = pending::run(self.access.as_deref(), tx.clone(), self.evm.is_some());
        match self.evm {
            None => tokio::select! {
                () = log_withdrawals(withdrawals) => Ok(()),
                result = retry => result,
                result = mock_frontier::run(tx) => result,
            },
            Some(watcher) => tokio::select! {
                () = log_withdrawals(withdrawals) => Ok(()),
                result = watcher.run(tx) => result,
                result = retry => result,
            },
        }
    }
}

/// Logs each signed withdrawal until the sequencer goes away.
async fn log_withdrawals(mut withdrawals: mpsc::UnboundedReceiver<SignedWithdrawal>) {
    while let Some(w) = withdrawals.recv().await {
        info!(account = %w.account, amount = %w.amount, nonce = w.nonce, "withdrawal authorization available for vault claim");
    }
}

/// USDC base units as `Fixed`, exactly: `Fixed` carries more decimals than USDC, so no precision
/// is lost. `None` only when the value is beyond what `Fixed` can hold; the engine bounds the rest.
pub(crate) fn usdc_to_fixed(units: U256) -> Option<Fixed> {
    let scale = 10i128.pow(DECIMALS - USDC_DECIMALS);
    i128::try_from(units).ok()?.checked_mul(scale).map(Fixed::from_raw)
}

#[cfg(test)]
mod tests;
