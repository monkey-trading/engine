//! A resumption after a rollback: the node cut its log back to a checkpoint, dropping the commands after it, and
//! sequences `ResumeAfterRollback` naming that checkpoint and the sequenced time it dropped. The engine records it,
//! for every node to serve beside the operator's status notice, and puts every market in its pre-open window, so
//! clients see that their state was rolled back and act on it before anything fills.

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::protocol::ProtocolVersion;
use crate::types::{MarketId, Millis};

/// The checkpoint a log was cut back to and the sequenced time the cut dropped: from the checkpoint's stamp, the
/// state the log resumes from, to the stamp of the last command dropped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Rollback {
    pub checkpoint_seq: u64,
    pub checkpoint_root: B256,
    pub from_ms: Millis,
    pub to_ms: Millis,
}

/// The last rollback the log resumed from, and the sequenced time it resumed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RollbackRecord {
    pub checkpoint_seq: u64,
    pub checkpoint_root: B256,
    pub from_ms: Millis,
    pub to_ms: Millis,
    pub resumed_at_ms: Millis,
}

impl Engine {
    /// The last rollback the log resumed from, if any.
    pub fn rollback(&self) -> Option<&RollbackRecord> {
        self.rollback.as_ref()
    }

    /// Records `rollback`, replacing any earlier one, and runs every market's pre-open window to the parameters'
    /// rollback window from now, as a command alone: nothing else runs in it, so nothing fills or is marked
    /// before the markets are in their windows. Emits the record, or its refusal.
    pub(crate) fn resume_after_rollback(&mut self, rollback: &Rollback, events: &mut Events) {
        if let Err(reason) = self.check_rollback(rollback) {
            return events.push(Event::RollbackRefused { reason });
        }
        let Rollback { checkpoint_seq, checkpoint_root, from_ms, to_ms } = *rollback;
        self.rollback =
            Some(RollbackRecord { checkpoint_seq, checkpoint_root, from_ms, to_ms, resumed_at_ms: self.now });
        events.push(Event::RolledBack(rollback.clone()));
        let Some(windows) = self.pre_open_windows() else { return };
        let until = self.now.saturating_add(windows.rollback_ms);
        let markets: Vec<MarketId> =
            self.markets.iter().filter(|(_, market)| !market.spec.derived_mark()).map(|(id, _)| *id).collect();
        for market in markets {
            self.extend_pre_open(market, until, events);
            self.refresh_session(market, events);
        }
    }

    /// Checks a rollback can be recorded.
    /// Error cases:
    /// - before `V112`
    /// - a checkpoint at or after this command's seq, or a span that ends before it starts or starts after now
    fn check_rollback(&self, rollback: &Rollback) -> Result<(), String> {
        if self.protocol_version < ProtocolVersion::V112 {
            return Err(format!("a resumption after a rollback needs protocol {:?}", ProtocolVersion::V112));
        }
        let seq = self.last_seq.expect("a command being applied has a seq");
        if rollback.checkpoint_seq >= seq {
            return Err(format!("checkpoint {} is not before this command's seq {seq}", rollback.checkpoint_seq));
        }
        if rollback.from_ms > rollback.to_ms || rollback.from_ms > self.now {
            return Err(format!(
                "the span rolled back, {} to {}, must start by the sequenced time {} and not end before it starts",
                rollback.from_ms, rollback.to_ms, self.now
            ));
        }
        Ok(())
    }
}
