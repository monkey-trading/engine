//! The vault calls that pay a withdrawal authorization the promotion scenario reissues.

use alloy::primitives::Address;
use anyhow::Context;
use engine_core::types::AccountId;

use crate::log::CheckpointDomain;
use crate::sequencer::SignedWithdrawal;
use crate::sequencer::withdrawal_scenario::rpc::{Withdrawal, withdrawCall};

/// The vault call paying `signed`, checked against `signer`.
/// Error cases:
/// - the authorization does not verify, or is malformed
pub(super) fn claim(vault: Address, signed: &SignedWithdrawal, signer: AccountId) -> anyhow::Result<withdrawCall> {
    crate::withdrawals::verify(signed, CheckpointDomain { chain_id: 31337, vault: AccountId(vault.into()) }, signer)?;
    claim_unchecked(signed)
}

/// The vault call paying `signed`, unchecked.
/// Error cases:
/// - the authorization is malformed
pub(super) fn claim_unchecked(signed: &SignedWithdrawal) -> anyhow::Result<withdrawCall> {
    let auth = signed.authorization.as_ref().context("a typed authorization")?;
    Ok(withdrawCall {
        withdrawal: Withdrawal {
            account: Address::from(signed.account.0),
            amount: crate::withdrawals::token_units(signed.amount)?,
            nonce: signed.nonce,
            approvedSeq: signed.approved_seq.context("approval seq")?,
            signerEpoch: auth.signer_epoch,
            issuedAt: auth.issued_at,
            expiresAt: auth.expires_at,
        },
        checkpointSeq: auth.checkpoint_seq,
        siblings: auth.siblings.clone(),
        signature: hex::decode(signed.signature.trim_start_matches("0x"))?.into(),
        pqSignature: crate::sequencer::withdrawal_scenario::rpc::pq_bytes(signed.pq_signature.as_deref())?.into(),
    })
}
