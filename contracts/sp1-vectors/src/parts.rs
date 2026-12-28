//! A compressed proof cut into the parts the on-chain verifier reads, each in the layout its Solidity reader names:
//! the header with the GKR proof's start, the GKR layers in groups (the last group with the trace's claim), the
//! zerocheck, the jagged commitment, the dense commitment, and the queries in groups. The cut changes nothing in the
//! proof: every value SP1's verifier reads is written, lengths included, so the contracts check every shape SP1 does.

use anyhow::Result;
use slop_merkle_tree::MerkleTreeOpeningAndProof;
use sp1_hypercube::{LogUpEvaluations, ShardOpenedValues};
use sp1_primitives::SP1GlobalContext;

use crate::proof::Compressed;
use crate::vectors::F;
use crate::writer::Writer;

/// Files by their path under the proof's directory, with their bytes.
pub type Files = Vec<(String, Vec<u8>)>;

/// The parts, as bytes.
pub struct Parts {
    pub header: Vec<u8>,
    pub gkr: Vec<Vec<u8>>,
    pub zerocheck: Vec<u8>,
    pub jagged: Vec<u8>,
    pub basefold: Vec<u8>,
    /// Each group's query positions and openings.
    pub queries: Vec<(Vec<usize>, Vec<u8>)>,
}

/// The header as `Header.check` reads it: the compress key, its tree path, the public values, the main commitment
/// and each chip's name and height bits.
/// Error cases:
/// - a count does not fit its width
fn header(w: &mut Writer, p: &Compressed) -> Result<()> {
    let vk = &p.vk;
    w.digest(vk.preprocessed_commit);
    w.bases(&vk.pc_start);
    w.bases(&vk.initial_global_cumulative_sum.0.x.0);
    w.bases(&vk.initial_global_cumulative_sum.0.y.0);
    w.base(vk.untrusted_config.enable_untrusted_programs);
    w.u32(p.vk_merkle_proof.index)?;
    w.u16(p.vk_merkle_proof.path.len())?;
    w.digests(&p.vk_merkle_proof.path);
    let s = &p.proof;
    w.u16(s.public_values.len())?;
    w.bases(&s.public_values);
    w.digest(s.main_commitment);
    w.u16(s.opened_values.chips.len())?;
    for (name, chip) in &s.opened_values.chips {
        name_bytes(w, name)?;
        w.u16(chip.degree.dimension())?;
        w.bases(&chip.degree.to_vec());
    }
    let g = &s.logup_gkr_proof;
    w.base(g.witness);
    w.counted_exts(g.circuit_output.numerator.guts().as_slice(), 4)?;
    w.counted_exts(g.circuit_output.denominator.guts().as_slice(), 4)?;
    w.u16(g.round_proofs.len())
}

/// A chip's name: its length in one byte, then its bytes.
/// Error cases:
/// - the name is 256 bytes or more
fn name_bytes(w: &mut Writer, name: &str) -> Result<()> {
    w.u8(name.len())?;
    w.bytes.extend_from_slice(name.as_bytes());
    Ok(())
}

/// The GKR proof's trace evaluations, as `Openings.read` reads them in the GKR layout.
/// Error cases:
/// - a chip's name or a count does not fit its width
fn gkr_openings(w: &mut Writer, e: &LogUpEvaluations<crate::vectors::EF>) -> Result<()> {
    for (name, chip) in &e.chip_openings {
        name_bytes(w, name)?;
        match &chip.preprocessed_trace_evaluations {
            Some(p) => {
                w.u8(1)?;
                w.mle_eval(p, 4)?;
            }
            None => w.u8(0)?,
        }
        w.mle_eval(&chip.main_trace_evaluations, 4)?;
    }
    Ok(())
}

/// The zerocheck's opened values, as `Openings.read` reads them in the zerocheck layout.
/// Error cases:
/// - a count does not fit its width
fn opened_values(w: &mut Writer, o: &ShardOpenedValues<F, crate::vectors::EF>) -> Result<()> {
    for chip in o.chips.values() {
        w.counted_exts(&chip.preprocessed.local, 4)?;
        w.counted_exts(&chip.main.local, 4)?;
    }
    Ok(())
}

/// A tree's root, log height, width, and counts of opened rows and of paths, as `Basefold` reads them.
/// Error cases:
/// - a count does not fit four bytes
fn tree_header(w: &mut Writer, o: &MerkleTreeOpeningAndProof<SP1GlobalContext>) -> Result<()> {
    w.digest(o.proof.merkle_root);
    w.u32(o.proof.log_tensor_height)?;
    w.u32(o.proof.width)?;
    w.u32(o.values.sizes()[0])?;
    w.u32(o.proof.paths.sizes()[0])
}

/// Query `q`'s row of the tree `o` opens, its width in `counted` bytes, then its path.
/// Error cases:
/// - the row's width or the path's length does not fit its width
fn query_row(w: &mut Writer, o: &MerkleTreeOpeningAndProof<SP1GlobalContext>, q: usize, counted: usize) -> Result<()> {
    let row = o.values.get(q).expect("a row per query").as_slice();
    w.count(row.len(), counted)?;
    w.bases(row);
    let path = o.proof.paths.get(q).expect("a path per query").as_slice();
    w.u16(path.len())?;
    w.digests(path);
    Ok(())
}

