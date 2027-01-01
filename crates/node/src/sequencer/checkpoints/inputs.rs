//! Holds a checkpoint the vault takes while a proof against its input counters could strike it
//! (`engine_core::inputs`), from `V121`: while a carried genesis's stakes are mirrored again, which counts the staking
//! contract's events from its deployment; while the log records no counters, whose digest an `InputProof` reads as
//! six zero counters, whether or not the config names one; and, with the allowed lag of the `InputProof` the config
//! names, until the watcher has read the contracts that proof resolves each source to, again once its last read is
//! `custody::SOURCES_STALE_AFTER` old, and while one of them counts its events and the log does not count it from
//! that contract (`custody::ProvableSources`), and while a counted
//! source may hold an event its state has not consumed that was emitted more than the lag less `INPUT_LAG_MARGIN`
//! before the checkpoint's stamp. Every chain event emitted by the completed staking frontier's block is consumed, as the mirror
//! checks each counted source's count there. The vault's counter consumes each deposit as the finalised custody
//! frontier passes its id; every deposit before the block the deposit scan has read through, whose time the watcher
//! publishes (`custody::ScanTime`), is a receipt the engine holds or one that frontier passed, so the oldest of the
//! receipts at the ids the counter has yet to consume, finalised or not, and that block's time bound what may be
//! unconsumed. A hold that lasts `INPUT_HOLD_ALERT_AFTER` raises Warning `checkpoint_withheld`, cause `inputs`.

use std::time::{Duration, Instant};

use engine_core::Engine;
use engine_core::inputs::InputSource;
use engine_core::protocol::ProtocolVersion;
use tracing::{debug, info, warn};

use crate::custody::{Provable, SOURCES_STALE_AFTER};
use crate::sequencer::InputHold;
use crate::sequencer::checkpoints::{Gate, Withheld};

/// How long before the allowed lag runs out for an unconsumed event a checkpoint is held: the stamp a proof judges
/// may be ahead of the chain's block times, and the oldest event's age grows while the next checkpoint waits.
pub(super) const INPUT_LAG_MARGIN: Duration = Duration::from_secs(10 * 60);

/// How long a hold lasts before it raises `checkpoint_withheld`: a carried genesis's stakes mirrored again, or the
/// staking scan's first frontier after an activation, hold checkpoints for a while in the ordinary course.
const INPUT_HOLD_ALERT_AFTER: Duration = Duration::from_secs(30 * 60);

/// A hold of the inputs in force: since when, and whether it raised `checkpoint_withheld`.
#[derive(Clone, Copy, Debug)]
pub(super) struct InputsHeld {
    since: Instant,
    alerted: bool,
}

/// Why the inputs hold a checkpoint of `engine`'s state, as the module states, if they do.
pub(in crate::sequencer) fn input_hold(engine: &Engine, inputs: &InputHold) -> Option<String> {
    hold(engine, inputs, true)
}

/// Why the inputs hold a rebuilt link at its state, as `input_hold` does, but for the contracts other than the vault:
/// the rebuild bounds those by the events its replay saw after the link and by the live frontier (`chain_held`), since
/// the frontier's time at the link's state stands still while a lagging watcher mirrors nothing.
pub(in crate::sequencer) fn link_input_hold(engine: &Engine, inputs: &InputHold) -> Option<String> {
    hold(engine, inputs, false)
}

/// The block time in seconds of the completed staking frontier, or zero with none, before which every chain event is
/// consumed.
pub(in crate::sequencer) fn frontier_secs(engine: &Engine) -> u64 {
    let frontier = engine.staking().and_then(|staking| staking.completed_through).and_then(|through| through.time);
    frontier.map_or(0, |ms| u64::try_from(ms / 1_000).unwrap_or_default())
}

fn hold(engine: &Engine, inputs: &InputHold, chain_state: bool) -> Option<String> {
    if engine.protocol_version() < ProtocolVersion::V121 {
        return None;
    }
    if engine.remirroring() {
        return Some("the carried stakes are mirrored again".into());
    }
    let Some(counters) = engine.input_counters() else {
        return inputs.awaited.then(|| "the log records no input counters yet".into());
    };
    let lag = inputs.lag?;
    let Some((sources, age)) = inputs.provable.read() else {
        return Some("the contracts the input proof resolves are not read yet".into());
    };
    if age > SOURCES_STALE_AFTER {
        return Some(format!("the contracts the input proof resolves were last read {}s ago", age.as_secs()));
    }
    for (source, provable) in sources {
        let why = match provable {
            Provable::Unconfigured(contract) => format!("{contract}, which the configuration does not name"),
            Provable::Configured(contract) if counters.get(source).is_none() => {
                format!("{contract}, which the log does not count")
            }
            _ => continue,
        };
        return Some(format!("the input proof can prove the {source}'s events at {why}"));
    }
    let chain = (chain_state && InputSource::ALL[1..].iter().any(|source| counters.get(*source).is_some()))
        .then(|| frontier_secs(engine));
    let vault = counters.vault.map(|_| {
        let scanned = inputs.scanned.read().unwrap_or_default();
        engine.oldest_uncounted_deposit().map_or(scanned, |oldest| oldest.min(scanned))
    });
    let since = chain.into_iter().chain(vault).min()?;
    let stamp = u64::try_from(engine.now() / 1_000).unwrap_or_default();
    let held_from = since.saturating_add(lag.as_secs()).saturating_sub(INPUT_LAG_MARGIN.as_secs());
    (held_from < stamp).then(|| {
        format!(
            "a counted source may hold an event from {since} s unconsumed, and the allowed lag of {} s less the \
             margin of {} s runs out before the stamp {stamp} s",
            lag.as_secs(),
            INPUT_LAG_MARGIN.as_secs()
        )
    })
}

impl Gate {
    /// Holds the checkpoint at `seq` for `hold`, the reason the inputs hold it, or ends a hold once there is none;
    /// whether it holds. A hold withholds signing at once and alerts once it has lasted `INPUT_HOLD_ALERT_AFTER`.
    pub(super) fn hold_for_inputs(&mut self, seq: u64, hold: Option<String>, now: Instant) -> bool {
        let Some(why) = hold else {
            if let Some(held) = self.inputs_held.take() {
                self.withheld.remove(&Withheld::Inputs);
                self.publish_signing();
                if held.alerted {
                    info!(
                        alert_resolved = "checkpoint_withheld",
                        cause = Withheld::Inputs.cause(),
                        "checkpoint signing no longer held for the input counters at seq {seq}"
                    );
                }
            }
            return false;
        };
        let mut held = self.inputs_held.unwrap_or(InputsHeld { since: now, alerted: false });
        if self.withheld.insert(Withheld::Inputs) {
            self.publish_signing();
        }
        let held_for = now.saturating_duration_since(held.since);
        if !held.alerted && held_for >= INPUT_HOLD_ALERT_AFTER {
            held.alerted = true;
            warn!(
                alert = "checkpoint_withheld",
                cause = Withheld::Inputs.cause(),
                "no checkpoint signed at seq {seq} for {held_for:?}: {why}"
            );
        } else {
            debug!(seq, "checkpoint held for the input counters: {why}");
        }
        self.inputs_held = Some(held);
        true
    }
}

#[cfg(test)]
mod tests;
