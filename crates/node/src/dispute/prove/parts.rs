//! This module reads a step's SP1 proof as a verification session feeds it to `Sp1StepVerifier`. A proof is the
//! statement that it commits, and the proof cut into the parts that the verifier's transactions carry.
//!
//! `engine-guest parts` cuts a compressed proof and writes the parts into a directory. The directory has the layout of
//! the verifier's fixture proof (`contracts/test/fixtures/sp1/proof/`). Its `meta.json` holds the statement, the
//! number of GKR parts and each query group's positions. Each part is a file of bytes:
//!
//! - `header.bin`, the header with the GKR proof's start;
//! - `gkr-<i>.bin`, each part of the GKR proof's layers;
//! - `zerocheck.bin`, `jagged.bin` and `basefold.bin`, the zerocheck, the jagged commitment and the dense commitment;
//! - `queries-<g>.bin`, the openings of each group of queries.
//!
//! The verifier checks every byte of every part, so a part read here needs no check beyond its size. The sizes are
//! limited so that a damaged directory cannot make a side read without limit.

use std::path::Path;

use alloy::primitives::Bytes;
use anyhow::{Context, ensure};
use serde::Deserialize;

/// The most parts of either kind that a proof has, 256. The fixture proof has 3 GKR parts and 62 query groups, and a
/// proof of a larger trace has a few more GKR layers.
const MAX_PARTS: usize = 256;
/// The most bytes one part holds. The fixture's largest part is under 20 KiB, and the widest proof the jagged
/// reduction allows has about six times its columns.
const MAX_PART_BYTES: u64 = 1 << 20;
/// The most query positions that a group names, 256. The verifier checks fewer than 256 queries in all.
const MAX_POSITIONS: usize = 256;

/// A step's proof, cut into the parts the verifier's transactions carry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Proof {
    /// The statement the proof commits, `abi.encode(StepStatement)`.
    pub statement: Vec<u8>,
    /// The transcript's parts in the order a run passes them: the header, the GKR parts, the zerocheck, the jagged
    /// commitment and the dense commitment.
    pub transcript: Vec<Vec<u8>>,
    /// Each group of queries: the positions of its queries, and the openings that check them.
    pub queries: Vec<(Vec<u64>, Vec<u8>)>,
}

/// The fields of `meta.json` that a proof reads. The fixture's `meta.json` also holds the program and SP1's
/// checkpoints.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meta {
    statement: Bytes,
    gkr_parts: usize,
    query_positions: Vec<Vec<u64>>,
}

impl Proof {
    /// Reads the proof whose parts `engine-guest parts` wrote into `dir`.
    /// Error cases:
    /// - `meta.json` or a part cannot be read, or `meta.json` does not decode
    /// - there are no GKR parts or no query groups, or more parts, positions or bytes than the limits
    pub(crate) fn read(dir: &Path) -> anyhow::Result<Self> {
        let meta = read(&dir.join("meta.json"))?;
        let meta: Meta =
            serde_json::from_slice(&meta).with_context(|| format!("decoding {}/meta.json", dir.display()))?;
        let (gkr, groups) = (meta.gkr_parts, meta.query_positions.len());
        ensure!((1..=MAX_PARTS).contains(&gkr), "{gkr} GKR parts, outside 1 to {MAX_PARTS}");
        ensure!((1..=MAX_PARTS).contains(&groups), "{groups} query groups, outside 1 to {MAX_PARTS}");
        ensure!(
            meta.query_positions.iter().all(|positions| (1..=MAX_POSITIONS).contains(&positions.len())),
            "a query group names no position, or more than {MAX_POSITIONS}"
        );
        let mut names = vec!["header".to_owned()];
        names.extend((0..gkr).map(|i| format!("gkr-{i}")));
        names.extend(["zerocheck", "jagged", "basefold"].map(str::to_owned));
        let transcript = names.iter().map(|name| read(&dir.join(format!("{name}.bin")))).collect::<Result<_, _>>()?;
        let queries = meta
            .query_positions
            .into_iter()
            .enumerate()
            .map(|(g, positions)| Ok((positions, read(&dir.join(format!("queries-{g}.bin")))?)))
            .collect::<anyhow::Result<_>>()?;
        Ok(Self { statement: meta.statement.to_vec(), transcript, queries })
    }
}

/// Returns the bytes of the file at `path`, which holds at most `MAX_PART_BYTES`.
/// Error cases:
/// - the file cannot be read, or is larger
fn read(path: &Path) -> anyhow::Result<Vec<u8>> {
    let size = std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?.len();
    ensure!(size <= MAX_PART_BYTES, "{} holds {size} bytes, more than {MAX_PART_BYTES}", path.display());
    std::fs::read(path).with_context(|| format!("reading {}", path.display()))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;

    use super::*;

    /// Returns the directory of the verifier's fixture proof, as `contracts/sp1-vectors` cut it.
    pub(crate) fn fixture_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../contracts/test/fixtures/sp1/proof")
    }

    /// The fixture proof reads as the verifier's tests read it: seven transcript parts, then its query groups, two
    /// queries each, every position once.
    #[test]
    fn the_fixture_proof_reads_in_the_verifiers_layout() {
        let proof = Proof::read(&fixture_dir()).unwrap();
        assert_eq!(proof.statement.len(), 576, "a statement's eighteen words");
        assert_eq!(
            proof.transcript.len(),
            7,
            "the header, three GKR parts, the zerocheck, the jagged and basefold parts"
        );
        assert_eq!(proof.transcript[0], std::fs::read(fixture_dir().join("header.bin")).unwrap());
        assert_eq!(proof.queries.len(), 62);
        let mut positions: Vec<u64> = proof.queries.iter().flat_map(|(positions, _)| positions.clone()).collect();
        positions.sort_unstable();
        assert_eq!(positions, (0..124).collect::<Vec<_>>(), "each query once");
        assert_eq!(proof.queries[61].1, std::fs::read(fixture_dir().join("queries-61.bin")).unwrap());
    }

    /// A directory with a part missing, a part past the size limit or a meta naming no GKR part is rejected.
    #[test]
    fn a_damaged_proof_directory_is_rejected() {
        let dir = crate::test_support::scratch_dir("proof-parts");
        let copy = |skip: &str| {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            for entry in std::fs::read_dir(fixture_dir()).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_file() && entry.file_name() != skip {
                    std::fs::copy(entry.path(), dir.join(entry.file_name())).unwrap();
                }
            }
        };
        copy("");
        Proof::read(&dir).unwrap();
        copy("jagged.bin");
        assert!(format!("{:#}", Proof::read(&dir).unwrap_err()).contains("jagged.bin"));
        copy("");
        std::fs::write(dir.join("queries-3.bin"), vec![0; MAX_PART_BYTES as usize + 1]).unwrap();
        assert!(format!("{:#}", Proof::read(&dir).unwrap_err()).contains("more than"));
        copy("");
        let meta =
            std::fs::read_to_string(dir.join("meta.json")).unwrap().replace("\"gkrParts\": 3", "\"gkrParts\": 0");
        std::fs::write(dir.join("meta.json"), meta).unwrap();
        assert!(format!("{:#}", Proof::read(&dir).unwrap_err()).contains("0 GKR parts"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