/// Cuts `p` into parts: `layers` GKR layers a part and `per_query` queries a part.
/// Error cases:
/// - a count does not fit its width
pub fn cut(p: &Compressed, layers: usize, per_query: usize) -> Result<Parts> {
    let s = &p.proof;
    let mut w = Writer::default();
    header(&mut w, p)?;
    let header = std::mem::take(&mut w.bytes);

    let g = &s.logup_gkr_proof;
    let mut gkr = Vec::new();
    for (k, group) in g.round_proofs.chunks(layers).enumerate() {
        w.u8(group.len())?;
        for round in group {
            w.ext(round.numerator_0);
            w.ext(round.numerator_1);
            w.ext(round.denominator_0);
            w.ext(round.denominator_1);
            w.sumcheck(&round.sumcheck_proof)?;
        }
        if (k + 1) * layers >= g.round_proofs.len() {
            w.counted_exts(&g.logup_evaluations.point.to_vec(), 2)?;
            gkr_openings(&mut w, &g.logup_evaluations)?;
        }
        gkr.push(std::mem::take(&mut w.bytes));
    }

    w.u16(s.public_values.len())?;
    w.bases(&s.public_values);
    gkr_openings(&mut w, &g.logup_evaluations)?;
    w.sumcheck(&s.zerocheck_proof)?;
    opened_values(&mut w, &s.opened_values)?;
    let zerocheck = std::mem::take(&mut w.bytes);

    let e = &s.evaluation_proof;
    opened_values(&mut w, &s.opened_values)?;
    w.u16(e.row_counts_and_column_counts.len())?;
    for round in e.row_counts_and_column_counts.iter() {
        w.u16(round.len())?;
        for (rows, columns) in round {
            w.u32(*rows)?;
            w.u32(*columns)?;
        }
    }
    w.u16(e.merkle_tree_commitments.len())?;
    for c in e.merkle_tree_commitments.iter() {
        w.digest(*c);
    }
    w.ext(e.expected_eval);
    w.u32(e.max_log_row_count)?;
    w.u32(e.log_m)?;
    w.sumcheck(&e.sumcheck_proof)?;
    w.sumcheck(&e.jagged_eval_proof.partial_sumcheck_proof)?;
    let jagged = std::mem::take(&mut w.bytes);

    let b = &e.pcs_proof.basefold_proof;
    w.u16(e.pcs_proof.batch_evaluations.len())?;
    for round in e.pcs_proof.batch_evaluations.iter() {
        w.mle_eval(round, 4)?;
    }
    w.base(b.batch_grinding_witness);
    w.u16(b.univariate_messages.len())?;
    for m in &b.univariate_messages {
        w.exts(m);
    }
    w.u16(b.fri_commitments.len())?;
    w.digests(&b.fri_commitments);
    w.ext(b.final_poly);
    w.base(b.pow_witness);
    w.u16(b.component_polynomials_query_openings_and_proofs.len())?;
    w.u16(b.query_phase_openings_and_proofs.len())?;
    for o in b.component_polynomials_query_openings_and_proofs.iter().chain(&b.query_phase_openings_and_proofs) {
        tree_header(&mut w, o)?;
    }
    let basefold = std::mem::take(&mut w.bytes);

    let queries_total = b.component_polynomials_query_openings_and_proofs[0].values.sizes()[0];
    let mut queries = Vec::new();
    let positions: Vec<usize> = (0..queries_total).collect();
    for group in positions.chunks(per_query) {
        for &q in group {
            for o in &b.component_polynomials_query_openings_and_proofs {
                query_row(&mut w, o, q, 4)?;
            }
            for o in &b.query_phase_openings_and_proofs {
                query_row(&mut w, o, q, 2)?;
            }
        }
        queries.push((group.to_vec(), std::mem::take(&mut w.bytes)));
    }
    Ok(Parts { header, gkr, zerocheck, jagged, basefold, queries })
}

impl Parts {
    /// Each part by the name of its file: `header`, `gkr-<i>`, `zerocheck`, `jagged`, `basefold`, `queries-<g>`.
    pub fn named(&self) -> Files {
        let mut out = vec![("header".to_string(), self.header.clone())];
        for (i, g) in self.gkr.iter().enumerate() {
            out.push((format!("gkr-{i}"), g.clone()));
        }
        out.push(("zerocheck".into(), self.zerocheck.clone()));
        out.push(("jagged".into(), self.jagged.clone()));
        out.push(("basefold".into(), self.basefold.clone()));
        for (g, (_, q)) in self.queries.iter().enumerate() {
            out.push((format!("queries-{g}"), q.clone()));
        }
        out
    }
}

/// What the contracts' tests read beside the parts' files: the statement and the program, how many parts of each
/// kind there are, each query group's positions, and SP1's challenger after each phase.
pub fn meta(
    f: &crate::proof::Fixture,
    program: &str,
    parts: &Parts,
    checkpoints: &crate::trace::Checkpoints,
) -> serde_json::Value {
    serde_json::json!({
        "statement": format!("0x{}", hex::encode(&f.statement)),
        "program": program.trim(),
        "gkrParts": parts.gkr.len(),
        "queryPositions": parts.queries.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>(),
        "checkpoints": {
            "gkr": checkpoints.gkr,
            "zerocheck": checkpoints.zerocheck,
            "basefold": checkpoints.basefold,
        },
    })
}
