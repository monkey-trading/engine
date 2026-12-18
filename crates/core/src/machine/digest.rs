//! A log entry's digest as a micro-step carries it: the command identity the log's command prefix extends by, over
//! the entry's canonical bytes, `{"seq":..,"ts":..,"cmd":{..},"events":[..],"seal":{..}}`. A command sealed in the
//! v2 format hashes in 64 KiB chunks, the first after `engine.log.command.v2` and each later one after the hash
//! before it; an older one hashes whole after `engine.log.command.v1`.

use alloy_primitives::B256;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::digest::common::hazmat::{SerializableState, SerializedState};
use sha2::{Digest, Sha256};

/// The bytes of a v2 entry's canonical encoding each chunk of its digest takes: 64 KiB.
pub const ENTRY_CHUNK: usize = 65_536;

/// The digest of an entry's bytes so far, resumable from its encoding.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryDigest {
    /// Whether the entry hashes in chunks, as a v2 seal's does.
    pub(crate) chunked: bool,
    /// The entry's bytes hashed so far.
    pub(crate) len: u64,
    /// The bytes of the open chunk hashed so far.
    pub(crate) in_chunk: u64,
    /// The hash of the last full chunk, which begins the open chunk's hash; none in the first chunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) chain: Option<B256>,
    /// The open hash's SHA-256 state: its eight words after its whole blocks, its block count and the bytes past
    /// them, as `sha2` serializes them.
    #[serde(serialize_with = "serialize_midstate", deserialize_with = "deserialize_midstate")]
    pub(crate) midstate: Sha256,
}

impl EntryDigest {
    /// The digest of no bytes yet, its first hash begun with the domain of the seal's format.
    pub fn new(chunked: bool) -> Self {
        let mut midstate = Sha256::new();
        midstate.update(if chunked { &b"engine.log.command.v2"[..] } else { &b"engine.log.command.v1"[..] });
        Self { chunked, len: 0, in_chunk: 0, chain: None, midstate }
    }

    /// Hashes `bytes` of the entry, chaining past each full chunk.
    pub fn absorb(&mut self, mut bytes: &[u8]) {
        self.len += bytes.len() as u64;
        if !self.chunked {
            self.midstate.update(bytes);
            return;
        }
        while !bytes.is_empty() {
            if self.in_chunk == ENTRY_CHUNK as u64 {
                let previous = B256::from(<[u8; 32]>::from(std::mem::take(&mut self.midstate).finalize()));
                self.midstate.update(previous);
                self.chain = Some(previous);
                self.in_chunk = 0;
            }
            let take = bytes.len().min(ENTRY_CHUNK - self.in_chunk as usize);
            self.midstate.update(&bytes[..take]);
            self.in_chunk += take as u64;
            bytes = &bytes[take..];
        }
    }

    /// The entry's digest over the bytes absorbed.
    pub fn finalize(self) -> B256 {
        B256::from(<[u8; 32]>::from(self.midstate.finalize()))
    }

    /// The entry's bytes hashed so far.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether no byte of the entry is hashed yet.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl PartialEq for EntryDigest {
    /// Whether both digests have hashed the same bytes the same way, their SHA-256 states compared as serialized.
    fn eq(&self, other: &Self) -> bool {
        (self.chunked, self.len, self.in_chunk, self.chain) == (other.chunked, other.len, other.in_chunk, other.chain)
            && self.midstate.serialize() == other.midstate.serialize()
    }
}

impl Eq for EntryDigest {}

/// Serializes a SHA-256 state as the hex of `sha2`'s serialized state.
fn serialize_midstate<S: Serializer>(midstate: &Sha256, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&alloy_primitives::hex::encode_prefixed(midstate.serialize().as_slice()))
}

