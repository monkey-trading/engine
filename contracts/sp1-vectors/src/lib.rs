//! `sp1-verifier-vectors`: holds the on-chain verifier of SP1 6.10's compressed proof to SP1's own Rust code. The
//! library holds each command; `main.rs` reads the command line.
//!
//! - `generate <contracts dir>` writes the contracts generated from SP1's code into `src/sp1/generated/`.
//! - `vectors <contracts dir>` writes the primitives' test vectors into `test/fixtures/sp1/vectors.json`.
//! - `check <contracts dir>` fails unless the generated contracts, the vectors and the fixture proof's parts are what
//!   this build of SP1's code writes.
//! - `parts <fixture dir> <contracts dir>` cuts a fixture proof into the parts the contracts read, into
//!   `test/fixtures/sp1/proof/`.
//! - `stats` prints the compress machine's chips; `inspect <fixture dir>` a fixture proof's verdict and sizes.
//! - `prove <elf> <statement> <out dir>`, with the `prove` feature, makes a fixture proof (`prove.rs`).
//!
//! The library also cuts any compressed proof into the verifier's parts (`cut_saved`), which the replay dispute's
//! `engine-guest parts` writes for a side's verification session.

mod air;
mod generate;
mod inspect;
mod mutate;
mod parts;
mod poseidon2;
mod proof;
#[cfg(feature = "prove")]
mod prove;
mod shape;
mod trace;
mod vectors;
mod writer;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
pub use parts::Parts;

/// The GKR layers and the queries each part of a proof holds: what fits one transaction of 32 million gas.
const GKR_LAYERS_PER_PART: usize = 7;
const QUERIES_PER_PART: usize = 2;

/// Where the fixture proof's files go, under `contracts/`.
const PROOF_DIR: &str = "test/fixtures/sp1/proof";

/// The fixture proof's files, by their path under `PROOF_DIR`: each part (`<part>.bin`), each mutation's changed parts
/// (`mutations/`), the griefer's header, and `meta.json` with the statement, the program, the query positions, SP1's
/// checkpoints and the mutations' list.
/// Error cases:
/// - the fixture cannot be read, or SP1 refuses it
/// - a mutation SP1 accepts, or one that changes no part
/// - SP1's verifier cannot be run piece by piece on it
fn proof_files(dir: &Path) -> Result<parts::Files> {
    let fixture = proof::Fixture::read(dir)?;
    ensure!(
        proof::Fixture::sp1_accepts(&fixture.proof, &fixture.statement, &fixture.vkey_hash),
        "SP1 accepts the fixture"
    );
    let program = std::fs::read_to_string(dir.join("program"))?;
    let cut = parts::cut(&fixture.proof, GKR_LAYERS_PER_PART, QUERIES_PER_PART)?;
    let checkpoints = trace::run(&fixture.proof)?;
    let mut meta = parts::meta(&fixture, &program, &cut, &checkpoints);
    let mut files: parts::Files = cut.named().into_iter().map(|(name, b)| (format!("{name}.bin"), b)).collect();
    let (mutations, mutated) = mutate::files(&fixture, &cut, GKR_LAYERS_PER_PART, QUERIES_PER_PART)?;
    meta["mutations"] = mutations;
    files.extend(mutated);
    files.push((
        "griefing-header.bin".into(),
        mutate::griefing_header(&fixture, GKR_LAYERS_PER_PART, QUERIES_PER_PART)?,
    ));
    files.push(("meta.json".into(), (serde_json::to_string_pretty(&meta)? + "\n").into_bytes()));
    Ok(files)
}

/// Every file under `dir`, by its path there.
/// Error cases:
/// - a directory cannot be read
fn listed(dir: &Path, prefix: &str, out: &mut Vec<String>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
        if entry.file_type()?.is_dir() {
            listed(&entry.path(), &format!("{name}/"), out)?;
        } else {
            out.push(name);
        }
    }
    Ok(())
}

fn vectors_path(contracts: &Path) -> PathBuf {
    contracts.join("test/fixtures/sp1/vectors.json")
}

/// The primitives' test vectors as `vectors.json` holds them.
/// Error cases:
/// - the vectors cannot be encoded
fn vectors_json() -> Result<String> {
    Ok(serde_json::to_string_pretty(&vectors::all())? + "\n")
}

/// `generate`: writes the contracts generated from SP1's code into `contracts`' `src/sp1/generated/`.
/// Error cases:
/// - a generator check fails against SP1's code (`generate::write`)
/// - a file cannot be written
pub fn write_generated(contracts: &Path) -> Result<()> {
    generate::write(contracts)
}

