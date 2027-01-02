//! This library holds the commands of the `engine-guest` tool, which runs the replay dispute's SP1 guest
//! (`guest/program`).
//!
//! The tool checks that a guest is the one a release records, runs it on a step's input, and proves and verifies the
//! step. It also cuts a proof into the parts that the on-chain verifier's transactions carry. `main.rs` parses the
//! command line and calls these functions.
//!
//! - `program <elf>` prints the program hash that a release records for the guest. The hash is the verifying key's
//!   hash in the form that SP1's verifiers take a program's key (`HashableKey::bytes32`).
//! - `execute <elf> <input>...` runs the guest on each step's input without proving. It prints one JSON line for each
//!   input, with the cycles and the statement. Where `<input>.statement` exists beside the input, `execute` also
//!   compares the statement with it. That file holds the statement that a side computed natively.
//! - `prove <elf> <input> <proof> --program <hash>` proves a step, compressed, verifies the proof, and saves it. It
//!   also saves the statement's bytes beside the proof at `<proof>.statement`. The `--program` hash is the one that
//!   the release record (the `ReleasePrograms` contract) stores for the input's release. Before any prover starts,
//!   `prove` rejects a guest whose program hash differs from `--program`. With `--release`, it also rejects, before
//!   any prover starts, an input whose binding specifies another release. `prove` uses SP1's CPU prover, or with
//!   `--gpu` SP1's CUDA prover. The CPU prover reads its worker settings from the environment (`SP1_WORKER_*`).
//! - `verify <elf> <proof> --program <hash>` verifies a proof under the guest whose program hash the release records,
//!   and prints the statement. It rejects an ELF with another hash. With `--release`, it also requires the statement
//!   to name the checkpoint's release. With `--statement`, it also requires the statement to equal one that was
//!   computed natively.
//! - `parts <proof> <out>` cuts a compressed proof into the parts that `Sp1StepVerifier`'s transactions carry. It
//!   writes them into the directory `out`, in the layout of the verifier's fixture proof
//!   (`contracts/test/fixtures/sp1/proof/`). Each part is one file. A `meta.json` file holds the statement, the number
//!   of GKR parts and each query group's positions. A replay dispute side's verification session reads that
//!   directory.
//!
//! This library does not build the guest. `scripts/build-guest.sh` builds the ELF that these commands take.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, bail, ensure};
use engine_core::eip712::B256;
use engine_core::guest::{GuestInput, Statement};
use sp1_sdk::blocking::{LightProver, ProveRequest, Prover, ProverClient};
use sp1_sdk::{Elf, HashableKey, ProvingKey, SP1ProofWithPublicValues, SP1Stdin, SP1VerifyingKey};

/// Returns the program hash that a release records for a guest. The hash is the verifying key's hash, in the form that
/// SP1's verifiers take a program's key.
pub fn program_hash(vk: &SP1VerifyingKey) -> B256 {
    // `bytes32` returns the hash as `0x` followed by 64 hexadecimal digits, which is 32 bytes.
    vk.bytes32().parse().expect("a verifying key's hash is 32 bytes of hex")
}

/// Returns the guest's verifying key. SP1's light prover derives it from the ELF without proving.
/// Error cases:
/// - SP1 cannot set the ELF up as a program
pub fn verifying_key(elf: &Elf) -> anyhow::Result<SP1VerifyingKey> {
    let pk = LightProver::new().setup(elf.clone()).context("setting the guest up")?;
    Ok(pk.verifying_key().clone())
}

