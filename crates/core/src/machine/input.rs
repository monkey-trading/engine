//! A command's input as a micro-step reads it: its canonical `Sequenced` encoding in 64 KiB chunks, committed by
//! I, a keccak Merkle root over the chunks with their length and the hash of the seal's encoding, which a dispute
//! takes from its defender. `Engine::step` holds the whole input, whose commitment must be the continuation's I, so
//! each chunk an input unit reads is I's; a step given one chunk proves it with `verify_chunk`.

use alloy_primitives::{B256, keccak256};
use serde::{Deserialize, Serialize};

use crate::command::Sequenced;

/// The bytes of a command's canonical encoding each input chunk holds: 64 KiB, the last chunk the rest.
pub const INPUT_CHUNK: usize = 65_536;

/// I: what a dispute commits to of a command's input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputCommitment {
    /// The keccak Merkle root over the encoding's chunks: each leaf `keccak(0x00 ‖ chunk)`, each node
    /// `keccak(0x01 ‖ left ‖ right)`, the leaves padded with zero hashes to a power of two.
    pub root: B256,
    /// The encoding's length in bytes.
    pub len: u64,
    /// The keccak hash of the seal's canonical encoding, for a sealed command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seal: Option<B256>,
}

/// A command's input: the command, its canonical encoding and the chunks' leaves, and its seal's encoding.
#[derive(Clone, Debug)]
pub struct CommandInput {
    sequenced: Sequenced,
    bytes: Vec<u8>,
    leaves: Vec<B256>,
    seal: Option<Vec<u8>>,
    commitment: InputCommitment,
}

impl CommandInput {
    /// The input of `sequenced`, sealed by the canonical encoding `seal` when it carries one.
    pub fn new(sequenced: Sequenced, seal: Option<Vec<u8>>) -> Self {
        // Every command is a struct of encodable fields.
        let bytes = serde_json::to_vec(&sequenced).expect("a sequenced command encodes");
        let hashed = Hashed::of(&bytes, seal.as_deref());
        Self::encoded(sequenced, bytes, seal, hashed)
    }

    /// The input of `sequenced`, whose canonical encoding the caller has checked `bytes` is, sealed by `seal`, which
    /// `hashed` hashes.
    pub(crate) fn encoded(sequenced: Sequenced, bytes: Vec<u8>, seal: Option<Vec<u8>>, hashed: Hashed) -> Self {
        let Hashed { leaves, commitment } = hashed;
        Self { sequenced, bytes, leaves, seal, commitment }
    }

    /// I, the commitment to this input.
    pub fn commitment(&self) -> InputCommitment {
        self.commitment
    }

    /// The command.
    pub fn sequenced(&self) -> &Sequenced {
        &self.sequenced
    }

    /// The command's canonical encoding.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The seal's canonical encoding, for a sealed command.
    pub fn seal(&self) -> Option<&[u8]> {
        self.seal.as_deref()
    }

    /// How many chunks the encoding takes.
    pub fn chunks(&self) -> u64 {
        self.leaves.len() as u64
    }

    /// The chunk at `index`.
    pub fn chunk(&self, index: u64) -> &[u8] {
        let start = index as usize * INPUT_CHUNK;
        &self.bytes[start..(start + INPUT_CHUNK).min(self.bytes.len())]
    }

    /// The sibling hashes from the chunk at `index` up to the root.
    pub fn proof(&self, index: u64) -> Vec<B256> {
        let mut level = padded(&self.leaves);
        let mut at = index as usize;
        let mut siblings = Vec::new();
        while level.len() > 1 {
            siblings.push(level[at ^ 1]);
            level = level.chunks(2).map(|pair| node(pair[0], pair[1])).collect();
            at /= 2;
        }
        siblings
    }
}

impl InputCommitment {
    /// I of the bytes `encoding` with the seal's encoding `seal`, whatever the bytes decode as.
    pub fn of(encoding: &[u8], seal: Option<&[u8]>) -> Self {
        Hashed::of(encoding, seal).commitment
    }
}

/// Bytes and a seal as an input hashes them, once: each chunk's leaf, and I.
pub(crate) struct Hashed {
    leaves: Vec<B256>,
    pub(crate) commitment: InputCommitment,
}

