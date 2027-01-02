//! Logs payout reissue requests in protocol version `V128` and later (`engine_core::request_limits::reissue`).
//!
//! The engine decides a reissue request from the approvals it stores and the expiry of the approval's latest
//! authorization. The engine does not store authorizations. The checkpoint gate holds each unpaid approval's latest
//! authorization, as the log holds it. The sequencer puts that authorization's expiry into each reissue command. Every
//! replay of the log checks the command's expiry against the log's own authorizations (`Replay::check_reissue`).
//!
//! The gate holds the approvals that a restart has loaded, and the backlog holds those it has not loaded yet. A request
//! for an approval in the backlog is logged in the same way, with the expiry that the backlog holds. A queued request
//! for such an approval makes it due once it loads.
//!
//! The sequencer decides these outcomes with nothing logged:
//! - it cannot act on a reissue without a checkpoint gate, as under mock custody;
//! - an approval that the engine holds is neither in the gate nor in the backlog, because the vault has paid it;
//! - a copy of a request is answered as queued while the log holds the queued request and no authorization has
//!   followed it;
//! - a compact record past the refusal allowance at its timestamp is answered with the wait.
//!
//! The API asks for `reissue_view` before it screens a request, and then sends the request to `log_reissue`. The
//! sequencer reads the gate again when it logs the request, so the command carries the expiry that the log holds at
//! the command's place. A request that the engine queues marks its approval for a new authorization.
//!
//! In protocol versions up to `V127`, `Sequencer::request_reissue` decides a reissue request from the gate alone, with
//! nothing logged.

use engine_core::access::AccessEvidence;
use engine_core::command::Command;
use engine_core::event::Event;
use engine_core::request_limits::{LOGGED_REISSUES, ReissueRequest};
use engine_core::types::{AccountId, Millis};
use tracing::info;

use crate::sequencer::{Refused, Reissue, ReissueView, Sequencer};

/// What the checkpoint gate holds for the approval that a reissue request names.
enum Lookup {
    /// There is no checkpoint gate.
    NoGate,
    /// The engine holds the approval, and neither the gate nor its backlog holds it unpaid.
    Unheld,
    /// The gate or its backlog holds the approval unpaid, or the engine holds no such approval. `latest` is the expiry
    /// of the approval's latest authorization, in Unix seconds, or `None` when the log holds none. `queued` says whether
    /// a request that the log holds waits for a new authorization.
    Held { latest: Option<u64>, queued: bool },
}

impl Sequencer {
    /// Returns what the sequencer finds at `now` for `request` before the request is screened. The result is advice for
    /// the API. `log_reissue` reads the gate again when it logs the request.
    pub(in crate::sequencer) fn reissue_view(&self, request: &ReissueRequest, now: Millis) -> ReissueView {
        if self.engine.protocol_version() < LOGGED_REISSUES {
            return ReissueView::Unlogged;
        }
        let (latest, queued) = match self.held(request) {
            Lookup::NoGate => return ReissueView::Unavailable,
            Lookup::Unheld => return ReissueView::Unheld,
            Lookup::Held { latest, queued } => (latest, queued),
        };
        if queued && request.replaces_expires_at == latest.unwrap_or(0) {
            return ReissueView::Queued;
        }
        let now = now.max(self.engine.now());
        ReissueView::Engine {
            reason: self.engine.reissue_standing(request, latest, now),
            refusal_wait_ms: self.engine.refusal_wait_ms(request.account, now),
            shared_wait_ms: self.engine.shared_refusal_wait_ms(request.account, now),
        }
    }