/// Runs the guest on each input and prints one JSON line for each. A line has the cycles and the statement, or the
/// reason the guest rejected the input. The function reports a rejection or a statement mismatch only after every
/// input has run.
/// Error cases:
/// - an input or its native statement cannot be read, and the function returns at once without running later inputs
/// - the guest rejects an input, or the run's public values are not a statement, reported after all inputs have run
/// - a statement differs from the input's native statement, which `<input>.statement` holds, reported in the same way
pub fn execute(elf: &Elf, inputs: &[PathBuf]) -> anyhow::Result<()> {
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

/// Returns the JSON for the `statement` field of a run's output line, and the reason the run fails, if it does.
/// The run fails in two cases. The first case is that the public values `public` are not a statement, whether or not
/// a native statement exists. The second case is that they are a statement but differ from `expected`, the native
/// statement's bytes.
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

/// Makes a compressed proof of the step that `input` holds, verifies the proof, and saves it to `out`. Writes the
/// statement's bytes to `<out>.statement`, and prints one JSON line.
///
/// The `program` argument is the program hash that the release record stores for the input's release. The `release`
/// argument, when given, is the release that the disputed checkpoint binds. The function checks both before any
/// prover starts, so a wrong guest or a wrong input costs no proving time. With `gpu`, SP1's CUDA prover proves, on an
/// NVIDIA GPU. Otherwise SP1's CPU prover proves.
/// Error cases:
/// - the guest's program hash is not `program`, so a proof under that guest would be of another release's guest
/// - the input cannot be read
/// - `release` is given and the input does not decode or specifies another release
/// - the guest does not set up, the guest rejects the input, or the proof does not verify or save
/// - the statement file cannot be written, or the proof's public values do not decode as a statement
pub fn prove(
    elf: Elf,
    input: &Path,
    out: &Path,
    program: B256,
    release: Option<B256>,
    gpu: bool,
) -> anyhow::Result<()> {
    held_to_program(program_hash(&verifying_key(&elf)?), program)?;
    let bytes = std::fs::read(input).with_context(|| format!("reading {}", input.display()))?;
    if let Some(release) = release {
        input_held_to_release(&bytes, release)?;
    }
    if gpu {
        prove_on(ProverClient::builder().cuda().build(), elf, input, bytes, out)
    } else {
        prove_on(ProverClient::builder().cpu().build(), elf, input, bytes, out)
    }
}

/// Proves the step whose input is `bytes` on `prover`, in the way that `prove` describes. The path `input` is only
/// printed in the output line. The function does not read it.
/// Error cases:
/// - the guest does not set up, the guest rejects the input, or the proof does not verify or save
/// - the statement file cannot be written, or the proof's public values do not decode as a statement
fn prove_on<P: Prover>(prover: P, elf: Elf, input: &Path, bytes: Vec<u8>, out: &Path) -> anyhow::Result<()> {
    let began = Instant::now();
    let pk = prover.setup(elf).map_err(|e| anyhow::anyhow!("setting the guest up: {e}"))?;
    let setup_s = began.elapsed().as_secs_f64();
    let began = Instant::now();
    let mut stdin = SP1Stdin::new();
    stdin.write_vec(bytes);
    let proof = prover.prove(&pk, stdin).compressed().run().map_err(|e| anyhow::anyhow!("proving the step: {e}"))?;
    let prove_s = began.elapsed().as_secs_f64();
    prover.verify(&proof, pk.verifying_key(), None).context("verifying the proof just made")?;
    proof.save(out).context("saving the proof")?;
    let statement_path = PathBuf::from(format!("{}.statement", out.display()));
    std::fs::write(&statement_path, proof.public_values.as_slice())
        .with_context(|| format!("writing {}", statement_path.display()))?;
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

/// Checks that the binding of the step input `bytes` specifies `release`, the release that the disputed checkpoint
/// binds. The guest copies the binding's release into its statement unchanged. The proof's statement therefore names
/// the same release.
/// Error cases:
/// - the bytes do not decode as a step's input
/// - the input's binding specifies another release
fn input_held_to_release(bytes: &[u8], release: B256) -> anyhow::Result<()> {
    let named = GuestInput::decode(bytes).context("the input does not decode as a step's input")?.binding.release;
    ensure!(named == release, "the input names release {named}, the checkpoint binds {release}");
    Ok(())
}

/// Cuts the compressed proof at `proof` into the parts that the on-chain verifier's transactions carry, writes them
/// into the directory `out`, and prints one JSON line.
///
/// The function writes the files into a staging directory first. The path of that directory is `out` with its
/// extension replaced by `partial`, or with `partial` added when `out` has none. The function clears the staging
/// directory if it already exists. The staging directory replaces `out` only after every file is written, so a
/// reader finds `out` whole or absent.
/// Error cases:
/// - the proof cannot be read, is not a compressed proof, or has a count that does not fit its width
/// - a file cannot be written, or `out` cannot be replaced
pub fn parts(proof: &Path, out: &Path) -> anyhow::Result<()> {
    let saved = std::fs::read(proof).with_context(|| format!("reading {}", proof.display()))?;
    let (statement, parts) = sp1_verifier_vectors::cut_saved(&saved)?;
    let meta = serde_json::json!({
        "statement": format!("0x{}", hex::encode(&statement)),
        "gkrParts": parts.gkr.len(),
        "queryPositions": parts.queries.iter().map(|(positions, _)| positions).collect::<Vec<_>>(),
    });
    let mut files: Vec<(String, Vec<u8>)> =
        parts.named().into_iter().map(|(name, bytes)| (format!("{name}.bin"), bytes)).collect();
    files.push(("meta.json".into(), (serde_json::to_string_pretty(&meta)? + "\n").into_bytes()));
    let staged = out.with_extension("partial");
    if staged.exists() {
        std::fs::remove_dir_all(&staged).with_context(|| format!("clearing {}", staged.display()))?;
    }
    std::fs::create_dir_all(&staged).with_context(|| format!("creating {}", staged.display()))?;
    for (name, bytes) in &files {
        let path = staged.join(name);
        std::fs::write(&path, bytes).with_context(|| format!("writing {}", path.display()))?;
    }
    if out.exists() {
        std::fs::remove_dir_all(out).with_context(|| format!("clearing {}", out.display()))?;
    }
    std::fs::rename(&staged, out).with_context(|| format!("moving {} to {}", staged.display(), out.display()))?;
    println!(
        "{{\"proof\":{},\"transcript_parts\":{},\"query_groups\":{},\"bytes\":{}}}",
        serde_json::to_string(&proof.display().to_string())?,
        parts.gkr.len() + 4,
        parts.queries.len(),
        files.iter().map(|(_, bytes)| bytes.len()).sum::<usize>(),
    );
    Ok(())
}

/// Verifies the proof at `proof` under the guest `elf`, and prints the proof's statement. The ELF must have the program
/// hash `program`.
/// Error cases:
/// - SP1 cannot set the ELF up as a program
/// - the ELF's program hash is not `program`, so the proof would be of another release's guest
/// - the proof does not load or verify
/// - the native statement file `native` is given and cannot be read
/// - the statement does not decode, names a release other than `release`, or differs from the native statement
pub fn verify(
    elf: &Elf,
    proof: &Path,
    program: B256,
    release: Option<B256>,
    native: Option<&Path>,
) -> anyhow::Result<()> {
    let vk = verifying_key(elf)?;
    held_to_program(program_hash(&vk), program)?;
    let proof = SP1ProofWithPublicValues::load(proof).context("loading the proof")?;
    LightProver::new().verify(&proof, &vk, None).context("the proof does not verify under the release's guest")?;
    let bytes = proof.public_values.to_vec();
    let expected = match native {
        Some(native) => Some(std::fs::read(native).with_context(|| format!("reading {}", native.display()))?),
        None => None,
    };
    let statement = held_to_checkpoint(&bytes, release, expected.as_deref())?;
    println!("{}", describe(&statement));
    Ok(())
}

/// Checks that the program hash `hash` of a guest equals `program`, the hash that a release records.
/// Error cases:
/// - the hashes differ, so a proof under the guest would be of another release's code
fn held_to_program(hash: B256, program: B256) -> anyhow::Result<()> {
    ensure!(hash == program, "the guest's program hash is {hash}, not {program}, the one the release records");
    Ok(())
}

/// Returns the statement that the public values `bytes` of a verified proof encode. When `release` is given, the
/// statement must name it. When `native` is given, `bytes` must equal it. `native` is the statement that a side
/// computed natively.
/// Error cases:
/// - the bytes do not decode as a statement
/// - the statement names a release other than `release`
/// - the bytes differ from `native`
fn held_to_checkpoint(bytes: &[u8], release: Option<B256>, native: Option<&[u8]>) -> anyhow::Result<Statement> {
    let statement = Statement::decode(bytes)?;
    if let Some(release) = release {
        let named = statement.binding.release;
        ensure!(named == release, "the proof's statement names release {named}, the checkpoint binds {release}");
    }
    if native.is_some_and(|native| native != bytes) {
        bail!("the proof's statement is not the one computed natively");
    }
    Ok(statement)
}

/// Returns the ELF that the file at `path` holds.
/// Error cases:
/// - the file cannot be read
pub fn read_elf(path: &Path) -> anyhow::Result<Elf> {
    Ok(std::fs::read(path).with_context(|| format!("reading {}", path.display()))?.into())
}

/// Returns the guest's standard input, which is the file `input` written as one vector.
/// Error cases:
/// - the file cannot be read
fn stdin(input: &Path) -> anyhow::Result<SP1Stdin> {
    let mut stdin = SP1Stdin::new();
    stdin.write_vec(std::fs::read(input).with_context(|| format!("reading {}", input.display()))?);
    Ok(stdin)
}

/// Returns the bytes of the statement that a side computed natively for `input`, which are in `<input>.statement`.
/// Returns `None` when that path does not exist.
/// Error cases:
/// - the file exists but cannot be read
fn native_statement(input: &Path) -> anyhow::Result<Option<Vec<u8>>> {
    let path = PathBuf::from(format!("{}.statement", input.display()));
    if !path.exists() {
        return Ok(None);
    }
    Ok(Some(std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?))
}

/// Returns the fields of `statement` as a JSON object, in a string.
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
    fn a_proof_is_held_to_the_releases_program_its_checkpoints_release_and_the_native_statement() {
        let program = B256::repeat_byte(1);
        assert!(held_to_program(program, program).is_ok());
        let other = held_to_program(B256::repeat_byte(2), program).unwrap_err();
        assert!(other.to_string().contains("the one the release records"), "{other}");
        let release = B256::repeat_byte(3);
        let mut statement = Statement::decode(&[0; 18 * 32]).expect("eighteen zero words decode as a statement");
        statement.binding.release = release;
        let bytes = statement.encode();
        assert_eq!(held_to_checkpoint(&bytes, Some(release), Some(&bytes)).expect("held").binding.release, release);
        assert!(held_to_checkpoint(&bytes, None, None).is_ok());
        let elsewhere = held_to_checkpoint(&bytes, Some(B256::repeat_byte(4)), None).unwrap_err();
        assert!(elsewhere.to_string().contains("the checkpoint binds"), "{elsewhere}");
        let unlike = held_to_checkpoint(&bytes, Some(release), Some(&[0; 18 * 32])).unwrap_err();
        assert!(unlike.to_string().contains("computed natively"), "{unlike}");
        assert!(held_to_checkpoint(b"no statement", None, None).is_err());
    }

    /// The fixture proof cuts into the parts the verifier's tests replay, byte for byte, and a `meta.json` whose
    /// statement, GKR parts and query positions are the committed fixture's.
    #[test]
    fn the_fixture_proof_cuts_into_the_verifiers_committed_parts() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let committed = root.join("contracts/test/fixtures/sp1/proof");
        let out = std::env::temp_dir().join(format!("engine-guest-parts-{}", std::process::id()));
        parts(&root.join("contracts/sp1-vectors/fixtures/compressed/proof.bin"), &out).expect("the fixture cuts");
        let meta = |dir: &Path| -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(dir.join("meta.json")).expect("a meta file")).expect("JSON")
        };
        let (cut, fixture) = (meta(&out), meta(&committed));
        for key in ["statement", "gkrParts", "queryPositions"] {
            assert_eq!(cut[key], fixture[key], "{key}");
        }
        let mut written = 0;
        for entry in std::fs::read_dir(&out).expect("the parts' directory") {
            let name = entry.expect("an entry").file_name();
            if name != "meta.json" {
                let bytes = std::fs::read(out.join(&name)).expect("a part");
                assert_eq!(bytes, std::fs::read(committed.join(&name)).expect("the committed part"), "{name:?}");
                written += 1;
            }
        }
        assert_eq!(written, 7 + 62, "seven transcript parts and 62 query groups");
        std::fs::remove_dir_all(&out).expect("the parts removed");
    }

    #[test]
    fn an_input_is_held_to_the_release_the_checkpoint_binds() {
        use engine_core::guest::Binding;
        let release = B256::repeat_byte(5);
        let input = GuestInput {
            binding: Binding { release, ..Binding::default() },
            lists: [Vec::new(), Vec::new()],
            command: b"a command".to_vec(),
            seal: None,
            witness: b"a witness".to_vec(),
        }
        .encode();
        assert!(input_held_to_release(&input, release).is_ok());
        let other = input_held_to_release(&input, B256::repeat_byte(6)).unwrap_err();
        assert!(other.to_string().contains("the checkpoint binds"), "{other}");
        let garbage = input_held_to_release(b"no input", release).unwrap_err();
        assert!(garbage.to_string().contains("does not decode as a step's input"), "{garbage}");
    }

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
