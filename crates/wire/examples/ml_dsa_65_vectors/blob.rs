//! The expanded key blob the on-chain verifier reads (`engine_wire::pq_blob`), and the SHAKE256 the vectors'
//! messages and malformed keys are built with.

use sha3::Shake256;
use sha3::digest::{ExtendableOutput, Update, XofReader};

pub use engine_wire::pq_blob::{code_hash, halves};

/// SHAKE256 of `input`, `len` bytes of it.
pub fn shake256(input: &[u8], len: usize) -> Vec<u8> {
    let mut out = vec![0; len];
    Shake256::default().chain(input).finalize_xof().read(&mut out);
    out
}