impl Hashed {
    /// The leaves and I of the bytes `encoding` with the seal's encoding `seal`, whatever the bytes decode as.
    pub(crate) fn of(encoding: &[u8], seal: Option<&[u8]>) -> Self {
        let leaves: Vec<B256> = encoding.chunks(INPUT_CHUNK).map(leaf).collect();
        let commitment =
            InputCommitment { root: root_of(&leaves), len: encoding.len() as u64, seal: seal.map(keccak256) };
        Self { leaves, commitment }
    }
}

/// Whether `chunk` is the chunk at `index` of the input `commitment` names, by `proof`, and has the length that
/// chunk takes.
pub fn verify_chunk(commitment: &InputCommitment, index: u64, chunk: &[u8], proof: &[B256]) -> bool {
    let chunks = commitment.len.div_ceil(INPUT_CHUNK as u64);
    if index >= chunks {
        return false;
    }
    let expected = if index + 1 == chunks { commitment.len - index * INPUT_CHUNK as u64 } else { INPUT_CHUNK as u64 };
    let width = u32::try_from(proof.len()).ok().and_then(|depth| 1u64.checked_shl(depth));
    if chunk.len() as u64 != expected || width != Some(chunks.next_power_of_two()) {
        return false;
    }
    let mut hash = leaf(chunk);
    for (depth, sibling) in proof.iter().enumerate() {
        hash = if index >> depth & 1 == 0 { node(hash, *sibling) } else { node(*sibling, hash) };
    }
    hash == commitment.root
}

/// A chunk's leaf.
fn leaf(chunk: &[u8]) -> B256 {
    keccak256([&[0u8][..], chunk].concat())
}

/// The parent of two hashes.
fn node(left: B256, right: B256) -> B256 {
    keccak256([&[1u8][..], left.as_slice(), right.as_slice()].concat())
}

/// `leaves` padded with zero hashes to a power of two.
fn padded(leaves: &[B256]) -> Vec<B256> {
    let mut level = leaves.to_vec();
    level.resize(leaves.len().next_power_of_two(), B256::ZERO);
    level
}

/// The root over `leaves`.
fn root_of(leaves: &[B256]) -> B256 {
    let mut level = padded(leaves);
    while level.len() > 1 {
        level = level.chunks(2).map(|pair| node(pair[0], pair[1])).collect();
    }
    level[0]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::Command;
    use crate::types::AccountId;

    /// A deposit whose reference makes its encoding about `len` bytes long.
    fn input_of(len: usize, seal: Option<Vec<u8>>) -> CommandInput {
        let chain_ref = "r".repeat(len);
        let cmd = Command::Deposit { account: AccountId([1; 20]), amount: crate::Fixed::ONE, chain_ref };
        CommandInput::new(Sequenced { seq: 3, ts: 4, cmd }, seal)
    }

    #[test]
    fn every_chunk_proves_against_the_commitment_and_no_other_bytes_do() {
        for len in [10, INPUT_CHUNK, 3 * INPUT_CHUNK + 17] {
            let input = input_of(len, Some(b"seal".to_vec()));
            let commitment = input.commitment();
            assert_eq!(commitment.len, input.bytes().len() as u64);
            assert_eq!(commitment.seal, Some(keccak256(b"seal")));
            for index in 0..input.chunks() {
                let proof = input.proof(index);
                assert!(verify_chunk(&commitment, index, input.chunk(index), &proof), "chunk {index} of {len}");
                let mut altered = input.chunk(index).to_vec();
                altered[0] ^= 1;
                assert!(!verify_chunk(&commitment, index, &altered, &proof), "an altered chunk {index} is refused");
                assert!(!verify_chunk(&commitment, index + 1, input.chunk(index), &proof), "a chunk at another index");
            }
        }
    }

    #[test]
    fn a_chunk_of_the_wrong_length_is_refused() {
        let input = input_of(2 * INPUT_CHUNK, None);
        let commitment = input.commitment();
        let proof = input.proof(0);
        assert!(!verify_chunk(&commitment, 0, &input.chunk(0)[..INPUT_CHUNK - 1], &proof));
    }
}
