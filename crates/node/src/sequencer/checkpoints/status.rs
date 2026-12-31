//! A custody observation's effect on the gate: whether the vault halts withdrawal claims or retired its signer, the
//! signer epoch this key holds, the collateral verdict, and the approvals the confirmed prefix releases.

use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;
use tracing::error;

use crate::checkpoints::LifecycleEvidence;
use crate::log::LogEntry;
use crate::sequencer::checkpoints::Withheld;
use crate::sequencer::{Sequencer, SignedWithdrawal, legacy};

impl Sequencer {
    /// Applies one custody observation: whether the vault halts withdrawal claims, which every
    /// release below then respects, the collateral verdict, and the releases `lifecycle` proves.
    /// Without `lifecycle`, the last halt finding stands, as a failed observation leaves the verdict.
    /// Then writes a checkpoint the main chain's move onto another parent made due (`checkpoint_marker`).
    /// Error cases:
    /// - as `checkpoint_status`, `release_payouts` and `checkpoint_marker`
    pub(in crate::sequencer) fn custody_status(
        &mut self,
        posted: Option<u64>,
        health: Option<crate::checkpoints::Health>,
        lifecycle: Option<LifecycleEvidence>,
    ) -> anyhow::Result<()> {
        if let (Some(gate), Some(evidence)) = (&mut self.gate, &lifecycle) {
            gate.halted = evidence.halts_withdrawals();
            gate.retired = evidence.signer_retired();
            // A seal signs the epoch the vault installed this key in, which a later `setSigner` of the same key
            // raises; epochs only rise.
            if evidence.signer == AccountId(self.key.address()) {
                self.signer_epoch = self.signer_epoch.max(evidence.signer_epoch);
            }
        }
        self.checkpoint_status(posted, health)?;
        if let Some(evidence) = lifecycle {
            self.release_payouts(&evidence)?;
        }
        self.checkpoint_marker()
    }

    /// Releases only approvals covered by the confirmed prefix, and only after reconciliation.
    /// A `None` verdict — an observation that failed — leaves the gate's verdict unchanged, so an
    /// RPC error cannot erase a proved divergence. An `Unproven` verdict pauses a healthy gate, and
    /// leaves every other verdict (a startup hold, a pending catch-up, a divergence) as it was.
    /// Error cases:
    /// - the log cannot be written, or dropping the checkpoints off the final one's chain fails (`chains_final`)
    pub(in crate::sequencer) fn checkpoint_status(
        &mut self,
        posted: Option<u64>,
        health: Option<crate::checkpoints::Health>,
    ) -> anyhow::Result<()> {
        let Some(gate) = &mut self.gate else { return Ok(()) };
        if let Some(posted) = posted {
            gate.note_final(posted);
            self.chains_final(posted)?;
        }
        let gate = self.gate.as_mut().expect("the gate is checked above");
        use crate::checkpoints::Health;
        match health {
            None | Some(Health::Unvalidated) => {}
            Some(Health::Unproven) => {
                if gate.health == Some(Health::Healthy) {
                    gate.health = health;
                }
            }
            Some(_) => gate.health = health,
        }
        if let (Some(_), Some(posted)) = (health.filter(|health| *health != Health::Unvalidated), posted) {
            self.metrics.withdrawals_verdict_seq.set(i64::try_from(posted).unwrap_or(i64::MAX));
        }
        self.metrics.withdrawals_paused.set(i64::from(!gate.admits_withdrawals()));
        if health != Some(crate::checkpoints::Health::Healthy) {
            return Ok(());
        }
        // A checkpoint withheld for unvalidated collateral, as a promoted start's first is until its
        // poster's first report, is attempted again once collateral reconciles, not at the cadence.
        let retry = gate.withheld.contains(&Withheld::Collateral);
        if let Some(work) = self.snapshot_work.iter().find(|work| Some(work.checkpoint.seq) == posted) {
            self.snapshot_base =
                Some(crate::snapshot::RecoveryBase::Checkpoint { checkpoint: Box::new(work.checkpoint.clone()) });
            self.snapshot_anchor_work = Some(work.clone());
            self.snapshot_work.retain(|work| Some(work.checkpoint.seq) > posted);
        }
        if gate.halted {
            return self.retry_withheld(retry);
        }
        let needs_authorization = ProtocolVersion::LATEST.supports_deposit_finality()
            && gate.pending.iter().any(|(_, account, _, nonce)| {
                self.legacy_approvals.contains(*account, *nonce)
                    && !self.legacy_authorizations.contains_key(&(*account, *nonce))
            });
        let authorized = if needs_authorization {
            Some(self.legacy_approvals.authorize(
                &self.engine,
                &self.legacy_deposits,
                &legacy::FinalityProof::default(),
            )?)
        } else {
            None
        };
        if !self.log.takes_non_command() {
            return self.retry_withheld(retry);
        }
        let pending = std::mem::take(&mut gate.pending);
        for (seq, account, amount, nonce) in pending {
            let release_seq = self.withdrawal_release_seq(account, nonce, seq, authorized.as_ref())?;
            if release_seq.is_none_or(|required| posted.is_none_or(|posted| posted < required)) {
                if release_seq.is_none() {
                    error!(alert = "legacy_withdrawal_unproven", %account, nonce,
                        "inherited withdrawal lacks canonical finality proof");
                }
                self.gate.as_mut().expect("checkpoint gate exists").pending.push((seq, account, amount, nonce));
                continue;
            }
            let signature = self.key.sign_withdrawal(self.chain_id, &self.vault.0, account, amount, nonce);
            self.record(LogEntry::Withdrawal(SignedWithdrawal {
                account,
                amount,
                nonce,
                chain_id: self.chain_id,
                vault: self.vault,
                signature,
                pq_signature: None,
                approved_seq: Some(seq),
                authorization: None,
            }))?;
            self.legacy_approvals.signed(account, amount, nonce);
            self.legacy_authorizations.remove(&(account, nonce));
        }
        self.retry_withheld(retry)
    }
}
