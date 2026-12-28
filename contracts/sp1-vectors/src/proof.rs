//! A fixture proof as the SDK saves it, read with SP1's own types, and SP1's own verdict on it.

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sp1_hypercube::{HashableKey, SP1PcsProofInner, SP1RecursionProof, SP1VerifyingKey};
use sp1_primitives::{SP1Field, SP1GlobalContext, io::SP1PublicValues};
use sp1_verifier::SP1Proof;
use sp1_verifier::compressed::SP1CompressedVerifier;

/// `sp1_sdk::SP1ProofWithPublicValues`, field for field, as `save` writes it.
#[derive(Serialize, Deserialize)]
pub struct SavedProof {
    pub proof: SP1Proof,
    pub public_values: SP1PublicValues,
    pub sp1_version: String,
    pub tee_proof: Option<Vec<u8>>,
}

pub type Compressed = SP1RecursionProof<SP1GlobalContext, SP1PcsProofInner>;

/// A fixture: the compressed proof, the statement it commits and the program's key hash.
pub struct Fixture {
    pub proof: Compressed,
    pub statement: Vec<u8>,
    pub vkey_hash: [SP1Field; 8],
}

impl Fixture {
    /// Reads `proof.bin` and `vk.bin` from `dir`.
    /// Error cases:
    /// - `proof.bin` or `vk.bin` cannot be read or decoded
    /// - the proof is not a compressed proof
    pub fn read(dir: &Path) -> Result<Self> {
        let saved: SavedProof =
            bincode::deserialize(&std::fs::read(dir.join("proof.bin")).context("reading proof.bin")?)?;
        let vk: SP1VerifyingKey = bincode::deserialize(&std::fs::read(dir.join("vk.bin")).context("reading vk.bin")?)?;
        let SP1Proof::Compressed(proof) = saved.proof else { anyhow::bail!("the fixture is not a compressed proof") };
        Ok(Self { proof: *proof, statement: saved.public_values.to_vec(), vkey_hash: vk.hash_koalabear() })
    }

    /// SP1's own verdict: `SP1CompressedVerifier::verify_compressed_with_public_values`.
    pub fn sp1_accepts(proof: &Compressed, statement: &[u8], vkey_hash: &[SP1Field; 8]) -> bool {
        SP1CompressedVerifier::new().verify_compressed_with_public_values(proof, statement, vkey_hash).is_ok()
    }
}
