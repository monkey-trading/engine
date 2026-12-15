//! The published vectors the crate's known-answer test already holds (`tests/ml-dsa/`): NIST ACVP's
//! ML-DSA-65 external pure sigVer group and Wycheproof's ML-DSA-65 verify vectors, as cases.

use anyhow::Context;
use serde::Deserialize;

use crate::book::{Book, Case};

const ACVP: &str = include_str!("../../tests/ml-dsa/acvp-ml-dsa-65-sigver-pure.json");
const WYCHEPROOF: &str = include_str!("../../tests/ml-dsa/wycheproof-mldsa_65_verify_test.json");

#[derive(Deserialize)]
struct Acvp {
    #[serde(rename = "testGroups")]
    groups: Vec<AcvpGroup>,
}

#[derive(Deserialize)]
struct AcvpGroup {
    tests: Vec<AcvpTest>,
}

#[derive(Deserialize)]
struct AcvpTest {
    #[serde(rename = "tcId")]
    id: u32,
    pk: String,
    message: String,
    context: String,
    signature: String,
    #[serde(rename = "testPassed")]
    passed: bool,
    reason: String,
}

#[derive(Deserialize)]
struct Wycheproof {
    #[serde(rename = "testGroups")]
    groups: Vec<WycheproofGroup>,
}

#[derive(Deserialize)]
struct WycheproofGroup {
    #[serde(rename = "publicKey")]
    public_key: String,
    tests: Vec<WycheproofTest>,
}

#[derive(Deserialize)]
struct WycheproofTest {
    #[serde(rename = "tcId")]
    id: u32,
    comment: String,
    msg: String,
    #[serde(default)]
    ctx: String,
    sig: String,
    result: String,
}

/// The ACVP cases, each named with NIST's verdict and reason, and the verdicts NIST records.
/// Error cases:
/// - the vectors do not parse
pub fn acvp(book: &mut Book) -> anyhow::Result<(Vec<Case>, Vec<bool>)> {
    let vectors: Acvp = serde_json::from_str(ACVP).context("parsing the ACVP vectors")?;
    let tests = vectors.groups.iter().flat_map(|g| &g.tests);
    let mut recorded = Vec::new();
    let cases = tests
        .map(|t| {
            recorded.push(t.passed);
            Ok(Case {
                name: format!("ACVP {} ({}: {})", t.id, if t.passed { "valid" } else { "invalid" }, t.reason),
                key: book.key(&hex::decode(&t.pk)?),
                message: hex::decode(&t.message)?,
                context: hex::decode(&t.context)?,
                signature: hex::decode(&t.signature)?,
            })
        })
        .collect::<anyhow::Result<_>>()?;
    Ok((cases, recorded))
}

/// The Wycheproof cases, each named with its verdict and comment, and the verdicts Wycheproof records.
/// Error cases:
/// - the vectors do not parse, or a result is neither valid nor invalid
pub fn wycheproof(book: &mut Book) -> anyhow::Result<(Vec<Case>, Vec<bool>)> {
    let vectors: Wycheproof = serde_json::from_str(WYCHEPROOF).context("parsing the Wycheproof vectors")?;
    let mut recorded = Vec::new();
    let mut cases = Vec::new();
    for group in &vectors.groups {
        let key = book.key(&hex::decode(&group.public_key)?);
        for t in &group.tests {
            let valid = match t.result.as_str() {
                "valid" => true,
                "invalid" => false,
                other => anyhow::bail!("Wycheproof {}: result {other}", t.id),
            };
            recorded.push(valid);
            cases.push(Case {
                name: format!("Wycheproof {} ({}: {})", t.id, t.result, t.comment),
                key,
                message: hex::decode(&t.msg)?,
                context: hex::decode(&t.ctx)?,
                signature: hex::decode(&t.sig)?,
            });
        }
    }
    Ok((cases, recorded))
}
