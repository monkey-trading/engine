//! Altered copies of a fixture proof, each one value changed, which SP1's own verifier refuses, written as the parts
//! that differ from the honest proof's, for the contracts' tests to hold the on-chain verifier to the same verdict.
//! Also the griefer's header: an honest header with another main commitment and a proof of work ground again for
//! it, which the header's phase accepts and no valid continuation follows.

use anyhow::{ensure, Result};
use serde_json::{json, Value};
use slop_algebra::AbstractField;
use slop_challenger::GrindingChallenger;

use crate::parts::{cut, Files, Parts};
use crate::proof::{Compressed, Fixture};
use crate::vectors::{EF, F};

type Mutation = (&'static str, fn(&mut Compressed));

fn bump(x: &mut F) {
    *x += F::one();
}

fn bump_ext(x: &mut EF) {
    *x += EF::one();
}

/// One value changed in each part of the proof.
const MUTATIONS: &[Mutation] = &[
    ("publicValue", |p| bump(&mut p.proof.public_values[3])),
    ("vkPath", |p| bump(&mut p.vk_merkle_proof.path[0][0])),
    ("mainCommitment", |p| bump(&mut p.proof.main_commitment[0])),
    ("gkrOutput", |p| bump_ext(&mut p.proof.logup_gkr_proof.circuit_output.numerator.guts_mut().as_mut_slice()[3])),
    ("gkrLayer", |p| {
        bump_ext(&mut p.proof.logup_gkr_proof.round_proofs[5].sumcheck_proof.univariate_polys[2].coefficients[1])
    }),
    ("gkrOpening", |p| {
        let chip = p.proof.logup_gkr_proof.logup_evaluations.chip_openings.values_mut().nth(1).expect("chips");
        bump_ext(&mut chip.main_trace_evaluations[0]);
    }),
    ("zerocheckLayer", |p| bump_ext(&mut p.proof.zerocheck_proof.univariate_polys[4].coefficients[0])),
    ("zerocheckOpening", |p| {
        let chip = p.proof.opened_values.chips.values_mut().nth(4).expect("chips");
        bump_ext(&mut chip.main.local[7]);
    }),
    ("jaggedRowCount", |p| p.proof.evaluation_proof.row_counts_and_column_counts.rounds[1][0].0 += 1),
    ("jaggedExpectedEval", |p| bump_ext(&mut p.proof.evaluation_proof.expected_eval)),
    ("jaggedEvalSumcheck", |p| {
        bump_ext(
            &mut p.proof.evaluation_proof.jagged_eval_proof.partial_sumcheck_proof.univariate_polys[9].coefficients[2],
        )
    }),
    ("batchEvaluation", |p| bump_ext(&mut p.proof.evaluation_proof.pcs_proof.batch_evaluations.rounds[0][2])),
    ("friCommitment", |p| bump(&mut p.proof.evaluation_proof.pcs_proof.basefold_proof.fri_commitments[0][0])),
    ("finalPoly", |p| bump_ext(&mut p.proof.evaluation_proof.pcs_proof.basefold_proof.final_poly)),
    ("powWitness", |p| bump(&mut p.proof.evaluation_proof.pcs_proof.basefold_proof.pow_witness)),
    ("componentRow", |p| {
        let o =
            &mut p.proof.evaluation_proof.pcs_proof.basefold_proof.component_polynomials_query_openings_and_proofs[1];
        bump(&mut o.values.as_mut_slice()[100 * o.proof.width + 3]);
    }),
    ("friRow", |p| {
        bump(
            &mut p.proof.evaluation_proof.pcs_proof.basefold_proof.query_phase_openings_and_proofs[7]
                .values
                .as_mut_slice()[8 * 50 + 1],
        )
    }),
    ("friPath", |p| {
        let o = &mut p.proof.evaluation_proof.pcs_proof.basefold_proof.query_phase_openings_and_proofs[2];
        bump(&mut o.proof.paths.as_mut_slice()[3][5]);
    }),
];

/// Each mutation's name, SP1's verdict and the parts it changes, by name, with the files of those parts: each changed
/// part at `mutations/<mutation>-<part>.bin`.
pub fn files(f: &Fixture, honest: &Parts, layers: usize, per_query: usize) -> Result<(Value, Files)> {
    let honest = honest.named();
    let (mut list, mut files) = (Vec::new(), Vec::new());
    for (name, mutate) in MUTATIONS {
        let mut p = f.proof.clone();
        mutate(&mut p);
        let accepted = Fixture::sp1_accepts(&p, &f.statement, &f.vkey_hash);
        ensure!(!accepted, "SP1 refuses the {name} mutation");
        let mut changed = Vec::new();
        for ((part, bytes), (_, honest)) in cut(&p, layers, per_query)?.named().into_iter().zip(&honest) {
            if bytes != *honest {
                files.push((format!("mutations/{name}-{part}.bin"), bytes));
                changed.push(part);
            }
        }
        ensure!(!changed.is_empty(), "the {name} mutation changes a part");
        list.push(json!({"name": name, "sp1Accepts": accepted, "parts": changed}));
    }
    Ok((Value::Array(list), files))
}

/// The griefer's header: the honest header with the main commitment changed and the GKR proof of work ground again
/// for it, so the header's phase accepts it. SP1 refuses the proof it begins.
pub fn griefing_header(f: &Fixture, layers: usize, per_query: usize) -> Result<Vec<u8>> {
    let mut p = f.proof.clone();
    p.proof.main_commitment[0] += F::one();
    // The least witness that passes, found in order, so the fixture is the same every time it is written.
    let c = crate::trace::challenger_before_gkr(&p);
    p.proof.logup_gkr_proof.witness = (0u32..)
        .map(F::from_canonical_u32)
        .find(|w| c.clone().check_witness(sp1_hypercube::GKR_GRINDING_BITS, *w))
        .expect("a witness passes");
    ensure!(!Fixture::sp1_accepts(&p, &f.statement, &f.vkey_hash), "SP1 refuses the griefer's proof");
    Ok(cut(&p, layers, per_query)?.header)
}
