//! This module builds a status from the watcher's state. The watcher's loop builds one after each of its stages.

use std::time::SystemTime;

use engine_core::eip712::B256;
use engine_wire::watcher::{CheckStatus, Judged, Position, Providers, Proving, WatcherStatus};

use crate::watch::Watcher;
use crate::watch::chain::WatchChain;
use crate::watch::status::unix_ms;

impl<C: WatchChain> Watcher<'_, C> {
    /// Puts the watcher's current state in its snapshot, which the signing task signs (`status::sign_from`).
    pub(in crate::watch) fn report(&mut self) {
        let status = self.status_now();
        self.status.put(status);
    }

    /// Returns the watcher's status as its state stands, with no signing time. The signing task sets that time.
    pub(in crate::watch) fn status_now(&mut self) -> WatcherStatus {
        let mut status = self.status_frame.clone();
        if let Some(follower) = self.following.follower() {
            let replica = follower.replica();
            let stamp_ms = replica.engine().now().max(0) as u64;
            status.copy = replica.last_seq().map(|seq| Position { seq, stamp_ms });
            status.operator_head_seq = follower.operator_head_seq();
        }
        status.checkpoint = self.judged.clone();
        status.checks = self.checks_now();
        let total = self.cfg.custody.evm.as_ref().map_or(0, |evm| evm.providers.len() as u32);
        // A poll reads the chain only at a block that a strict majority of the providers agrees on, and a failed read
        // leaves no block.
        status.providers = Providers { total, majority: self.observed.is_some() };
        status.proving = self.prover.as_ref().map(|prover| {
            let (account, balance, needed) = prover.funds();
            Proving {
                account: format!("{account:#x}"),
                // A balance not read yet counts as none, which a reader finds short.
                balance_wei: balance.unwrap_or_default().to_string(),
                needed_wei: needed.to_string(),
            }
        });
        status
    }

    /// Returns each check that the watcher runs, and why it fails, if it does. The listener has no check, since a
    /// listener that stops ends the watcher.
    fn checks_now(&self) -> Vec<CheckStatus> {
        let check = |name: &str, failing: Option<String>| CheckStatus {
            name: name.to_owned(),
            working: failing.is_none(),
            detail: failing,
        };
        let refused = self.following.refused().map(|why| format!("the replay refused the operator's log: {why}"));
        let follow = refused.or_else(|| self.following.failing());
        let mut checks = vec![check("follow", follow)];
        if let Some(prover) = &self.prover {
            checks.push(check("prove", prover.failing()));
        }
        if let Some(availability) = &self.availability {
            checks.push(check("availability", availability.failing()));
        }
        if let Some(responding) = &self.responding {
            checks.push(check("responder", responding.failing(tokio::time::Instant::now())));
        }
        if let Some(inputs) = &self.inputs {
            checks.push(check("input_proof", inputs.failing()));
        }
        if let Some(disputes) = &self.disputes {
            checks.push(check("dispute", disputes.failing()));
        }
        checks
    }
}

/// Notes in `judged` that the vault's checkpoint at `seq`, with `root`, matched the replay, for the status. The
/// function accepts the field rather than the watcher. A caller that holds a borrow of the follower can then still note
/// a match.
pub(in crate::watch) fn note_judged(judged: &mut Option<Judged>, seq: u64, root: B256) {
    if judged.as_ref().is_none_or(|held| held.seq <= seq) {
        let judged_at_ms = unix_ms(SystemTime::now());
        *judged = Some(Judged { seq, root: format!("{root:#x}"), judged_at_ms });
    }
}
