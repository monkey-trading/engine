//! The pieces of a range as `Availability.publish` takes them: each a flags byte, a three-byte big-endian length and
//! that many bytes, a v2 entry's in its 64 KiB chunks and an older entry's whole, packed into calls that each fit a
//! transaction.

use anyhow::ensure;
use engine_core::eip712::B256;

use crate::availability::range::RangeEntry;
use crate::log::{COMMAND_CHUNK, extend_command_prefix, identity_of_bytes};

/// The most bytes of pieces one call carries: under the 94,884 bytes of calldata the chain's sequencer was seen to
/// include, with room for the call's own encoding.
pub(crate) const CALL_PIECES: usize = 90_000;
/// The flag of a piece that ends its entry.
const ENDS: u8 = 0x01;
/// The flag of an entry hashed whole.
const WHOLE: u8 = 0x02;
/// A piece's header: its flags and length.
const HEADER: usize = 4;

/// A publication's place: the seq of the entry it publishes next, and the chunks of it already taken.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Place {
    pub seq: u64,
    pub chunks: u32,
}

/// The calls that publish `range` from `place` on, each carrying at most `limit` bytes of pieces.
/// Error cases:
/// - `place` lies outside the range, past an entry's chunks, or inside an entry hashed whole
/// - an entry's piece does not fit one call
pub(crate) fn calls_from(range: &[RangeEntry], place: Place, limit: usize) -> anyhow::Result<Vec<Vec<u8>>> {
    let first = range.iter().position(|entry| entry.seq == place.seq);
    let Some(first) = first else { anyhow::bail!("the publication's next seq {} is not in the range", place.seq) };
    let mut calls = Vec::new();
    let mut call = Vec::new();
    for (i, entry) in range[first..].iter().enumerate() {
        let skip = if i == 0 { place.chunks as usize } else { 0 };
        for piece in pieces_of(entry, skip)? {
            ensure!(piece.len() <= limit, "the entry at seq {} does not fit one call", entry.seq);
            if call.len() + piece.len() > limit {
                calls.push(std::mem::take(&mut call));
            }
            call.extend_from_slice(&piece);
        }
    }
    if !call.is_empty() {
        calls.push(call);
    }
    Ok(calls)
}

/// The pieces that take a publication at `place` to the range's last seq, `end`, with filler the contract cannot match to
/// the committed prefix, so it discards the publication and its publisher starts again: a one-byte piece ending the
/// entry in progress, if any, then a one-byte entry hashed whole for each seq after it.
pub(crate) fn abandon(place: Place, end: u64) -> Vec<u8> {
    let mut pieces = Vec::new();
    let mut seq = place.seq;
    if place.chunks > 0 {
        pieces.extend_from_slice(&piece(ENDS, b"}"));
        seq += 1;
    }
    for _ in seq..=end {
        pieces.extend_from_slice(&piece(ENDS | WHOLE, b"}"));
    }
    pieces
}

/// The command prefix after `range`'s entries before `seq`, from `start`, the prefix before its first; none for a seq
/// outside the range or one past its end.
pub(crate) fn prefix_before(range: &[RangeEntry], start: B256, seq: u64) -> Option<B256> {
    let first = range.first()?.seq;
    if seq < first || seq > first + range.len() as u64 {
        return None;
    }
    let mut prefix = start;
    for entry in range.iter().take((seq - first) as usize) {
        let identity = identity_of_bytes(&entry.bytes, entry.chunked);
        prefix = B256::from(extend_command_prefix(prefix.0, identity.digest));
    }
    Some(prefix)
}

/// `entry`'s pieces after its first `skip` chunks.
/// Error cases:
/// - `skip` is not below the entry's chunks, or is not zero for an entry hashed whole
fn pieces_of(entry: &RangeEntry, skip: usize) -> anyhow::Result<Vec<Vec<u8>>> {
    if !entry.chunked {
        ensure!(skip == 0, "an entry hashed whole has no chunks to skip");
        return Ok(vec![piece(ENDS | WHOLE, &entry.bytes)]);
    }
    let chunks: Vec<&[u8]> = entry.bytes.chunks(COMMAND_CHUNK).collect();
    ensure!(skip < chunks.len(), "the entry at seq {} has {} chunks, not past {skip}", entry.seq, chunks.len());
    let last = chunks.len() - 1;
    Ok(chunks.iter().enumerate().skip(skip).map(|(i, chunk)| piece(if i == last { ENDS } else { 0 }, chunk)).collect())
}

/// One piece as a publication carries it: its flags and its bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Piece<'a> {
    pub flags: u8,
    pub data: &'a [u8],
}

impl Piece<'_> {
    /// Whether the piece ends its entry.
    pub(crate) fn ends(&self) -> bool {
        self.flags & ENDS != 0
    }

    /// Whether the piece is an entry hashed whole.
    pub(crate) fn whole(&self) -> bool {
        self.flags & WHOLE != 0
    }
}

/// The pieces of `bytes`, a publication call's, as `Availability.publish` reads them.
/// Error cases:
/// - a piece overruns the bytes, is empty, or carries another flag
pub(crate) fn parse(bytes: &[u8]) -> anyhow::Result<Vec<Piece<'_>>> {
    let mut pieces = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        ensure!(bytes.len() - at >= HEADER, "a piece's header is cut short at {at}");
        let flags = bytes[at];
        let length = u32::from_be_bytes([0, bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize;
        ensure!(length != 0 && flags <= ENDS | WHOLE, "the piece at {at} is empty or carries another flag");
        ensure!(bytes.len() - at - HEADER >= length, "the piece at {at} overruns the call");
        pieces.push(Piece { flags, data: &bytes[at + HEADER..at + HEADER + length] });
        at += HEADER + length;
    }
    Ok(pieces)
}