/// Reads a SHA-256 state from the hex of `sha2`'s serialized state.
/// Error cases:
/// - not hex, or not a serialized state of the right length and form
fn deserialize_midstate<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Sha256, D::Error> {
    use serde::de::Error;
    let text = String::deserialize(deserializer)?;
    let bytes = alloy_primitives::hex::decode(&text).map_err(D::Error::custom)?;
    let state = SerializedState::<Sha256>::try_from(bytes.as_slice()).map_err(|_| D::Error::custom("state length"))?;
    Sha256::deserialize(&state).map_err(|_| D::Error::custom("SHA-256 state"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The digest of `bytes` hashed at once, as the node's log computes it.
    fn whole(bytes: &[u8], chunked: bool) -> B256 {
        let mut digest = EntryDigest::new(chunked);
        digest.absorb(bytes);
        digest.finalize()
    }

    #[test]
    fn an_unchunked_digest_is_one_hash_after_the_v1_domain() {
        let expected: [u8; 32] =
            Sha256::new().chain_update(b"engine.log.command.v1").chain_update(b"{}").finalize().into();
        assert_eq!(whole(b"{}", false), B256::from(expected));
    }

    #[test]
    fn a_chunked_digest_chains_each_full_chunk_into_the_next() {
        let bytes = vec![b'x'; ENTRY_CHUNK + 5];
        let first: [u8; 32] =
            Sha256::new().chain_update(b"engine.log.command.v2").chain_update(&bytes[..ENTRY_CHUNK]).finalize().into();
        let expected: [u8; 32] =
            Sha256::new().chain_update(first).chain_update(&bytes[ENTRY_CHUNK..]).finalize().into();
        assert_eq!(whole(&bytes, true), B256::from(expected));
        let exact = vec![b'x'; ENTRY_CHUNK];
        let only: [u8; 32] =
            Sha256::new().chain_update(b"engine.log.command.v2").chain_update(&exact).finalize().into();
        assert_eq!(whole(&exact, true), B256::from(only), "a chunk exactly full starts no next chunk");
    }

    /// The encoding of a midstate is part of every claim's hash, so a dependency release that changed it would change
    /// the claims: the encoding after 100 bytes holds it, its eight words and block count worked out apart from `sha2`,
    /// then the open block's length and bytes.
    #[test]
    fn the_midstate_encodes_as_its_words_block_count_and_open_block() {
        let mut digest = EntryDigest::new(true);
        digest.absorb(&[b'a'; 100]);
        let encoded = serde_json::to_value(&digest).unwrap();
        let expected = "0xaffc3f3a80984b6163d341dc67e4e4149fb9b12d476509c72dc9d2f9d6c389fa0100000000000000\
            39616161616161616161616161616161616161616161616161616161616161\
            616161616161616161616161616161616161616161616161616161000000000000";
        assert_eq!(encoded["midstate"], expected);
        let finished = "0x96abca2f4a3e4b4ac543c9c193b99ca27c0814124960a0acce7da64cd75ddcb2";
        assert_eq!(digest.finalize().to_string(), finished);
    }

    #[test]
    fn a_digest_resumed_from_its_encoding_at_any_split_gives_the_same_hash() {
        let bytes: Vec<u8> = (0..(2 * ENTRY_CHUNK + 777)).map(|i| (i % 251) as u8).collect();
        for chunked in [false, true] {
            for split in [0, 1, 63, 64, 65, ENTRY_CHUNK - 1, ENTRY_CHUNK, ENTRY_CHUNK + 1, 2 * ENTRY_CHUNK + 3] {
                let mut digest = EntryDigest::new(chunked);
                digest.absorb(&bytes[..split]);
                let encoded = serde_json::to_vec(&digest).unwrap();
                let mut resumed: EntryDigest = serde_json::from_slice(&encoded).unwrap();
                assert_eq!(resumed, digest);
                resumed.absorb(&bytes[split..]);
                assert_eq!(resumed.finalize(), whole(&bytes, chunked), "split at {split}, chunked {chunked}");
            }
        }
    }
}
