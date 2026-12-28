//! Altered copies of a fixture proof, each one value changed, which SP1's own verifier refuses, written as the parts
//! that differ from the honest proof's, for the contracts' tests to hold the on-chain verifier to the same verdict.
//! Also the griefer's header: an honest header with another main commitment and a proof of work ground again for
//! it, which the header's phase accepts and no valid continuation follows.

use std::borrow::BorrowMut;

use anyhow::{Result, ensure};
use serde_json::{Value, json};
use slop_algebra::AbstractField;
use slop_challenger::GrindingChallenger;
use sp1_recursion_executor::{RECURSIVE_PROOF_NUM_PV_ELTS, RecursionPublicValues};
use sp1_verifier::compressed::SP1CompressedVerifier;

use crate::parts::{Files, Parts, cut};
use crate::proof::{Compressed, Fixture};
use crate::vectors::{EF, F};

type Mutation = (&'static str, &'static str, fn(&mut Compressed));

fn bump(x: &mut F) {
    *x += F::one();
}

fn bump_ext(x: &mut EF) {
    *x += EF::one();
}

/// `p`'s recursion public values changed by `change`, their digest computed again, so the change is the only one.
fn with_public_values(p: &mut Compressed, change: fn(&mut RecursionPublicValues<F>)) {
    let pv: &mut RecursionPublicValues<F> = p.proof.public_values[..RECURSIVE_PROOF_NUM_PV_ELTS].borrow_mut();
    change(pv);
    pv.digest = SP1CompressedVerifier::new().recursion_public_values_digest(pv);
}

/// The opened values of the first chip whose height has a bit set.
fn chip_with_height(p: &mut Compressed) -> &mut sp1_hypercube::ChipOpenedValues<F, EF> {
    p.proof
        .opened_values
        .chips
        .values_mut()
        .find(|c| (0..c.degree.dimension()).any(|i| *c.degree[i] == F::one()))
        .expect("a chip has a height")
}

