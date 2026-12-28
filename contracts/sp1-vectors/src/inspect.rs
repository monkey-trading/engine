//! `inspect <fixture dir>`: SP1's verdict on a fixture proof and the sizes of its parts.

use std::fmt::Write;
use std::path::Path;

use anyhow::Result;

use crate::proof::Fixture;

/// SP1's verdict on the fixture proof in `dir`, and the size of each part the contracts read.
/// Error cases:
/// - the fixture cannot be read or cut into parts
pub fn run(dir: &Path) -> Result<String> {
    let f = Fixture::read(dir)?;
    let mut out = String::new();
    let _ = writeln!(out, "sp1 accepts: {}", Fixture::sp1_accepts(&f.proof, &f.statement, &f.vkey_hash));
    let p = &f.proof.proof;
    let _ = writeln!(out, "public values {} statement {} bytes", p.public_values.len(), f.statement.len());
    let _ = writeln!(out, "vk path {} index {}", f.proof.vk_merkle_proof.path.len(), f.proof.vk_merkle_proof.index);
    for (name, chip) in p.opened_values.chips.iter() {
        let height: usize = chip
            .degree
            .iter()
            .fold(0usize, |acc, x| 2 * acc + slop_algebra::PrimeField32::as_canonical_u32(x) as usize);
        let _ = writeln!(
            out,
            "chip {name}: height {height} main {} preprocessed {}",
            chip.main.local.len(),
            chip.preprocessed.local.len()
        );
    }
    let g = &p.logup_gkr_proof;
    let _ = writeln!(
        out,
        "gkr output {} rounds {} sumcheck polys {:?}",
        g.circuit_output.numerator.guts().as_slice().len(),
        g.round_proofs.len(),
        g.round_proofs.iter().map(|r| r.sumcheck_proof.univariate_polys.len()).collect::<Vec<_>>()
    );
    let _ = writeln!(out, "zerocheck polys {}", p.zerocheck_proof.univariate_polys.len());
    let e = &p.evaluation_proof;
    let _ = writeln!(
        out,
        "jagged rounds {:?} log_m {} sumcheck {} eval sumcheck {}",
        e.row_counts_and_column_counts.iter().map(|r| r.len()).collect::<Vec<_>>(),
        e.log_m,
        e.sumcheck_proof.univariate_polys.len(),
        e.jagged_eval_proof.partial_sumcheck_proof.univariate_polys.len()
    );
    let columns: usize = e.row_counts_and_column_counts.iter().flat_map(|r| r.iter().map(|(_, c)| *c)).sum::<usize>();
    let _ = writeln!(out, "jagged columns {columns}");
    let b = &e.pcs_proof.basefold_proof;
    let _ = writeln!(
        out,
        "batch evaluations {:?} fri rounds {} component widths {:?} query rows {:?}",
        e.pcs_proof.batch_evaluations.iter().map(|r| r.num_evaluations()).collect::<Vec<_>>(),
        b.fri_commitments.len(),
        b.component_polynomials_query_openings_and_proofs.iter().map(|o| o.values.sizes().to_vec()).collect::<Vec<_>>(),
        b.query_phase_openings_and_proofs.iter().map(|o| o.values.sizes().to_vec()).collect::<Vec<_>>()
    );
    Ok(out)
}
