//! Writes the vectors the on-chain ML-DSA-65 verifier is held to, each verification with the verdict of
//! AWS-LC, RustCrypto's `ml-dsa` and libcrux: NIST ACVP's and Wycheproof's vectors, signatures under
//! random keys, malformed signatures, the inputs that cost the verifier most, rule cases under a
//! degenerate blob, and a signature that verifies only under a blob that is not its key's expansion. Each
//! key carries the code hashes of its canonical blob halves, which the on-chain expansion must reproduce.
//!
//! `cargo run -p engine-wire --example ml_dsa_65_vectors -- <out dir> [--zknox-kat <mldsa65_kat0.json>]`
//!
//! `--zknox-kat` checks this generator's blob against the one in the verifier's own repository for its
//! known-answer key.
//!
//! `cargo run -p engine-wire --example ml_dsa_65_vectors -- --blob <public key>` prints a key's PQ key id
//! and the code hashes of its blob's halves, which the key store records for it, from the key in standard
//! base64 as an attestation serves it: a reviewer's check of the blob a timelock proposal installs.

mod blob;
mod book;
mod generated;
mod isolated;
mod known;
mod rust_impls;
mod signature;

use std::path::{Path, PathBuf};

use anyhow::Context;
use serde_json::{Value, json};

use crate::book::Book;

/// Writes every vector file into the directory the first argument names.
/// Error cases:
/// - no output directory, or it cannot be written
/// - the published vectors do not parse, or an implementation fails to derive a key or sign
/// - `--zknox-kat`'s file cannot be read, or its blob differs from this generator's
fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--blob") {
        return print_blob(args.get(1).context("--blob takes a public key in base64")?);
    }
    let out = PathBuf::from(args.first().context("usage: ml_dsa_65_vectors <out dir> [--zknox-kat <file>]")?);
    std::fs::create_dir_all(&out).context("creating the output directory")?;
    let kat = match args.get(1).map(String::as_str) {
        Some("--zknox-kat") => Some(zknox_kat(Path::new(args.get(2).context("--zknox-kat takes a file")?))?),
        Some(other) => anyhow::bail!("unknown argument {other}"),
        None => None,
    };

    let mut book = Book::default();
    let (acvp, acvp_recorded) = known::acvp(&mut book)?;
    let (wycheproof, wycheproof_recorded) = known::wycheproof(&mut book)?;
    let generated = generated::generate(&mut book)?;

    let mut summary = json!({ "zknoxKatBlob": kat, "notes": generated.notes });
    for (file, cases, recorded) in [
        ("cases-acvp.json", &acvp, Some(&acvp_recorded)),
        ("cases-wycheproof.json", &wycheproof, Some(&wycheproof_recorded)),
        ("cases-random.json", &generated.random, None),
        ("cases-malformed.json", &generated.malformed, None),
        ("cases-adversarial.json", &generated.adversarial, None),
    ] {
        let written = book.cases_json(cases);
        if let Some(recorded) = recorded {
            summary[file] = recorded_mismatches(&written, recorded);
        }
        write(&out, file, &written)?;
    }
    write(&out, "keys.json", &book.keys_json())?;
    write(&out, "foreign-blob.json", &generated.foreign_blob)?;
    write(&out, "isolated.json", &isolated::cases())?;
    let disagreements: Vec<Value> =
        book.disagreements.iter().map(|(name, v)| json!({ "case": name, "verdicts": format!("{v:?}") })).collect();
    summary["rustDisagreements"] = Value::from(disagreements);
    write(&out, "summary.json", &summary)?;
    println!("{}", serde_json::to_string_pretty(&summary)?);
    Ok(())
}

/// The cases whose expected verdict differs from the one the vectors record.
fn recorded_mismatches(written: &Value, recorded: &[bool]) -> Value {
    let cases = written["cases"].as_array().expect("cases");
    let mismatches: Vec<&Value> = cases
        .iter()
        .zip(recorded)
        .filter(|(c, r)| c["expected"].as_bool() != Some(**r))
        .map(|(c, _)| &c["name"])
        .collect();
    json!({ "cases": cases.len(), "expectedDiffersFromRecorded": mismatches })
}

/// Whether this generator's halves for the known-answer key in the verifier repository's
/// `test/KAT/mldsa65_kat0.json` are byte for byte its `half0` and `half1`.
/// Error cases:
/// - the file cannot be read or parsed, or lacks a 1,952-byte `pk`
/// - either half differs
fn zknox_kat(path: &Path) -> anyhow::Result<Value> {
    let kat: Value = serde_json::from_str(&std::fs::read_to_string(path).context("reading the KAT file")?)?;
    let field = |name: &str| -> anyhow::Result<Vec<u8>> {
        let text = kat[name].as_str().with_context(|| format!("the KAT file's {name}"))?;
        Ok(hex::decode(text.trim_start_matches("0x"))?)
    };
    let pk: [u8; 1952] = field("pk")?.try_into().map_err(|_| anyhow::anyhow!("a 1,952-byte pk"))?;
    let [h0, h1] = blob::halves(&pk);
    anyhow::ensure!(h0 == field("half0")?, "half 0 differs from the verifier repository's");
    anyhow::ensure!(h1 == field("half1")?, "half 1 differs from the verifier repository's");
    let file = path.file_name().map(|name| name.to_string_lossy().into_owned());
    Ok(json!({ "file": file, "halvesEqual": true }))
}

/// Prints the PQ key id of the key `base64` holds and its blob's code hashes, as `PqKeyStore.blobs` names them.
/// Error cases:
/// - `base64` is not a 1,952-byte key in standard base64
fn print_blob(base64: &str) -> anyhow::Result<()> {
    let key = engine_wire::PqPublicKey::from_base64(base64).context("an ML-DSA-65 public key in base64")?;
    let pk: &[u8; 1952] = key.as_bytes().try_into().context("a 1,952-byte key")?;
    let [h0, h1] = blob::halves(pk);
    let out = json!({
        "keyId": format!("0x{}", hex::encode(key.key_id())),
        "codeHash0": format!("0x{}", hex::encode(blob::code_hash(&h0))),
        "codeHash1": format!("0x{}", hex::encode(blob::code_hash(&h1))),
    });
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}

/// Writes `value` as `name` in `out`.
fn write(out: &Path, name: &str, value: &Value) -> anyhow::Result<()> {
    std::fs::write(out.join(name), serde_json::to_vec_pretty(value)?).with_context(|| format!("writing {name}"))
}