/// `vectors`: writes the primitives' test vectors into `contracts`' `test/fixtures/sp1/vectors.json`.
/// Error cases:
/// - the vectors cannot be computed or encoded
/// - the file cannot be written
pub fn write_vectors(contracts: &Path) -> Result<()> {
    let path = vectors_path(contracts);
    std::fs::create_dir_all(path.parent().expect("a fixture has a directory"))?;
    std::fs::write(&path, vectors_json()?).with_context(|| format!("writing {}", path.display()))
}

/// `parts`: cuts the fixture proof in `dir` into the proof's files under `contracts`. The files are all made, then
/// written beside the committed ones, which they replace only once written.
/// Error cases:
/// - the fixture cannot be read, or SP1 refuses it (`proof_files`)
/// - a file cannot be written, or the committed files cannot be replaced
pub fn write_parts(dir: &Path, contracts: &Path) -> Result<()> {
    let files = proof_files(dir)?;
    let out = contracts.join(PROOF_DIR);
    let staged = out.with_extension("partial");
    if staged.exists() {
        std::fs::remove_dir_all(&staged).with_context(|| format!("clearing {}", staged.display()))?;
    }
    for (name, bytes) in files {
        let path = staged.join(name);
        std::fs::create_dir_all(path.parent().expect("a file has a directory"))?;
        std::fs::write(&path, bytes).with_context(|| format!("writing {}", path.display()))?;
    }
    if out.exists() {
        std::fs::remove_dir_all(&out).with_context(|| format!("clearing {}", out.display()))?;
    }
    std::fs::rename(&staged, &out).with_context(|| format!("moving {}", staged.display()))
}

/// Cuts the compressed proof that SP1's SDK saved as `saved` (`SP1ProofWithPublicValues::save`) into the parts the
/// verifier's transactions carry, with as many GKR layers and queries a part as the fixture's. Returns the public
/// values the proof commits beside the parts.
/// Error cases:
/// - the bytes are no proof as the SDK saves one, or the proof is not a compressed proof
/// - a count does not fit its width
pub fn cut_saved(saved: &[u8]) -> Result<(Vec<u8>, Parts)> {
    let saved: proof::SavedProof = bincode::deserialize(saved).context("decoding the saved proof")?;
    let sp1_verifier::SP1Proof::Compressed(proof) = saved.proof else { bail!("the proof is not a compressed proof") };
    Ok((saved.public_values.to_vec(), parts::cut(&proof, GKR_LAYERS_PER_PART, QUERIES_PER_PART)?))
}

/// `check`: holds the generated contracts, the test vectors and the proof's files under `contracts` to what this
/// build of SP1's code writes.
/// Error cases:
/// - a generated contract differs (`generate::check`)
/// - the test vectors differ
/// - the proof's files differ, by name or by content
pub fn check(contracts: &Path) -> Result<()> {
    generate::check(contracts)?;
    let committed = std::fs::read_to_string(vectors_path(contracts)).unwrap_or_default();
    ensure!(committed == vectors_json()?, "the test vectors differ from SP1's code; run `cargo run -- vectors ..`");
    let files = proof_files(&contracts.join("sp1-vectors/fixtures/compressed"))?;
    let out = contracts.join(PROOF_DIR);
    let mut committed = Vec::new();
    listed(&out, "", &mut committed)?;
    committed.sort();
    let mut expected: Vec<String> = files.iter().map(|(name, _)| name.clone()).collect();
    expected.sort();
    ensure!(committed == expected, "the proof's files differ from SP1's; run `cargo run -- parts ..`");
    for (name, bytes) in &files {
        ensure!(std::fs::read(out.join(name))? == *bytes, "{name} differs from SP1's; run `cargo run -- parts ..`");
    }
    Ok(())
}

/// `inspect`: SP1's verdict on the fixture proof in `dir` and the sizes of its parts.
/// Error cases:
/// - the fixture cannot be read or cut
pub fn inspect(dir: &Path) -> Result<String> {
    inspect::run(dir)
}

/// `stats`: the compress machine's chips, their widths, constraints, interactions and programs.
pub fn stats() -> String {
    shape::stats()
}

/// `prove`: a fixture proof of `elf` on `statement`, into `out`, with SP1's CPU prover.
/// Error cases:
/// - the ELF or the statement cannot be read
/// - SP1 fails to prove, or refuses the proof it made
/// - the proof commits another statement
/// - the proof's files cannot be written
#[cfg(feature = "prove")]
pub fn prove(elf: &Path, statement: &Path, out: &Path) -> Result<()> {
    prove::run(elf, statement, out)
}
