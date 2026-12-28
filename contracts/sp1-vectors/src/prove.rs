//! `prove <elf> <statement> <out dir>`: a fixture proof, with the `prove` feature only. SP1's CPU prover proves the
//! fixture guest compressed on `statement` as its input, SP1's verifier checks the proof, and the proof, the
//! program's verifying key and its program hash go into `<out dir>`: `proof.bin`, `vk.bin` and `program`.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use sp1_sdk::blocking::{ProveRequest, Prover, ProverClient};
use sp1_sdk::{Elf, HashableKey, ProvingKey, SP1Stdin};

/// A fixture proof of `elf` on the statement in `statement`, with SP1's CPU prover, written to `out`.
/// Error cases:
/// - the ELF or the statement cannot be read
/// - SP1 fails to prove, or refuses the proof it made
/// - the proof commits another statement
/// - the proof's files cannot be written
pub fn run(elf: &Path, statement: &Path, out: &Path) -> Result<()> {
    let elf: Elf = std::fs::read(elf).with_context(|| format!("reading {}", elf.display()))?.into();
    let statement = std::fs::read(statement).with_context(|| format!("reading {}", statement.display()))?;
    let prover = ProverClient::builder().cpu().build();
    let pk = prover.setup(elf).context("setting the program up")?;
    let mut stdin = SP1Stdin::new();
    stdin.write_vec(statement.clone());
    let proof = prover.prove(&pk, stdin).compressed().run().context("proving")?;
    prover.verify(&proof, pk.verifying_key(), None).context("verifying the proof just made")?;
    ensure!(proof.public_values.as_slice() == statement.as_slice(), "the proof commits another statement");
    std::fs::create_dir_all(out)?;
    proof.save(out.join("proof.bin")).context("saving the proof")?;
    std::fs::write(out.join("vk.bin"), bincode::serialize(pk.verifying_key())?)?;
    std::fs::write(out.join("program"), format!("{}\n", pk.verifying_key().bytes32()))?;
    println!("program {}", pk.verifying_key().bytes32());
    Ok(())
}
