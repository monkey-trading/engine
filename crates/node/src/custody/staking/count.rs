//! Each mirrored event's place in its contract's count, from `V121` for the sources the log counts
//! (`engine_core::inputs`): a window's events of a counted source the engine has yet to credit are the next in its
//! count, in chain order, once the contract counts at the window's end the events the log has consumed and those.

use std::collections::BTreeMap;

use alloy::primitives::Address;
use anyhow::anyhow;
use engine_core::inputs::{InputSource, MirroredInput};
use engine_core::protocol::ProtocolVersion;
use tokio::sync::mpsc;

use crate::custody::chain::BlockLink;
use crate::custody::credit::query;
use crate::custody::evm::inputs::read_count;
use crate::custody::evm::{BlockRef, VaultReader};
use crate::custody::staking::StakingEvent;
use crate::custody::stall::PollError;
use crate::sequencer::Request;

/// The input each of `events` names, in order: for an event of a source the log counts that the engine has yet to
/// credit, the next index in its contract's count and the time of its block from `times`; `None` for any other. Each
/// counted source among `sources`, the contracts the config names, must count at `end`, the window's last block, the
/// events the log has consumed and the window's uncredited ones: a log read that dropped one, or one that the engine
/// consumed and refused, fails here before anything is sequenced. While a carried genesis's stakes are mirrored
/// again only the staking contract's events mirror, and only its count is checked.
/// Error cases:
/// - stalled: a count's read fails or lacks a quorum, or a count differs from the log's and the window's
/// - stalled as inconsistent: a counted source's contract counts nothing, or an event's block has no time read
/// - fatal: the sequencer has stopped
pub(super) async fn window_inputs<V: VaultReader>(
    reader: &V,
    tx: &mpsc::Sender<Request>,
    end: BlockLink,
    sources: &[(InputSource, Address)],
    events: &[StakingEvent],
    times: &BTreeMap<u64, u64>,
    remirroring: bool,
) -> Result<Vec<Option<MirroredInput>>, PollError> {
    let references: Vec<String> = events.iter().map(StakingEvent::chain_ref).collect();
    let (counters, credited) = query(tx, move |engine| {
        let counters = engine.input_counters().filter(|_| engine.protocol_version() >= ProtocolVersion::V121);
        (counters.cloned(), references.iter().map(|reference| engine.is_staking_credited(reference)).collect())
    })
    .await
    .map_err(PollError::Fatal)?;
    let credited: Vec<bool> = credited;
    let Some(counters) = counters else { return Ok(vec![None; events.len()]) };
    let at = BlockRef { number: end.number, hash: end.hash };
    let mut next = BTreeMap::new();
    for &(source, contract) in sources {
        let Some(counter) = counters.get(source) else { continue };
        if remirroring && source != InputSource::Staking {
            continue;
        }
        let found =
            events.iter().zip(&credited).filter(|(event, credited)| event.kind.source() == source && !**credited);
        let found = found.count() as u64;
        let Some(count) = read_count(reader, at, contract).await? else {
            return Err(PollError::inconsistent(anyhow!(
                "the {source} {contract} counts no inputs, but the log counts its events"
            )));
        };
        if count != counter.count + found {
            return Err(PollError::unsettled(anyhow!(
                "the {source} {contract} counts {count} events by block {}, but the log has consumed {} and the \
                 window holds {found} more",
                end.number,
                counter.count
            )));
        }
        next.insert(source, counter.count + 1);
    }
    events
        .iter()
        .zip(credited)
        .map(|(event, credited)| {
            let Some(index) = next.get_mut(&event.kind.source()).filter(|_| !credited) else { return Ok(None) };
            let time = times.get(&event.block).copied().ok_or_else(|| {
                PollError::inconsistent(anyhow!("no time is read for block {}, which an event is in", event.block))
            })?;
            let input = MirroredInput { index: *index, time };
            *index += 1;
            Ok(Some(input))
        })
        .collect()
}
