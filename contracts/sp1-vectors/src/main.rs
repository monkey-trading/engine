//! `sp1-verifier-vectors`: holds the on-chain verifier of SP1 6.10's compressed proof to SP1's own Rust code.
//!
//! - `generate <contracts dir>` writes the contracts generated from SP1's code into `src/sp1/generated/`.
//! - `vectors <contracts dir>` writes the primitives' test vectors into `test/fixtures/sp1/vectors.json`.
//! - `check <contracts dir>` fails unless the generated contracts, the vectors and the fixture proof's parts are what
//!   this build of SP1's code writes.
//! - `parts <fixture dir> <contracts dir>` cuts a fixture proof into the parts the contracts read, into
//!   `test/fixtures/sp1/proof/`.
//! - `stats` prints the compress machine's chips; `inspect <fixture dir>` a fixture proof's verdict and sizes.
//! - `prove <elf> <statement> <out dir>`, with the `prove` feature, makes a fixture proof (`prove.rs`).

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

/// The GKR layers and the queries each part of a fixture holds: what fits one transaction of 32 million gas.
const GKR_LAYERS_PER_PART: usize = 7;
const QUERIES_PER_PART: usize = 2;

/// Where the fixture proof's files go, under `contracts/`.
const PROOF_DIR: &str = "test/fixtures/sp1/proof";

/// The fixture proof's files, by their path under `PROOF_DIR`: each part (`<part>.bin`), each mutation's changed parts
/// (`mutations/`), the griefer's header, and `meta.json` with the statement, the program, the query positions, SP1's
/// checkpoints and the mutations' list.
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

fn vectors_json() -> Result<String> {
    Ok(serde_json::to_string_pretty(&vectors::all())? + "\n")
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(feature = "prove")]
    if let [command, elf, statement, out] = args.as_slice() {
        if command == "prove" {
            return prove::run(Path::new(elf), Path::new(statement), Path::new(out));
        }
    }
    if let [command, dir, contracts] = args.as_slice() {
        if command == "parts" {
            // The files are all made, then written beside the committed ones, which they replace only once written.
            let files = proof_files(Path::new(dir))?;
            let out = Path::new(contracts).join(PROOF_DIR);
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
            return std::fs::rename(&staged, &out).with_context(|| format!("moving {}", staged.display()));
        }
    }
    if let [command, dir] = args.as_slice() {
        if command == "inspect" {
            print!("{}", inspect::run(Path::new(dir))?);
            return Ok(());
        }
    }
    if args.as_slice() == ["stats"] {
        print!("{}", shape::stats());
        return Ok(());
    }
    let (command, contracts) = match args.as_slice() {
        [command, contracts] => (command.as_str(), PathBuf::from(contracts)),
        _ => bail!("usage: sp1-verifier-vectors <generate|vectors|check> <contracts dir>"),
    };
    match command {
        "generate" => generate::write(&contracts),
        "vectors" => {
            let path = vectors_path(&contracts);
            std::fs::create_dir_all(path.parent().expect("a fixture has a directory"))?;
            std::fs::write(&path, vectors_json()?).with_context(|| format!("writing {}", path.display()))
        }
        "check" => {
            generate::check(&contracts)?;
            let committed = std::fs::read_to_string(vectors_path(&contracts)).unwrap_or_default();
            ensure!(
                committed == vectors_json()?,
                "the test vectors differ from SP1's code; run `cargo run -- vectors ..`"
            );
            let files = proof_files(&contracts.join("sp1-vectors/fixtures/compressed"))?;
            let out = contracts.join(PROOF_DIR);
            let mut committed = Vec::new();
            listed(&out, "", &mut committed)?;
            committed.sort();
            let mut expected: Vec<String> = files.iter().map(|(name, _)| name.clone()).collect();
            expected.sort();
            ensure!(committed == expected, "the proof's files differ from SP1's; run `cargo run -- parts ..`");
            for (name, bytes) in &files {
                ensure!(
                    std::fs::read(out.join(name))? == *bytes,
                    "{name} differs from SP1's; run `cargo run -- parts ..`"
                );
            }
            Ok(())
        }
        other => bail!("unknown command {other}"),
    }
}
