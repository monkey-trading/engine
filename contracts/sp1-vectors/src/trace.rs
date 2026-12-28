//! SP1's shard verification run piece by piece with SP1's own code, in `ShardVerifier::verify_shard`'s order, with
//! the challenger recorded where the contracts' phases meet: after the GKR proof, after the zerocheck and after the
//! dense commitment's check. The contracts' tests hold each phase's packed challenger to these.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, anyhow, ensure};
use slop_algebra::AbstractField;
use slop_basefold::FriConfig;
use slop_challenger::{CanObserve, VariableLengthChallenger};
use slop_commit::Rounds;
use slop_multilinear::{Evaluations, MleEval};
use sp1_hypercube::{LogUpGkrVerifier, MachineVerifyingKey, SP1SC, ShardVerifier, air::MachineAir};
use sp1_primitives::{SP1Field, SP1GlobalContext, fri_params::recursion_fri_config};
use sp1_verifier::compressed::{RECURSION_LOG_STACKING_HEIGHT, RECURSION_MAX_LOG_ROW_COUNT};

use crate::proof::Compressed;
use crate::shape::{CompressAir, machine};
use crate::vectors::digest;

type Verifier = ShardVerifier<SP1GlobalContext, SP1SC<SP1GlobalContext, CompressAir>>;
pub type Challenger = <SP1GlobalContext as slop_challenger::IopCtx>::Challenger;

/// The challenger packed as `Challenger.pack` packs it, each word as hex.
/// Error cases:
/// - the challenger buffers eight inputs or more, or more than eight outputs
pub fn packed(c: &Challenger) -> Result<[String; 4]> {
    let lanes =
        |xs: &[SP1Field]| -> [SP1Field; 8] { std::array::from_fn(|i| xs.get(i).copied().unwrap_or(SP1Field::zero())) };
    ensure!(c.input_buffer.len() < 8 && c.output_buffer.len() <= 8, "a challenger buffers fewer than eight inputs");
    let input = digest(lanes(&c.input_buffer));
    let lengths = c.input_buffer.len() | (c.output_buffer.len() << 4);
    Ok([
        digest(lanes(&c.sponge_state[..8])),
        digest(lanes(&c.sponge_state[8..])),
        format!("0x{lengths:02x}{}", &input[4..]),
        digest(lanes(&c.output_buffer)),
    ])
}

/// The challenger after each phase.
pub struct Checkpoints {
    pub gkr: [String; 4],
    pub zerocheck: [String; 4],
    pub basefold: [String; 4],
}

fn verifier() -> Verifier {
    let fri: FriConfig<SP1Field> = recursion_fri_config();
    ShardVerifier::from_basefold_parameters(fri, RECURSION_LOG_STACKING_HEIGHT, RECURSION_MAX_LOG_ROW_COUNT, machine())
}

/// The challenger as `verify_compressed` leaves it before the GKR proof: the compress key observed, then
/// `verify_shard`'s public values, main commitment, chip count and each chip's height and name.
pub fn challenger_before_gkr(p: &Compressed) -> Challenger {
    let proof = &p.proof;
    let mut c = verifier().challenger();
    p.vk.observe_into(&mut c);
    VariableLengthChallenger::<SP1Field, [SP1Field; 8]>::observe_constant_length_extension_slice::<SP1Field>(
        &mut c,
        &proof.public_values,
    );
    c.observe(proof.main_commitment);
    c.observe(SP1Field::from_canonical_usize(proof.opened_values.chips.len()));
    for (name, chip) in &proof.opened_values.chips {
        let height = chip.degree.iter().fold(SP1Field::zero(), |acc, &x| x + SP1Field::two() * acc);
        c.observe(height);
        c.observe(SP1Field::from_canonical_usize(name.len()));
        for b in name.as_bytes() {
            c.observe(SP1Field::from_canonical_u8(*b));
        }
    }
    c
}

/// The GKR proof and the zerocheck verified by SP1's own code, returning the challenger after them, which the jagged
/// reduction starts from, and the challenger packed after each.
/// Error cases:
/// - SP1's GKR or zerocheck verifier refuses the proof
/// - a chip of the proof is not the machine's
fn through_zerocheck(p: &Compressed, v: &Verifier) -> Result<(Challenger, [String; 4], [String; 4])> {
    let proof = &p.proof;
    let mut c = challenger_before_gkr(p);
    let degrees: BTreeMap<_, _> =
        proof.opened_values.chips.iter().map(|(name, chip)| (name.clone(), chip.degree.clone())).collect();
    let shard_chips: BTreeSet<_> =
        v.machine().chips().iter().filter(|chip| degrees.contains_key(chip.name())).cloned().collect();
    ensure!(shard_chips.len() == proof.opened_values.chips.len(), "every chip is the machine's");
    LogUpGkrVerifier::<SP1GlobalContext, SP1SC<SP1GlobalContext, CompressAir>>::verify_logup_gkr(
        &shard_chips,
        &degrees,
        RECURSION_MAX_LOG_ROW_COUNT,
        &proof.logup_gkr_proof,
        &proof.public_values,
        &mut c,
    )
    .map_err(|e| anyhow!("GKR: {e}"))?;
    let gkr = packed(&c)?;
    v.verify_zerocheck(
        &shard_chips,
        &proof.opened_values,
        &proof.logup_gkr_proof.logup_evaluations,
        proof,
        &proof.public_values,
        &mut c,
    )
    .map_err(|e| anyhow!("zerocheck: {e}"))?;
    let zerocheck = packed(&c)?;
    Ok((c, gkr, zerocheck))
}

/// The challenger as SP1's jagged reduction finds it: after the GKR proof and the zerocheck.
/// Error cases:
/// - SP1's GKR or zerocheck verifier refuses the proof
/// - a chip of the proof is not the machine's
pub fn challenger_before_jagged(p: &Compressed) -> Result<Challenger> {
    Ok(through_zerocheck(p, &verifier())?.0)
}

/// Runs the shard verification of `p` piece by piece, failing where SP1 fails.
/// Error cases:
/// - SP1's GKR, zerocheck or jagged verifier refuses the proof
/// - a chip of the proof is not the machine's
pub fn run(p: &Compressed) -> Result<Checkpoints> {
    let v = verifier();
    let vk: &MachineVerifyingKey<SP1GlobalContext> = &p.vk;
    let proof = &p.proof;
    let (mut c, gkr, zerocheck) = through_zerocheck(p, &v)?;
    let preprocessed: Vec<MleEval<_>> = proof
        .opened_values
        .chips
        .values()
        .filter(|o| !o.preprocessed.local.is_empty())
        .map(|o| o.preprocessed.local.iter().copied().collect())
        .collect();
    let main: Vec<MleEval<_>> =
        proof.opened_values.chips.values().map(|o| o.main.local.iter().copied().collect()).collect();
    let rounds =
        Rounds { rounds: vec![preprocessed.into_iter().collect::<Evaluations<_>>(), main.into_iter().collect()] };
    let flattened: Vec<MleEval<_>> =
        rounds.into_iter().map(|round| round.into_iter().flat_map(|e| e.into_iter()).collect()).collect();
    v.jagged_pcs_verifier
        .verify_trusted_evaluations(
            &[vk.preprocessed_commit, proof.main_commitment],
            proof.zerocheck_proof.point_and_eval.0.clone(),
            &flattened,
            &proof.evaluation_proof,
            &mut c,
        )
        .map_err(|e| anyhow!("jagged: {e}"))?;
    Ok(Checkpoints { gkr, zerocheck, basefold: packed(&c)? })
}
