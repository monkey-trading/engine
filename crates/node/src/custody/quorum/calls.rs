//! The quorum's contract reads: a call's return data or its revert and a contract's code, each voted under its own
//! operation, and the schedule's governance record; and the check of a provider's single header.

use alloy::primitives::{Address, Bytes};
use anyhow::Context;
use futures_util::future::join_all;

use super::Quorum;
use crate::custody::chain::BlockLink;
use crate::custody::evm::{BlockRef, GovernanceRecord, VaultReader};
use crate::custody::rpc::InvalidRpcResponse;

impl<R: VaultReader + Sync> Quorum<R> {
    /// `contract_call`, its quorum and provider alerts kept under `operation`, so each distinct call
    /// of a caller has its own episode and one that succeeds cannot end another's.
    /// Error cases:
    /// - no quorum
    pub(crate) async fn call_as(
        &self,
        operation: &'static str,
        at: BlockRef,
        to: Address,
        data: Bytes,
    ) -> anyhow::Result<Bytes> {
        let answers = join_all(self.providers.iter().enumerate().map(|(i, (_, r))| {
            let data = data.clone();
            async move {
                self.qualified(i)?;
                r.contract_call(at, to, data).await
            }
        }))
        .await;
        self.vote(operation, answers).map(|v| v.0)
    }

    /// `call_as`, a revert voting as `None`: a provider that reverts where the majority answers cannot drop the
    /// answer, nor one that answers where the majority reverts supply one.
    /// Error cases:
    /// - no quorum
    pub(crate) async fn call_or_revert_as(
        &self,
        operation: &'static str,
        at: BlockRef,
        to: Address,
        data: Bytes,
    ) -> anyhow::Result<Option<Bytes>> {
        let answers = join_all(self.providers.iter().enumerate().map(|(i, (_, r))| {
            let data = data.clone();
            async move {
                self.qualified(i)?;
                r.contract_call_or_revert(at, to, data).await
            }
        }))
        .await;
        self.vote(operation, answers).map(|v| v.0)
    }

    /// The runtime code at `address`, identical at the same canonical block hash, its quorum and provider alerts
    /// kept under `operation` as `call_as` keeps them.
    /// Error cases:
    /// - no quorum
    pub(crate) async fn code_as(
        &self,
        operation: &'static str,
        at: BlockRef,
        address: Address,
    ) -> anyhow::Result<Bytes> {
        let answers = join_all(self.providers.iter().enumerate().map(|(i, (_, r))| async move {
            self.qualified(i)?;
            r.contract_code(at, address).await
        }))
        .await;
        self.vote(operation, answers).map(|v| v.0)
    }

    /// The same governance record at the same canonical block hash: a provider that reads none where the
    /// majority reads one cannot drop the record, nor one that reads another replace it.
    /// Error cases:
    /// - no quorum
    pub(super) async fn voted_governance_record(&self, at: BlockRef) -> anyhow::Result<GovernanceRecord> {
        let answers = join_all(self.providers.iter().enumerate().map(|(i, (_, r))| async move {
            self.qualified(i)?;
            r.governance_record(at).await
        }))
        .await;
        self.vote("governance_record", answers).map(|v| v.0)
    }
}

/// Requires exactly the header requested, so a lagging absence carries a verified height.
/// Error cases:
/// - a missing, extra, or wrong-height header
pub(crate) fn last_header(headers: Vec<BlockLink>, number: u64) -> anyhow::Result<BlockLink> {
    let header = headers.first().copied().ok_or(InvalidRpcResponse).context("provider has no requested block")?;
    if headers.len() != 1 || header.number != number {
        return Err(anyhow::Error::new(InvalidRpcResponse).context("provider returned the wrong header range"));
    }
    Ok(header)
}
