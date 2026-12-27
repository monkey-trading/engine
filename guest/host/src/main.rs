//! `engine-guest`: runs the replay dispute's SP1 guest (`guest/program`) on the CPU.
//!
//! - `program <elf>` prints the program hash a release records for the guest: its verifying key's hash as SP1's
//!   verifiers take a program's key (`HashableKey::bytes32`).
//! - `execute <elf> <input>...` runs the guest on each step's input without proving, one JSON line each with its
//!   cycles and statement, and holds the statement to the one a side computed natively, `<input>.statement` beside
//!   the input, where there is one.
//! - `prove <elf> <input> <proof>` proves a step, compressed, verifies the proof and saves it. SP1's prover reads its
//!   worker settings from the environment (`SP1_WORKER_*`).
//! - `verify <elf> <proof> --program <hash>` verifies a proof under the guest whose program hash the release records,
//!   refusing an ELF whose hash is another's, and prints the statement; `--release` holds the statement to the
//!   checkpoint's release and `--statement` to a statement computed natively.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, bail, ensure};
use clap::{Parser, Subcommand};
use engine_core::eip712::B256;
use engine_core::guest::Statement;
use sp1_sdk::blocking::{LightProver, ProveRequest, Prover, ProverClient};
use sp1_sdk::{Elf, HashableKey, ProvingKey, SP1ProofWithPublicValues, SP1Stdin, SP1VerifyingKey};

#[derive(Parser)]
#[command(name = "engine-guest", about = "Runs the replay dispute's SP1 guest on the CPU")]
struct Cli {
    #[command(subcommand)]
    command: Run,
}

#[derive(Subcommand)]
enum Run {
    /// Prints the guest's program hash.
    Program { elf: PathBuf },
    /// Runs the guest on each input without proving.
    Execute {
        elf: PathBuf,
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
    },
    /// Proves a step, compressed, verifies the proof and saves it.
    Prove { elf: PathBuf, input: PathBuf, proof: PathBuf },
    /// Verifies a proof under the guest a release records.
    Verify {
        elf: PathBuf,
        proof: PathBuf,
        /// The program hash the release records.
        #[arg(long)]
        program: B256,
        /// The release the disputed checkpoint binds, which the statement must name.
        #[arg(long)]
        release: Option<B256>,
        /// A statement computed natively, which the proof's must be.
        #[arg(long)]
        statement: Option<PathBuf>,
    },
}

/// Runs the command the arguments name.
fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Run::Program { elf } => {
            let vk = verifying_key(&read_elf(&elf)?)?;
            println!("{}", program_hash(&vk));
        }
        Run::Execute { elf, inputs } => execute(&read_elf(&elf)?, &inputs)?,
        Run::Prove { elf, input, proof } => prove(read_elf(&elf)?, &input, &proof)?,
        Run::Verify { elf, proof, program, release, statement } => {
            verify(&read_elf(&elf)?, &proof, program, release, statement.as_deref())?
        }
    }
    Ok(())
}

/// The program hash a release records: the verifying key's hash as SP1's verifiers take a program's key.
fn program_hash(vk: &SP1VerifyingKey) -> B256 {
    // SP1 prints the hash as 32 bytes of hex after `0x`.
    vk.bytes32().parse().expect("a verifying key's hash is 32 bytes of hex")
}

/// The guest's verifying key, which SP1's light prover derives from the ELF without proving.
/// Error cases:
/// - the ELF is not a program SP1 sets up
fn verifying_key(elf: &Elf) -> anyhow::Result<SP1VerifyingKey> {
    let pk = LightProver::new().setup(elf.clone()).context("setting the guest up")?;
    Ok(pk.verifying_key().clone())
}

/// Runs the guest on each input, printing one JSON line each, and fails once all have run if any was refused or
/// stated other than its native statement.
/// Error cases:
/// - an input or its native statement cannot be read, or one does not run to a statement that matches
fn execute(elf: &Elf, inputs: &[PathBuf]) -> anyhow::Result<()> {
    let prover = LightProver::new();
    let mut failed = Vec::new();
    for input in inputs {
        let began = Instant::now();
        let run = prover.execute(elf.clone(), stdin(input)?).run();
        let seconds = began.elapsed().as_secs_f64();
        let expected = native_statement(input)?;
        match run {
            Ok((public, report)) => {
                let bytes = public.to_vec();
                let matches = expected.as_ref().map(|expected| *expected == bytes);
                let (statement, failure) = judged(&bytes, expected.as_deref());
                println!(
                    "{{\"input\":{},\"cycles\":{},\"execute_s\":{seconds:.3},\"matches_native\":{},\"statement\":{statement}}}",
                    serde_json::to_string(&input.display().to_string())?,
                    report.total_instruction_count(),
                    matches.map_or("null".into(), |m| m.to_string()),
                );
                failed.extend(failure.map(|failure| format!("{}: {failure}", input.display())));
            }
            Err(e) => {
                println!(
                    "{{\"input\":{},\"refused\":{}}}",
                    serde_json::to_string(&input.display().to_string())?,
                    serde_json::to_string(&e.to_string())?
                );
                failed.push(format!("{}: refused: {e}", input.display()));
            }
        }
    }
    ensure!(failed.is_empty(), "{}", failed.join("; "));
    Ok(())
}

