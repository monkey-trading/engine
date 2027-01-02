//! Finishes a catch-up before a command acts. From `V33` the engine applies only a bounded batch of
//! rollovers and corporate boundaries per command, and from `V100` of the senior notes' staking epochs, and defers the
//! command (`Event::CatchUpDeferred`).
//! The sequencer sequences `Tick`s while the engine reports a catch-up pending, so a command is not
//! deferred. An applied benchmark snapshot goes first instead, because the rollovers need its rates;
//! the engine reports its outcome with the deferral and the `Tick`s follow. A rejected snapshot and a
//! protocol activation run no catch-up, so they drain nothing.
//!
//! A client command whose stamp passes a due rollover, MONKEY period close, epoch close or epoch end the notes have yet
//! to accrue to, or from `V108` a handover the operator's pair refuses, takes a `Tick` at its own stamp first, so the
//! mass event's or the refusal's events sit in the `Tick`'s entry and the client's reply holds only its own.

use anyhow::{Result, bail};
use engine_core::bounds::check_command_bytes;
use engine_core::command::Command;
use engine_core::event::Event;
use engine_core::types::Millis;
use tracing::{debug, info, warn};

use crate::sequencer::required::runs_alone;
use crate::sequencer::{Sequencer, Stamped};

impl Sequencer {
    /// Stamps and sequences `cmd` at `ts`, after the catch-up the engine owes before `ts`.
    /// `None`, with nothing logged, when a detected rollback froze sequencing, the liveness rule's
    /// fence closed, or the horizon guard stalled a catch-up tick, while the request was admitted: the
    /// remaining ticks and the command itself are refused, like an unadmitted stamp. A command the
    /// guard stalls sequencing at is logged and answered with its refusal.
    /// A command whose canonical encoding could pass `MAX_COMMAND_BYTES` is refused the same way, under Warning
    /// `command_too_large`: the tools that build commands split or refuse one first, so only a fault in one reaches here.
    /// In protocol version `V126` and later, a compact refusal past the refusal allowance at `ts` is answered with no
    /// events, and nothing is logged. In `V128` and later, a compact record of a payout reissue is such a refusal too.
    /// The API checked the allowance before it sent the record, but records sent at the same time may have spent it
    /// (`engine_core::request_limits`). The answer states the wait at `ts`. It also states whether the allowance that
    /// accounts share turned the record away. The API raises its alert from that answer, so a refill of the allowance
    /// after `ts` does not change the alert.
    /// Error cases:
    /// - as `stamp_once`
    /// - the engine defers a command although the catch-up was drained, which means the engine's
    ///   deferral and `Engine::catch_up_pending` disagree
    pub(super) fn stamp(&mut self, ts: Millis, cmd: Command) -> Result<Option<Stamped>> {
        if self.halted() {
            return Ok(None);
        }
        if let Err(reason) = check_command_bytes(&cmd) {
            // Its kind, and an admin command's action, the tags its canonical JSON carries, name what sent it.
            let tags = serde_json::to_value(&cmd).ok();
            let tag = |name: &str| tags.as_ref().and_then(|tags| tags.get(name)?.as_str().map(str::to_owned));
            let (kind, action) = (tag("type").unwrap_or_default(), tag("action").unwrap_or_default());
            warn!(alert = "command_too_large", kind, action, "{reason}; refused before sequencing");
            return Ok(None);
        }
        let snapshot = cmd.is_benchmark_batch();
        let activation = cmd.is_dated_rate_activation() || cmd.is_activation() || runs_alone(&cmd);
        if !snapshot && !activation {
            self.drain_catch_up(ts)?;
        }
        if self.halted() {
            // The latch tripped, or the fence closed, while the catch-up drained (a blocked log
            // write, say): refuse the command itself, like an unadmitted stamp.
            return Ok(None);
        }
        let compact = match &cmd {
            Command::RefusedRequest(record) => Some(record.account),
            Command::RefusedReissue { request, .. } => Some(request.account),
            _ => None,
        };
        if let Some(account) = compact {
            let wait_ms = self.engine.refusal_wait_ms(account, ts);
            if wait_ms > 0 {
                let shared = self.engine.shared_refusal_wait_ms(account, ts) > 0;
                debug!(%account, shared, "a compact refusal past the refusal allowance; rejected");
                return Ok(Some(Stamped::past(wait_ms, shared)));
            }
        }
        let due = self.engine.mass_event_due(ts) || self.engine.handover_refusal_may_be_due(ts);
        if !snapshot && !activation && carries_reply(&cmd) && due {
            self.stamp_once(ts, Command::Tick)?;
            if self.halted() {
                return Ok(None);
            }
        }
        let stalled_before = self.horizon_stalled;
        let events = self.stamp_once(ts, cmd)?;
        if self.horizon_stalled && !stalled_before {
            // The horizon guard refused this command and stalled sequencing at it (`alerts::horizon`): it is
            // logged, and answered with its refusal.
            return Ok(Some(events));
        }
        if self.halted() {
            // The latch tripped, or the fence closed, between the request's admission checks and the
            // stamp itself: `stamp_once` refused it, and a refused stamp is never acknowledged as
            // applied.
            return Ok(None);
        }
        if is_deferred(&events) {
            if !snapshot {
                bail!("the engine deferred a command after the catch-up was drained");
            }
            self.drain_catch_up(ts)?;
        }
        Ok(Some(events))
    }

