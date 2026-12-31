//! The node's answer to a replay dispute game's request of one command of a checkpoint its log, or its copy, holds
//! (`Availability.requestCommand`): the entry at the request's seq, read from the log, published in its 64 KiB chunks
//! from wherever the relayer's publication stands, one chunk a call, the last call giving the end of the chunk before
//! it only when the last chunk is too short to hold the seal's ending, which the contract then reads from it, and no
//! call giving one otherwise, which the contract refuses. A publication that counts the entry's chunks or more, as a
//! chunk that landed twice leaves it, is ended with one call the contract discards, and published again.

use alloy::primitives::{B256, U256};
use alloy::sol_types::SolCall;
use anyhow::Context;
use tracing::{debug, info, warn};

use crate::availability::chain::{Challenge, Reads, Sending, publishCommandCall};
use crate::availability::range::RangeEntry;
use crate::availability::{LogSource, Pin, Responder};
use crate::log::{COMMAND_CHUNK, LogEntry, LogReader, Offset, extend_command_prefix, identity_of_bytes};

/// The bytes of the chunk before the last that the call ending an entry gives: `Availability.TAIL`.
const TAIL: usize = 512;
/// A piece that ends its entry.
const ENDS: u8 = 0x01;
/// The key the seal follows at an entry's end: `Availability.SEAL_KEY`.
const SEAL_KEY: &[u8] = b",\"seal\":";

impl<C: Pin, S: Sending> Responder<C, S> {
    /// Request `id`'s command as the log holds it at the request's seq, and whether its entry extends the request's
    /// prefix before it to the one after it. One that does not is not the log's at that place: a defence that posted
    /// other prefixes asked for it, its game is its own, nothing is struck, and it is kept in `unjoined`, logged once,
    /// before any alert is raised for it.
    /// Error cases:
    /// - the log cannot be read, or lacks the command
    pub(super) async fn judge_command(&mut self, id: u64, challenge: &Challenge) -> anyhow::Result<(RangeEntry, bool)> {
        let seq = challenge.firstSeq;
        let (log, read) = (self.in_use()?, seq);
        let entry = tokio::task::spawn_blocking(move || entry_at(&log, read))
            .await
            .context("reading the requested command did not finish")??;
        let identity = identity_of_bytes(&entry.bytes, entry.chunked);
        let start = B256::from(challenge.startPrefix.0);
        let joined = extend_command_prefix(start.0, identity.digest) == challenge.endPrefix.0 && entry.chunked;
        if joined {
            self.unjoined.remove(&id);
        } else if self.unjoined.insert(id) {
            warn!(request = id, seq, "the requested command is not this log's entry at its place: it is not published");
        }
        Ok((entry, joined))
    }

    /// Publishes request `id`'s command, one chunk a call from where the relayer's publication stands, unless its entry
    /// is not the log's at the request's place (`judge_command`).
    /// Error cases:
    /// - a call sent earlier is still pending, a read or send fails, or the log lacks the command
    pub(super) async fn answer_command(&mut self, id: u64, challenge: &Challenge) -> anyhow::Result<()> {
        if let Some(landed) = self.sending.settle().await? {
            self.landed = self.landed.max(landed);
            return Ok(());
        }
        let track = {
            let block = self.chain.latest().await?;
            if block.number() < self.landed {
                return Ok(());
            }
            block.track(self.contract, id, self.relayer).await?
        };
        let seq = challenge.firstSeq;
        let (entry, joined) = self.judge_command(id, challenge).await?;
        if !joined {
            return Ok(());
        }
        let from = if track.started { track.chunks as usize } else { 0 };
        let calls = publish_calls(id, &entry.bytes, from)?;
        if overruns(&entry.bytes, from) {
            warn!(
                request = id,
                seq,
                chunks = from,
                "the relayer's publication counts the command's chunks or more: ending it, which the contract discards, to publish again"
            );
        }
        let of = calls.len() + from;
        for (index, call) in calls.into_iter().enumerate() {
            // A copy stops once another publisher's entry stands, and either role once the log changes.
            if !self.may_send(id, challenge).await? {
                return Ok(());
            }
            self.landed = self.sending.send(self.contract, call.abi_encode()).await?;
            debug!(request = id, chunk = from + index + 1, of, "published part of the requested command");
        }
        if !overruns(&entry.bytes, from) {
            info!(request = id, seq, "published the requested command");
        }
        Ok(())
    }
}