    /// Logs `request` in full with its screening `evidence`, or as a compact record when `evidence` is `None`. The
    /// command carries the expiry of the approval's latest authorization that the gate holds. A request that the engine
    /// queues marks its approval for a new authorization, which follows with the next custody evidence. The answer is
    /// one of these:
    /// - `Unavailable` with nothing logged, without a checkpoint gate or when the stamp is refused;
    /// - `Unknown` with nothing logged, for an approval that the engine holds and neither the gate nor its backlog
    ///   holds, because the vault has paid it;
    /// - `Queued` with nothing logged, for a copy of a request that the log queued and the node has not signed;
    /// - `Past` with nothing logged, for a compact record past the refusal allowance at its timestamp;
    /// - `Logged` with the command's events otherwise.
    ///
    /// Error cases:
    /// - as `sequence`
    pub(in crate::sequencer) fn log_reissue(
        &mut self,
        request: ReissueRequest,
        evidence: Option<AccessEvidence>,
    ) -> anyhow::Result<Reissue> {
        let (latest, queued) = match self.held(&request) {
            Lookup::NoGate => return Ok(Reissue::Unavailable),
            Lookup::Unheld => return Ok(Reissue::Unknown),
            Lookup::Held { latest, queued } => (latest, queued),
        };
        // The log holds the queued request, and no authorization has followed it. The log therefore proves the copy
        // queued.
        if queued && request.replaces_expires_at == latest.unwrap_or(0) {
            return Ok(Reissue::Queued);
        }
        let cmd = match evidence {
            Some(evidence) => Command::AccessReissue { request, latest_expires_at: latest, evidence },
            None => Command::RefusedReissue { request, latest_expires_at: latest },
        };
        let Some(stamped) = self.sequence(cmd)? else { return Ok(Reissue::Unavailable) };
        let events = match stamped.refused() {
            Refused::Past { wait_ms, shared } => return Ok(Reissue::Past { wait_ms, shared }),
            Refused::Logged(events) => events,
        };
        let (account, nonce) = (request.account, request.nonce);
        if events.contains(&Event::ReissueQueued { account, nonce }) {
            self.queue_logged_reissue(account, nonce);
        }
        Ok(Reissue::Logged(events))
    }

    /// Marks the approval of `account` under `nonce` for a new authorization, in approval order, after the log queued a
    /// reissue request for it. An approval in the gate's backlog is marked due for when it loads. A request for an
    /// approval already waiting for an authorization changes nothing. An approval the gate does not hold is left as it is.
    fn queue_logged_reissue(&mut self, account: AccountId, nonce: u64) {
        let Some(gate) = &mut self.gate else { return };
        if !gate.payouts.contains_key(&(account, nonce)) && gate.backlog.latest_expiry(&(account, nonce)).is_some() {
            gate.backlog.request((account, nonce));
            info!(%account, nonce, "withdrawal reissue requested for an approval not yet loaded");
            return;
        }
        if let Some(payout) = gate.payouts.get_mut(&(account, nonce)) {
            payout.queued_in_log = true;
        }
        self.queue_reissue(account, nonce);
    }

    /// Marks the gate's unpaid approval of `account` under `nonce` for a new authorization, in approval order. A request
    /// for an approval already waiting for one changes nothing. An approval the gate does not hold is left as it is.
    pub(in crate::sequencer) fn queue_reissue(&mut self, account: AccountId, nonce: u64) {
        let Some(gate) = &mut self.gate else { return };
        let Some(payout) = gate.payouts.get_mut(&(account, nonce)) else { return };
        payout.requested = true;
        let order = payout.order;
        if !gate.schedule.is_pending(order) {
            gate.schedule.request(order);
            info!(%account, nonce, "withdrawal reissue requested");
        }
    }

    /// Returns what the gate holds for the approval that `request` names. Each lookup is by key, so a request's cost
    /// does not grow with the number of approvals.
    fn held(&self, request: &ReissueRequest) -> Lookup {
        let Some(gate) = &self.gate else { return Lookup::NoGate };
        // The engine rejects a request naming no approval, with the log's reason.
        if self.engine.withdrawal_approval(request.account, request.nonce).is_none() {
            return Lookup::Held { latest: None, queued: false };
        }
        let key = (request.account, request.nonce);
        if let Some(payout) = gate.payouts.get(&key) {
            let latest = payout.released.map(|(_, expires_at)| expires_at);
            return Lookup::Held { latest, queued: payout.requested && payout.queued_in_log };
        }
        match gate.backlog.latest_expiry(&key) {
            Some(latest) => Lookup::Held { latest, queued: gate.backlog.is_requested(&key) },
            // An approval that the engine holds and neither the gate nor the backlog holds has been paid.
            None => Lookup::Unheld,
        }
    }
}