/// One piece of `data` with `flags`.
fn piece(flags: u8, data: &[u8]) -> Vec<u8> {
    let length = u32::try_from(data.len()).expect("a piece is shorter than a call");
    let mut out = Vec::with_capacity(HEADER + data.len());
    out.push(flags);
    out.extend_from_slice(&length.to_be_bytes()[1..]);
    out.extend_from_slice(data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(seq: u64, len: usize, chunked: bool) -> RangeEntry {
        RangeEntry { seq, bytes: vec![b'x'; len], chunked }
    }

    /// Parses `calls` back into (flags, length) pairs.
    fn headers(calls: &[Vec<u8>]) -> Vec<(u8, usize)> {
        calls.iter().flat_map(|call| parse(call).unwrap()).map(|piece| (piece.flags, piece.data.len())).collect()
    }

    #[test]
    fn a_malformed_call_does_not_parse() {
        assert!(parse(&[ENDS, 0, 0]).is_err(), "a header cut short");
        assert!(parse(&[ENDS, 0, 0, 0]).is_err(), "empty");
        assert!(parse(&[0x04, 0, 0, 1, b'x']).is_err(), "another flag");
        assert!(parse(&[ENDS, 0, 0, 2, b'x']).is_err(), "an overrun");
        assert_eq!(parse(&[ENDS | WHOLE, 0, 0, 1, b'x']).unwrap(), [Piece { flags: ENDS | WHOLE, data: b"x" }]);
    }

    #[test]
    fn small_entries_pack_into_calls_under_the_bound() {
        let range: Vec<RangeEntry> = (0..300).map(|seq| entry(seq, 800, true)).collect();
        let calls = calls_from(&range, Place { seq: 0, chunks: 0 }, CALL_PIECES).unwrap();
        assert!(calls.iter().all(|call| call.len() <= CALL_PIECES));
        assert_eq!(calls.len(), (300 * 804usize).div_ceil(CALL_PIECES / 804 * 804));
        assert_eq!(headers(&calls), vec![(ENDS, 800); 300]);
    }

    #[test]
    fn a_large_v2_entry_goes_in_its_chunks_each_in_a_call_of_its_own_when_it_must() {
        let range = vec![entry(5, 100, true), entry(6, 2 * COMMAND_CHUNK + 10, true), entry(7, 100, true)];
        let calls = calls_from(&range, Place { seq: 5, chunks: 0 }, CALL_PIECES).unwrap();
        assert_eq!(headers(&calls), vec![(ENDS, 100), (0, COMMAND_CHUNK), (0, COMMAND_CHUNK), (ENDS, 10), (ENDS, 100)]);
        assert_eq!(calls.len(), 2, "a chunk and the small pieces around it share calls up to the bound");
        // Resuming inside the large entry skips the chunks taken.
        let resumed = calls_from(&range, Place { seq: 6, chunks: 1 }, CALL_PIECES).unwrap();
        assert_eq!(headers(&resumed), vec![(0, COMMAND_CHUNK), (ENDS, 10), (ENDS, 100)]);
    }

    #[test]
    fn an_entry_hashed_whole_is_one_piece_flagged_so() {
        let range = vec![entry(1, 300, false)];
        let calls = calls_from(&range, Place { seq: 1, chunks: 0 }, CALL_PIECES).unwrap();
        assert_eq!(headers(&calls), vec![(ENDS | WHOLE, 300)]);
        assert!(calls_from(&[entry(1, CALL_PIECES, false)], Place { seq: 1, chunks: 0 }, CALL_PIECES).is_err());
        assert!(calls_from(&range, Place { seq: 1, chunks: 1 }, CALL_PIECES).is_err(), "no chunks to skip");
    }

    #[test]
    fn an_abandoned_publication_ends_its_entry_then_fills_each_seq_to_the_end() {
        assert_eq!(parse(&abandon(Place { seq: 6, chunks: 2 }, 8)).unwrap().len(), 3, "the entry, then 7 and 8");
        let filled: Vec<(u8, usize)> =
            parse(&abandon(Place { seq: 6, chunks: 2 }, 8)).unwrap().iter().map(|p| (p.flags, p.data.len())).collect();
        assert_eq!(filled, [(ENDS, 1), (ENDS | WHOLE, 1), (ENDS | WHOLE, 1)]);
        let whole: Vec<u8> = parse(&abandon(Place { seq: 6, chunks: 0 }, 8)).unwrap().iter().map(|p| p.flags).collect();
        assert_eq!(whole, [ENDS | WHOLE; 3], "with no entry in progress, one entry a seq from 6");
    }

    #[test]
    fn the_prefix_before_a_seq_extends_the_start_by_the_entries_before_it() {
        let range = vec![entry(5, 10, true), entry(6, 20, false)];
        let start = B256::from([1; 32]);
        assert_eq!(prefix_before(&range, start, 5), Some(start));
        let after = |prefix: B256, entry: &RangeEntry| {
            B256::from(extend_command_prefix(prefix.0, identity_of_bytes(&entry.bytes, entry.chunked).digest))
        };
        assert_eq!(prefix_before(&range, start, 6), Some(after(start, &range[0])));
        assert_eq!(prefix_before(&range, start, 7), Some(after(after(start, &range[0]), &range[1])));
        assert_eq!(prefix_before(&range, start, 8), None);
        assert_eq!(prefix_before(&range, start, 4), None);
    }

    #[test]
    fn a_place_outside_the_range_or_past_an_entrys_chunks_is_refused() {
        let range = vec![entry(1, 10, true)];
        assert!(calls_from(&range, Place { seq: 2, chunks: 0 }, CALL_PIECES).is_err());
        assert!(calls_from(&range, Place { seq: 1, chunks: 1 }, CALL_PIECES).is_err());
    }
}