/// The calls publishing command entry `bytes` for request `id`, one chunk each, from chunk `from` on: the last gives
/// the end of the chunk before it only when it is too short to hold the seal's ending, which the contract then reads
/// from it.
/// Error cases:
/// - a chunk's length does not fit the pieces' three bytes
pub(crate) fn publish_calls(id: u64, bytes: &[u8], from: usize) -> anyhow::Result<Vec<publishCommandCall>> {
    if overruns(bytes, from) {
        // One call ending the publication with a whole chunk of zeros, long enough to need no tail, gives an entry no
        // request names, which the contract discards; the next poll publishes from the first chunk.
        let mut pieces = vec![ENDS];
        pieces.extend_from_slice(&u32::try_from(COMMAND_CHUNK)?.to_be_bytes()[1..]);
        pieces.resize(pieces.len() + COMMAND_CHUNK, 0);
        return Ok(vec![publishCommandCall {
            id: U256::from(id),
            pieces: pieces.into(),
            previousTail: Vec::new().into(),
        }]);
    }
    let chunks: Vec<&[u8]> = bytes.chunks(COMMAND_CHUNK).collect();
    // The seal's key, the seal and the closing brace, which the contract reads at the entry's end.
    let ending = sealed_ending(bytes);
    let mut calls = Vec::with_capacity(chunks.len().saturating_sub(from));
    for (index, chunk) in chunks.iter().enumerate().skip(from) {
        let last = index + 1 == chunks.len();
        let mut pieces = vec![if last { ENDS } else { 0 }];
        pieces.extend_from_slice(&u32::try_from(chunk.len()).context("a chunk past u32")?.to_be_bytes()[1..]);
        pieces.extend_from_slice(chunk);
        let previous_tail = match (index, ending) {
            (1.., Some(ending)) if last && chunk.len() < ending => chunks[index - 1][COMMAND_CHUNK - TAIL..].to_vec(),
            _ => Vec::new(),
        };
        calls.push(publishCommandCall {
            id: U256::from(id),
            pieces: pieces.into(),
            previousTail: previous_tail.into(),
        });
    }
    Ok(calls)
}

/// Whether a publication standing at `from` chunks of command entry `bytes` cannot go on: it counts every chunk of the
/// entry or more, the last of which only the call ending it counts, as when a chunk landed twice, one sent again after a
/// restart while the first was still pending.
pub(crate) fn overruns(bytes: &[u8], from: usize) -> bool {
    from >= bytes.len().div_ceil(COMMAND_CHUNK)
}

/// The length of `entry`'s ending from its last seal key: the key, the seal and the closing brace; none for an entry with
/// no seal key.
fn sealed_ending(entry: &[u8]) -> Option<usize> {
    entry.windows(SEAL_KEY.len()).rposition(|window| window == SEAL_KEY).map(|at| entry.len() - at)
}

/// The command entry at `seq` in the log `log` holds, as its identity hashes it.
/// Error cases:
/// - the log cannot be read, or holds no command at `seq`
fn entry_at(log: &LogSource, seq: u64) -> anyhow::Result<RangeEntry> {
    let mut reader = LogReader::open(&log.dir, Offset::start_of(seq), log.manifest.clone())
        .context("reading the log for the requested command")?;
    while let Some((offset, entry)) = reader.next_entry()? {
        if offset.seq > seq {
            break;
        }
        if let LogEntry::Command(command) = entry
            && command.sequenced.seq == seq
        {
            let (bytes, chunked) = crate::log::canonical_entry(&command)?;
            return Ok(RangeEntry { seq, bytes, chunked });
        }
    }
    anyhow::bail!("the log holds no command at seq {seq}")
}

#[cfg(test)]
mod tests {
    use super::{COMMAND_CHUNK, ENDS, overruns, publish_calls, sealed_ending};

    /// A publication counting the entry's chunks or more is ended by one call of a whole zero chunk with no tail, which
    /// the contract discards (`AvailabilityCommand.t.sol`'s overrun test sends the same); a short one goes on.
    #[test]
    fn an_overrun_publication_is_ended_with_one_whole_zero_chunk() {
        let entry = vec![b'x'; COMMAND_CHUNK + 100];
        assert!(!overruns(&entry, 1));
        assert_eq!(publish_calls(7, &entry, 1).unwrap().len(), 1, "the last chunk");
        for from in [2, 3] {
            assert!(overruns(&entry, from));
            let calls = publish_calls(7, &entry, from).unwrap();
            assert_eq!(calls.len(), 1);
            let pieces = &calls[0].pieces;
            assert_eq!(pieces[..4], [ENDS, 0x01, 0x00, 0x00], "ends, a whole chunk's length");
            assert_eq!(pieces.len(), 4 + COMMAND_CHUNK);
            assert!(pieces[4..].iter().all(|byte| *byte == 0));
            assert!(calls[0].previousTail.is_empty());
        }
    }

    #[test]
    fn an_entrys_sealed_ending_runs_from_its_last_seal_key() {
        assert_eq!(sealed_ending(br#"{"seq":1,"seal":"0xab"}"#), Some(r#","seal":"0xab"}"#.len()));
        assert_eq!(sealed_ending(br#"{"seq":1}"#), None);
    }
}
