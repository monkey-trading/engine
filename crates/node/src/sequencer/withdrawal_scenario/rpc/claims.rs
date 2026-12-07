//! The vault's `withdraw` call paying a withdrawal authorization the stream carried.

use alloy::primitives::Address;
use anyhow::Context;

use crate::log::CheckpointDomain;
use crate::sequencer::SignedWithdrawal;
use crate::sequencer::withdrawal_scenario::rpc::{Chain, Withdrawal, pq_bytes, withdrawCall};

impl Chain {
    /// Encodes the authorization received from the actual public WebSocket stream.
    /// Error cases:
    /// - typed authorization, approval sequence, or signature is malformed
    pub fn claim(&self, signed: &SignedWithdrawal) -> anyhow::Result<withdrawCall> {
        self.claim_from(signed, self.signer)
    }

    /// `claim`, verifying the authorization against `signer` instead of the deployment's first
    /// signer: a reissue under a new signer epoch pays under the new key.
    /// Error cases:
    /// - typed authorization, approval sequence, or signature is malformed
    pub(crate) fn claim_from(
        &self,
        signed: &SignedWithdrawal,
        signer: engine_core::types::AccountId,
    ) -> anyhow::Result<withdrawCall> {
        crate::withdrawals::verify(
            signed,
            CheckpointDomain { chain_id: 31337, vault: engine_core::types::AccountId(self.vault.into()) },
            signer,
        )?;
        let auth = signed.authorization.as_ref().context("stream authorization")?;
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
            pqSignature: pq_bytes(signed.pq_signature.as_deref())?.into(),
        })
    }
}