/// One value changed in each part of the proof, with the signature of the error the on-chain verifier refuses it with,
/// in the first part it changes: the check that value first fails.
const MUTATIONS: &[Mutation] = &[
    ("publicValue", "PublicValuesDigestMismatch()", |p| bump(&mut p.proof.public_values[3])),
    ("vkPath", "InvalidVkey()", |p| bump(&mut p.vk_merkle_proof.path[0][0])),
    ("exitCode", "NonZeroExitCode()", |p| with_public_values(p, |pv| pv.exit_code = F::one())),
    ("vkRoot", "VkRootMismatch()", |p| with_public_values(p, |pv| pv.vk_root[0] += F::one())),
    ("notComplete", "NotComplete()", |p| with_public_values(p, |pv| pv.is_complete = F::zero())),
    ("heightBit", "InvalidHeightBitDecomposition()", |p| {
        let chip = chip_with_height(p);
        let last = chip.degree.dimension() - 1;
        *chip.degree[last] = F::two();
    }),
    ("heightTooLarge", "HeightTooLarge()", |p| *chip_with_height(p).degree[0] = F::one()),
    ("mainCommitment", "Pow()", |p| bump(&mut p.proof.main_commitment[0])),
    ("gkrOutput", "CumulativeSumMismatch()", |p| {
        bump_ext(&mut p.proof.logup_gkr_proof.circuit_output.numerator.guts_mut().as_mut_slice()[3])
    }),
    ("gkrLayer", "SumcheckRoundInconsistency()", |p| {
        bump_ext(&mut p.proof.logup_gkr_proof.round_proofs[5].sumcheck_proof.univariate_polys[2].coefficients[1])
    }),
    ("gkrOpening", "DenominatorEvaluationMismatch()", |p| {
        let chip = p.proof.logup_gkr_proof.logup_evaluations.chip_openings.values_mut().nth(1).expect("chips");
        bump_ext(&mut chip.main_trace_evaluations[0]);
    }),
    ("gkrMultiplicity", "NumeratorEvaluationMismatch()", |p| {
        let chip = p.proof.logup_gkr_proof.logup_evaluations.chip_openings.values_mut().next().expect("chips");
        bump_ext(&mut chip.preprocessed_trace_evaluations.as_mut().expect("a preprocessed chip")[3]);
    }),
    ("zerocheckClaimedSum", "ZerocheckSumMismatch()", |p| bump_ext(&mut p.proof.zerocheck_proof.claimed_sum)),
    ("zerocheckLayer", "SumcheckRoundInconsistency()", |p| {
        bump_ext(&mut p.proof.zerocheck_proof.univariate_polys[4].coefficients[0])
    }),
    ("zerocheckOpening", "InconsistencyWithEval()", |p| {
        let chip = p.proof.opened_values.chips.values_mut().nth(4).expect("chips");
        bump_ext(&mut chip.main.local[7]);
    }),
    ("jaggedRowCount", "InvalidShape()", |p| p.proof.evaluation_proof.row_counts_and_column_counts.rounds[1][0].0 += 1),
    ("jaggedClaimedSum", "SumcheckClaimMismatch()", |p| {
        bump_ext(&mut p.proof.evaluation_proof.sumcheck_proof.claimed_sum)
    }),
    ("jaggedExpectedEval", "JaggedEvalProofVerificationFailed()", |p| {
        bump_ext(&mut p.proof.evaluation_proof.expected_eval)
    }),
    ("jaggedEvalSumcheck", "SumcheckRoundInconsistency()", |p| {
        bump_ext(
            &mut p.proof.evaluation_proof.jagged_eval_proof.partial_sumcheck_proof.univariate_polys[9].coefficients[2],
        )
    }),
    ("batchEvaluation", "StackingError()", |p| {
        bump_ext(&mut p.proof.evaluation_proof.pcs_proof.batch_evaluations.rounds[0][2])
    }),
    ("friCommitment", "SumcheckMismatch()", |p| {
        bump(&mut p.proof.evaluation_proof.pcs_proof.basefold_proof.fri_commitments[0][0])
    }),
    ("finalPoly", "SumcheckFinalPolyMismatch()", |p| {
        bump_ext(&mut p.proof.evaluation_proof.pcs_proof.basefold_proof.final_poly)
    }),
    ("batchWitness", "BatchPow()", |p| {
        bump(&mut p.proof.evaluation_proof.pcs_proof.basefold_proof.batch_grinding_witness)
    }),
    ("powWitness", "Pow()", |p| bump(&mut p.proof.evaluation_proof.pcs_proof.basefold_proof.pow_witness)),
    ("componentRow", "RootMismatch()", |p| {
        let o =
            &mut p.proof.evaluation_proof.pcs_proof.basefold_proof.component_polynomials_query_openings_and_proofs[1];
        bump(&mut o.values.as_mut_slice()[100 * o.proof.width + 3]);
    }),
    ("friRow", "RootMismatch()", |p| {
        bump(
            &mut p.proof.evaluation_proof.pcs_proof.basefold_proof.query_phase_openings_and_proofs[7]
                .values
                .as_mut_slice()[8 * 50 + 1],
        )
    }),
    ("friPath", "RootMismatch()", |p| {
        let o = &mut p.proof.evaluation_proof.pcs_proof.basefold_proof.query_phase_openings_and_proofs[2];
        bump(&mut o.proof.paths.as_mut_slice()[3][5]);
    }),
];

/// Each mutation's name, SP1's verdict, the parts it changes, by name, and the error that refuses it, with the files of
/// those parts: each changed part at `mutations/<mutation>-<part>.bin`.
/// Error cases:
/// - SP1 accepts a mutation, or a mutation changes no part
/// - a mutated proof cannot be cut into parts
pub fn files(f: &Fixture, honest: &Parts, layers: usize, per_query: usize) -> Result<(Value, Files)> {
    let honest = honest.named();
    let (mut list, mut files) = (Vec::new(), Vec::new());
    for (name, refused_by, mutate) in MUTATIONS {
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
        list.push(json!({"name": name, "sp1Accepts": accepted, "parts": changed, "refusedBy": refused_by}));
    }
    Ok((Value::Array(list), files))
}

/// The griefer's header: the honest header with the main commitment changed and the GKR proof of work ground again
/// for it, so the header's phase accepts it. SP1 refuses the proof it begins.
/// Error cases:
/// - SP1 accepts the griefer's proof
/// - the proof cannot be cut into parts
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
