//! An account's unpaid payouts as the payouts read serves them, with the times the vault pays each authorization
//! at: once its checkpoint's challenge window has passed, and outside the cap on payments against young checkpoints
//! once the checkpoint is no longer young. The checkpoint worker reads both times from the vault's checkpoint store
//! for each checkpoint an unpaid authorization names (`checkpoints::times`).

use std::collections::BTreeSet;

use engine_core::types::AccountId;

use crate::checkpoints::CheckpointTimes;
use crate::sequencer::checkpoints::Gate;
use crate::sequencer::payouts::Payout;
use crate::sequencer::{AccountPayouts, PayoutView, Sequencer};

impl Gate {
    /// Keeps the times of exactly the checkpoints unpaid authorizations name, and asks the worker for those it
    /// lacks.
    /// Error cases:
    /// - the times registry is poisoned
    fn sync_times(&mut self) -> anyhow::Result<()> {
        self.times_stale = false;
        let named: BTreeSet<u64> = self.payouts.values().filter_map(Payout::checkpoint_seq).collect();
        self.times.retain(|seq, _| named.contains(seq));
        let Some(wanted) = &self.times_wanted else { return Ok(()) };
        let mut wanted = wanted.lock().map_err(|_| anyhow::anyhow!("checkpoint times registry is poisoned"))?;
        *wanted = named.into_iter().filter(|seq| !self.times.contains_key(seq)).collect();
        Ok(())
    }

    /// The times of the checkpoint `payout`'s latest authorization names, once read.
    fn times_of(&self, payout: &Payout) -> Option<CheckpointTimes> {
        payout.checkpoint_seq().and_then(|seq| self.times.get(&seq).copied())
    }
}

impl Payout {
    /// The checkpoint its latest authorization proves against, once one is signed.
    fn checkpoint_seq(&self) -> Option<u64> {
        self.latest.as_ref()?.authorization.as_ref().map(|authorization| authorization.checkpoint_seq)
    }
}

impl Sequencer {
    /// Asks the worker for the times of the checkpoints unpaid authorizations name that it has not read, once a
    /// payout's authorization changed or a payout left, so an observation that changed nothing scans no payout.
    /// Error cases:
    /// - the times registry is poisoned
    pub(in crate::sequencer) fn sync_payout_times(&mut self) -> anyhow::Result<()> {
        match &mut self.gate {
            Some(gate) if gate.times_stale => gate.sync_times(),
            _ => Ok(()),
        }
    }

    /// Takes the times the worker read, keeping those an unpaid authorization still names.
    /// Error cases:
    /// - the times registry is poisoned
    pub(in crate::sequencer) fn checkpoint_times(&mut self, times: Vec<CheckpointTimes>) -> anyhow::Result<()> {
        let Some(gate) = &mut self.gate else { return Ok(()) };
        gate.times.extend(times.into_iter().map(|times| (times.seq, times)));
        gate.sync_times()
    }

    /// Reads an account's unpaid payouts after nonce `after`, oldest first, at most `limit`: a range
    /// scan of the gate's map that costs no log, disk or custody read.
    pub(in crate::sequencer) fn account_payouts(
        &self,
        account: AccountId,
        after: Option<u64>,
        limit: usize,
    ) -> AccountPayouts {
        let seq = self.engine.last_seq();
        let Some(gate) = &self.gate else {
            return AccountPayouts { seq, loaded: false, payouts: Vec::new(), next: None };
        };
        let first = after.map_or(0, |after| after.saturating_add(1));
        let mut held = gate.payouts.range((account, first)..=(account, u64::MAX));
        let payouts = held
            .by_ref()
            .take(limit)
            .map(|(&(_, nonce), payout)| {
                let usable_until = self.usable_until(gate, payout.released);
                let times = gate.times_of(payout);
                PayoutView {
                    nonce,
                    amount: payout.approval.amount,
                    withdrawal: payout.latest.clone(),
                    payable_from: times.map(|times| times.payable_from),
                    uncapped_from: times.map(|times| times.uncapped_from),
                    check: usable_until.is_none().then(|| self.log_check_wait(payout.approval.approved_seq)).flatten(),
                    usable_until,
                }
            })
            .collect::<Vec<_>>();
        let next = held.next().and(payouts.last().map(|last| last.nonce));
        AccountPayouts { seq, loaded: gate.backlog.is_empty(), payouts, next }
    }
}
