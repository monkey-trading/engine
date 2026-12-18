//! The event stream of a micro-stepped command: each event's canonical bytes go into the entry's digest in order,
//! at most 64 KiB a unit. What a unit does not take waits as pending segments, and a long run of bytes the input
//! holds, such as a string an event copies from the command, waits as its place in the input, so a pending event
//! is never carried as bytes the input already commits.

use std::collections::VecDeque;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::event::{Earlier, Event};
use crate::machine::digest::EntryDigest;

/// The most bytes of event encodings a unit puts into the entry's digest: 64 KiB.
pub const EVENT_BYTES_PER_UNIT: usize = 65_536;
/// An event encoding at least this long is searched for runs of the input's bytes.
const ECHO_SCAN_MIN: usize = 4_096;
/// The run a search looks for, and the step between the places it looks from: every common run of at least
/// `ECHO_WINDOW + ECHO_STRIDE` bytes holds a place it looks from.
const ECHO_WINDOW: usize = 64;
const ECHO_STRIDE: usize = 32;

/// Bytes of an event encoding waiting to go into the entry's digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Segment {
    /// Bytes carried as they are.
    Bytes(#[serde(serialize_with = "hex_out", deserialize_with = "hex_in")] Vec<u8>),
    /// `len` bytes of the command's canonical encoding from `at`.
    Input { at: u64, len: u64 },
}

/// The stream's state between units.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Stream {
    /// The events queued so far, streamed or pending, which decides each one's separator.
    pub(crate) events: u64,
    /// Bytes queued and not yet in the digest, in order.
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    pub(crate) pending: VecDeque<Segment>,
    /// What the next unit may still read or take back of the events before it.
    #[serde(default)]
    pub(crate) earlier: Earlier,
}

impl Stream {
    /// Queues `event`'s canonical bytes after its separator, the first opening the entry's events.
    pub(crate) fn queue(&mut self, event: &Event, input: &[u8]) {
        let mut bytes = if self.events == 0 { b",\"events\":[".to_vec() } else { b",".to_vec() };
        // Every event is a tagged enum of encodable fields.
        serde_json::to_writer(&mut bytes, event).expect("an event encodes");
        self.events += 1;
        self.pending.extend(segments(bytes, input));
    }

    /// Queues the end of the entry's events: `]`, or an empty list when the command emitted none.
    pub(crate) fn close(&mut self) {
        let tail: &[u8] = if self.events == 0 { b",\"events\":[]" } else { b"]" };
        self.pending.push_back(Segment::Bytes(tail.to_vec()));
    }

    /// Puts up to `budget` pending bytes into `digest`, reading input segments from `input`. Returns the bytes put.
    pub(crate) fn absorb(&mut self, digest: &mut EntryDigest, input: &[u8], budget: usize) -> usize {
        let mut put = 0;
        while put < budget {
            let Some(front) = self.pending.front_mut() else { break };
            let left = budget - put;
            let done = match front {
                Segment::Bytes(bytes) => {
                    let take = left.min(bytes.len());
                    digest.absorb(&bytes[..take]);
                    bytes.drain(..take);
                    put += take;
                    bytes.is_empty()
                }
                Segment::Input { at, len } => {
                    let take = left.min(*len as usize);
                    digest.absorb(&input[*at as usize..*at as usize + take]);
                    *at += take as u64;
                    *len -= take as u64;
                    put += take;
                    *len == 0
                }
            };
            if done {
                self.pending.pop_front();
            }
        }
        put
    }
}