/// What a run's public values `public` state, as its JSON line's `statement`, and why the run fails, if it does: public
/// values that are no statement, whatever the input's native statement, or a statement other than `expected`, the
/// native one.
fn judged(public: &[u8], expected: Option<&[u8]>) -> (String, Option<String>) {
    match Statement::decode(public) {
        Ok(statement) => {
            let differs = expected.is_some_and(|expected| expected != public);
            (describe(&statement), differs.then(|| "its statement is not the native one".to_owned()))
        }
        Err(e) => {
            let quoted = serde_json::to_string(&format!("not a statement: {e}")).expect("a string encodes");
            (quoted, Some(format!("its public values are not a statement: {e}")))
        }
    }
}

/// Proves the step `input` holds, compressed, verifies the proof and saves it to `out`, printing one JSON line.
/// Error cases:
/// - the input cannot be read, the guest refuses it, or the proof does not verify or save
fn prove(elf: Elf, input: &Path, out: &Path) -> anyhow::Result<()> {
    let prover = ProverClient::builder().cpu().build();
    let began = Instant::now();
    let pk = prover.setup(elf).context("setting the guest up")?;
    let setup_s = began.elapsed().as_secs_f64();
    let began = Instant::now();
    let proof = prover.prove(&pk, stdin(input)?).compressed().run().context("proving the step")?;
    let prove_s = began.elapsed().as_secs_f64();
    prover.verify(&proof, pk.verifying_key(), None).context("verifying the proof just made")?;
    proof.save(out).context("saving the proof")?;
    let statement = Statement::decode(proof.public_values.as_slice())?;
    println!(
        "{{\"input\":{},\"program\":\"{}\",\"setup_s\":{setup_s:.1},\"prove_s\":{prove_s:.1},\"proof_bytes\":{},\"statement\":{}}}",
        serde_json::to_string(&input.display().to_string())?,
        program_hash(pk.verifying_key()),
        std::fs::metadata(out)?.len(),
        describe(&statement),
    );
    Ok(())
}

/// Verifies the proof at `proof` under the guest `elf`, which must be the program `program` names, and prints its
/// statement.
/// Error cases:
/// - the ELF's program hash is not `program`: the proof would be of another release's guest
/// - the proof does not load or verify, or its statement names another release than `release` or differs from the
///   native one at `native`
fn verify(elf: &Elf, proof: &Path, program: B256, release: Option<B256>, native: Option<&Path>) -> anyhow::Result<()> {
    let vk = verifying_key(elf)?;
    let hash = program_hash(&vk);
    ensure!(hash == program, "the guest's program hash is {hash}, not {program}, the one the release records");
    let proof = SP1ProofWithPublicValues::load(proof).context("loading the proof")?;
    LightProver::new().verify(&proof, &vk, None).context("the proof does not verify under the release's guest")?;
    let bytes = proof.public_values.to_vec();
    let statement = Statement::decode(&bytes)?;
    if let Some(release) = release {
        let named = statement.binding.release;
        ensure!(named == release, "the proof's statement names release {named}, the checkpoint binds {release}");
    }
    if let Some(native) = native {
        let expected = std::fs::read(native).with_context(|| format!("reading {}", native.display()))?;
        if expected != bytes {
            bail!("the proof's statement is not the one computed natively at {}", native.display());
        }
    }
    println!("{}", describe(&statement));
    Ok(())
}

/// The ELF at `path`.
/// Error cases:
/// - it cannot be read
fn read_elf(path: &Path) -> anyhow::Result<Elf> {
    Ok(std::fs::read(path).with_context(|| format!("reading {}", path.display()))?.into())
}

/// The guest's stdin: the step's input as one vector.
/// Error cases:
/// - the input cannot be read
fn stdin(input: &Path) -> anyhow::Result<SP1Stdin> {
    let mut stdin = SP1Stdin::new();
    stdin.write_vec(std::fs::read(input).with_context(|| format!("reading {}", input.display()))?);
    Ok(stdin)
}

/// The statement a side computed natively for `input`, at `<input>.statement`, if there is one.
/// Error cases:
/// - it exists but cannot be read
fn native_statement(input: &Path) -> anyhow::Result<Option<Vec<u8>>> {
    let path = PathBuf::from(format!("{}.statement", input.display()));
    if !path.exists() {
        return Ok(None);
    }
    Ok(Some(std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?))
}

/// A statement as JSON.
fn describe(statement: &Statement) -> String {
    let b = statement.binding;
    serde_json::json!({
        "chain_id": b.chain_id,
        "vault": b.vault,
        "game": b.game,
        "release": b.release,
        "step": b.step,
        "input": statement.input,
        "pre": statement.pre,
        "post": statement.post,
        "halt": statement.halt,
        "lists": statement.lists,
        "weights": statement.weights,
        "malformed": statement.malformed,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_values_that_are_no_statement_fail_as_a_json_string_and_a_statement_fails_only_unlike_its_native_one() {
        let (quoted, failure) = judged(b"no statement", None);
        let parsed: serde_json::Value = serde_json::from_str(&quoted).expect("valid JSON");
        assert!(parsed.as_str().is_some_and(|said| said.starts_with("not a statement")), "{parsed}");
        assert!(failure.is_some_and(|failure| failure.contains("not a statement")));
        let zeros = vec![0; 18 * 32];
        Statement::decode(&zeros).expect("eighteen zero words decode as a statement");
        let (described, failure) = judged(&zeros, None);
        assert!(serde_json::from_str::<serde_json::Value>(&described).expect("valid JSON").is_object());
        assert_eq!(failure, None, "no native statement to differ from");
        assert_eq!(judged(&zeros, Some(&zeros)).1, None);
        let mut other = zeros.clone();
        other[31] = 1;
        assert!(judged(&zeros, Some(&other)).1.is_some_and(|failure| failure.contains("not the native one")));
    }
}
