//! Small helpers the unit tests share.

use super::*;

pub(super) fn fee() -> U256 {
    U256::from(100_000_000u64)
}

/// The first slot of the epoch after `turn`'s seed epoch, plus a few.
pub(super) fn slot_past(turn: u64) -> u64 {
    (seed_epoch(turn, GENESIS).unwrap() + 1) * SLOTS_PER_EPOCH + 5
}

/// The synthetic state's mix for `epoch`.
pub(super) fn mix(epoch: u64) -> [u8; 32] {
    let mut chunk = [0u8; 32];
    chunk[..8].copy_from_slice(&epoch.to_le_bytes());
    crate::seed_relay::ssz::hash(&[0x5e; 32], &chunk)
}

/// The alerts or resolutions named `name` that have arrived.
pub(super) fn named(lines: &mut UnboundedReceiver<Alert>, name: &str) -> Vec<Alert> {
    let mut found = Vec::new();
    while let Ok(line) = lines.try_recv() {
        if line.get("alert").or(line.get("alert_resolved")).is_some_and(|value| value == name) {
            found.push(line);
        }
    }
    found
}
