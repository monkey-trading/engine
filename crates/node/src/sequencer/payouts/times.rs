//! An account's unpaid payouts as the payouts read serves them, with the times the vault pays each authorization
//! at: once its checkpoint's challenge window has passed, and outside the cap on payments against young checkpoints
//! once the checkpoint is no longer young. The checkpoint worker reads both times from the vault's checkpoint store
//! for each checkpoint an unpaid authorization names (`checkpoints::times`).

use std::collections::BTreeMap;

use engine_core::merkle::WithdrawalApprovalProof;
use engine_core::types::AccountId;

use crate::checkpoints::{CheckpointTimes, TimesRegistry};
use crate::sequencer::payouts::Payout;
use crate::sequencer::{AccountPayouts, PayoutView, Sequencer};

/// The times of the checkpoints unpaid authorizations name, kept as each authorization changes or its payout leaves,
/// so no change scans the payouts.
#[derive(Default)]
pub struct PayoutTimes {
    /// How many unpaid authorizations name each checkpoint.
    named: BTreeMap<u64, usize>,
    /// The times the worker read, of named checkpoints only.
    read: BTreeMap<u64, CheckpointTimes>,
    /// The named checkpoints whose times the worker is asked to read, shared with it.
    pub wanted: Option<TimesRegistry>,
}

impl PayoutTimes {
    /// Counts an authorization naming checkpoint `to` in place of one naming `from`, either of them none: a
    /// checkpoint no authorization names any more has its times dropped and is no longer asked for, and one newly
    /// named is asked for.
    /// Error cases:
    /// - the times registry is poisoned
    pub fn rename(&mut self, from: Option<u64>, to: Option<u64>) -> anyhow::Result<()> {
        if from == to {
            return Ok(());
        }
        if let Some(seq) = from {
            let count = self.named.get_mut(&seq).expect("a checkpoint an authorization names is counted");
            *count -= 1;
            if *count == 0 {
                self.named.remove(&seq);
                self.read.remove(&seq);
                self.want(seq, false)?;
            }
        }
        if let Some(seq) = to {
            let count = self.named.entry(seq).or_default();
            *count += 1;
            if *count == 1 {
                self.want(seq, true)?;
            }
        }
        Ok(())
    }

    /// Takes the times the worker read, keeping those of checkpoints still named.
    /// Error cases:
    /// - the times registry is poisoned
    pub fn take(&mut self, times: Vec<CheckpointTimes>) -> anyhow::Result<()> {
        for times in times {
            if self.named.contains_key(&times.seq) {
                self.read.insert(times.seq, times);
                self.want(times.seq, false)?;
            }
        }
        Ok(())
    }

    /// The times of checkpoint `seq`, once read.
    fn of(&self, seq: u64) -> Option<CheckpointTimes> {
        self.read.get(&seq).copied()
    }

    /// The checkpoints whose times have been read, oldest first.
    #[cfg(test)]
    pub fn read_seqs(&self) -> Vec<u64> {
        self.read.keys().copied().collect()
    }

    /// Asks the worker for checkpoint `seq`'s times when `wanted`, and otherwise no longer.
    /// Error cases:
    /// - the times registry is poisoned
    fn want(&self, seq: u64, wanted: bool) -> anyhow::Result<()> {
        let Some(registry) = &self.wanted else { return Ok(()) };
        let mut registry = registry.lock().map_err(|_| anyhow::anyhow!("checkpoint times registry is poisoned"))?;
        if wanted {
            registry.insert(seq);
        } else {
            registry.remove(&seq);
        }
        Ok(())
    }
}

impl Payout {
    /// The proof the latest authorization carries, rebuilt from it: the approval at the checkpoint it proves against,
    /// which a reissue proves against again, so a payout the cap held waits no more than its own checkpoint's day.
    /// `None` before one is signed, or when its siblings do not prove the approval against its root.
    pub fn logged_proof(&self) -> Option<WithdrawalApprovalProof> {
        let authorization = self.latest.as_ref()?.authorization.as_ref()?;
        let proof = WithdrawalApprovalProof {
            seq: authorization.checkpoint_seq,
            root: authorization.checkpoint_root,
            approval: self.approval,
            siblings: authorization.siblings.clone(),
        };
        proof.verify(proof.root).then_some(proof)
    }

    /// The checkpoint its latest authorization proves against, once one is signed.
    pub(in crate::sequencer) fn checkpoint_seq(&self) -> Option<u64> {
        self.latest.as_ref()?.authorization.as_ref().map(|authorization| authorization.checkpoint_seq)
    }
}

impl Sequencer {
    /// Takes the times the worker read, keeping those an unpaid authorization still names.
    /// Error cases:
    /// - the times registry is poisoned
    pub(in crate::sequencer) fn checkpoint_times(&mut self, times: Vec<CheckpointTimes>) -> anyhow::Result<()> {
        let Some(gate) = &mut self.gate else { return Ok(()) };
        gate.times.take(times)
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
                let times = payout.checkpoint_seq().and_then(|seq| gate.times.of(seq));
                PayoutView {
                    nonce,
                    amount: payout.approval.amount,
                    withdrawal: payout.latest.clone(),
                    payable_from: times.map(|times| times.payable_from),
                    uncapped_from: times.map(|times| times.uncapped_from),
                    reproved: payout.reproved,
                    check: usable_until.is_none().then(|| self.log_check_wait(payout.approval.approved_seq)).flatten(),
                    usable_until,
                }
            })
            .collect::<Vec<_>>();
        let next = held.next().and(payouts.last().map(|last| last.nonce));
        AccountPayouts { seq, loaded: gate.backlog.is_empty(), payouts, next }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_checkpoints_times_are_kept_and_asked_for_while_any_authorization_names_it() {
        let registry: TimesRegistry = Default::default();
        let mut times = PayoutTimes { wanted: Some(registry.clone()), ..Default::default() };
        let read = CheckpointTimes { seq: 5, payable_from: 1_800_003_600, uncapped_from: 1_800_086_400 };
        times.rename(None, Some(5)).unwrap();
        times.rename(None, Some(5)).unwrap();
        assert_eq!(*registry.lock().unwrap(), [5].into());
        times.take(vec![read]).unwrap();
        assert!(registry.lock().unwrap().is_empty(), "a time read is asked for no more");
        assert_eq!(times.of(5), Some(read));

        // One authorization is reissued against checkpoint 6: 5 stays while the other names it.
        times.rename(Some(5), Some(6)).unwrap();
        assert_eq!(times.of(5), Some(read));
        assert_eq!(*registry.lock().unwrap(), [6].into());
        // The other is paid: 5 goes, and a late answer for it is not kept.
        times.rename(Some(5), None).unwrap();
        assert_eq!(times.of(5), None);
        times.take(vec![read]).unwrap();
        assert_eq!(times.of(5), None);
        assert_eq!(times.read_seqs(), Vec::<u64>::new());
        // The reissued one is paid before its time is read: 6 is asked for no more.
        times.rename(Some(6), None).unwrap();
        assert!(registry.lock().unwrap().is_empty());
    }
}