    /// Sequences `Tick`s until no command at `ts` would be deferred. The `Tick`s are stamped one
    /// millisecond before `ts` where the log allows, so the command's own stamp keeps its ordering
    /// (an incoming quote installs before the rollover at its stamp).
    /// Error cases:
    /// - a `Tick` leaves the catch-up pending without being deferred, which no later `Tick` would fix
    fn drain_catch_up(&mut self, ts: Millis) -> Result<()> {
        let tick_at = if self.last_ts < ts { ts - 1 } else { ts };
        let mut ticks = 0_u64;
        while self.engine.catch_up_pending(ts) && !self.halted() {
            let events = self.stamp_once(tick_at, Command::Tick)?;
            if self.halted() {
                // The horizon guard stalled the catch-up at this `Tick` (`alerts::horizon`), or sequencing froze.
                break;
            }
            if !is_deferred(&events) && self.engine.catch_up_pending(ts) {
                bail!("a tick finished its catch-up but the engine still reports one pending");
            }
            ticks += 1;
        }
        if ticks > 0 {
            info!(ticks, last_seq = ?self.engine.last_seq(), "caught up on rollovers, corporate boundaries and note accruals");
        }
        Ok(())
    }
}

/// Whether `cmd` is a client's signed request, whose reply is its events: a mass event stays out of
/// them. Admin, custody and feed commands answer no client, and tests and tools read the rollover in
/// the events of the command that carried it.
fn carries_reply(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::AttestEligibility { .. }
            | Command::AccessOrder { .. }
            | Command::AccessWithdraw { .. }
            | Command::AccessCloseAll { .. }
            | Command::AccessMultiOrder { .. }
            | Command::AccessPlaceOco { .. }
            | Command::AccessSetPositionLevels { .. }
            | Command::AccessOpenSubAccount { .. }
            | Command::AccessTransferFunds { .. }
            | Command::AccessSubscribeNotes { .. }
            | Command::AccessRedeemNotes { .. }
            | Command::PlaceOrder(_)
            | Command::CancelOrder { .. }
            | Command::CancelAll { .. }
            | Command::Withdraw { .. }
            | Command::RegisterSessionKey { .. }
            | Command::RevokeSessionKey { .. }
            | Command::RefusedRequest(_)
            | Command::AccessReissue { .. }
            | Command::RefusedReissue { .. }
    )
}

/// Whether `events` carry the engine's deferral of a catch-up.
fn is_deferred(events: &[Event]) -> bool {
    events.iter().any(|event| matches!(event, Event::CatchUpDeferred { .. }))
}