/// `bytes` as segments: as they are, or for a long encoding with each run of at least `ECHO_WINDOW +
/// ECHO_STRIDE` bytes the input holds as its place there, the earliest the search finds.
fn segments(bytes: Vec<u8>, input: &[u8]) -> Vec<Segment> {
    if bytes.len() < ECHO_SCAN_MIN {
        return vec![Segment::Bytes(bytes)];
    }
    let mut out = Vec::new();
    let (mut literal_from, mut at) = (0, 0);
    while at + ECHO_WINDOW <= bytes.len() {
        let Some(found) = input.windows(ECHO_WINDOW).position(|window| window == &bytes[at..at + ECHO_WINDOW]) else {
            at += ECHO_STRIDE;
            continue;
        };
        // The run widened both ways while the input still matches.
        let (mut start, mut input_start) = (at, found);
        while start > literal_from && input_start > 0 && bytes[start - 1] == input[input_start - 1] {
            start -= 1;
            input_start -= 1;
        }
        let (mut end, mut input_end) = (at + ECHO_WINDOW, found + ECHO_WINDOW);
        while end < bytes.len() && input_end < input.len() && bytes[end] == input[input_end] {
            end += 1;
            input_end += 1;
        }
        if start > literal_from {
            out.push(Segment::Bytes(bytes[literal_from..start].to_vec()));
        }
        out.push(Segment::Input { at: input_start as u64, len: (end - start) as u64 });
        (literal_from, at) = (end, end);
    }
    if literal_from < bytes.len() {
        out.push(Segment::Bytes(bytes[literal_from..].to_vec()));
    }
    out
}

/// Serializes bytes as 0x-prefixed hex.
fn hex_out<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&alloy_primitives::hex::encode_prefixed(bytes))
}

/// Reads 0x-prefixed hex.
/// Error cases:
/// - not hex
fn hex_in<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    let text = String::deserialize(deserializer)?;
    alloy_primitives::hex::decode(&text).map_err(serde::de::Error::custom)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything `segments` gives, read back from `input`.
    fn bytes_of(segments: &[Segment], input: &[u8]) -> Vec<u8> {
        segments
            .iter()
            .flat_map(|segment| match segment {
                Segment::Bytes(bytes) => bytes.clone(),
                Segment::Input { at, len } => input[*at as usize..(*at + *len) as usize].to_vec(),
            })
            .collect()
    }

    #[test]
    fn a_long_run_the_input_holds_is_kept_as_its_place_there() {
        let source: Vec<u8> = (0..200_000).map(|i| (b'a' + (i % 26) as u8) ^ (i / 7 % 3) as u8).collect();
        let input = [b"{\"source\":\"".as_slice(), &source, b"\"}"].concat();
        let event = [b"{\"reason\":\"malformed quote from ".as_slice(), &source, b"\"}"].concat();
        let segments = segments(event.clone(), &input);
        assert_eq!(bytes_of(&segments, &input), event);
        let carried: usize =
            segments.iter().map(|segment| if let Segment::Bytes(bytes) = segment { bytes.len() } else { 0 }).sum();
        assert!(carried < 2 * (ECHO_WINDOW + ECHO_STRIDE), "{carried} bytes carried of {}", event.len());
    }

    #[test]
    fn a_short_encoding_is_carried_as_it_is() {
        let input = b"{\"source\":\"xyz\"}".to_vec();
        assert_eq!(segments(b"{\"a\":1}".to_vec(), &input), vec![Segment::Bytes(b"{\"a\":1}".to_vec())]);
    }

    #[test]
    fn absorbing_in_budgets_gives_the_bytes_in_order() {
        let input: Vec<u8> = (0..300_000u32).map(|i| (i % 253) as u8).collect();
        let mut stream = Stream::default();
        stream.pending.push_back(Segment::Bytes(vec![7; 70_000]));
        stream.pending.push_back(Segment::Input { at: 5, len: 100_000 });
        stream.pending.push_back(Segment::Bytes(vec![9; 3]));
        let expected = [vec![7; 70_000], input[5..100_005].to_vec(), vec![9; 3]].concat();
        let mut whole = EntryDigest::new(true);
        whole.absorb(&expected);
        let mut digest = EntryDigest::new(true);
        let mut units = 0;
        while !stream.pending.is_empty() {
            assert!(stream.absorb(&mut digest, &input, EVENT_BYTES_PER_UNIT) <= EVENT_BYTES_PER_UNIT);
            units += 1;
        }
        assert_eq!(units, expected.len().div_ceil(EVENT_BYTES_PER_UNIT));
        assert_eq!(digest, whole);
    }
}
