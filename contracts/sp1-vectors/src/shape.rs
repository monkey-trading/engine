//! The compress machine's shape as SP1's compressed verifier fixes it (`sp1_verifier::compressed`): its chips,
//! their widths and interactions, the verifier's parameters, the recursion public values' layout, and the
//! recursion verifying keys' tree.

use std::borrow::Borrow;
use std::fmt::Write;

use anyhow::{Result, ensure};
use slop_air::BaseAir;
use slop_algebra::{AbstractField, PrimeField32};
use sp1_hypercube::{Chip, Machine, MachineRecord, PROOF_MAX_NUM_PVS, air::MachineAir};
use sp1_primitives::{SP1Field, fri_params::recursion_fri_config};
use sp1_recursion_executor::{NUM_PV_ELMS_TO_HASH, RECURSIVE_PROOF_NUM_PV_ELTS, RecursionPublicValues};
use sp1_recursion_machine::RecursionAir;
use sp1_verifier::VerifierRecursionVks;
use sp1_verifier::compressed::{RECURSION_LOG_STACKING_HEIGHT, RECURSION_MAX_LOG_ROW_COUNT};

use crate::vectors::digest;

/// The compressed verifier's machine (`sp1_verifier::compressed::internal::CompressAir`).
pub type CompressAir = RecursionAir<SP1Field, 3, 2>;
pub type CompressChip = Chip<SP1Field, CompressAir>;

pub fn machine() -> Machine<SP1Field, CompressAir> {
    CompressAir::compress_machine()
}

/// The machine's chips in the order the verifier walks them: by name.
pub fn chips(machine: &Machine<SP1Field, CompressAir>) -> Vec<CompressChip> {
    let mut chips = machine.chips().to_vec();
    chips.sort_by(|a, b| a.name().cmp(b.name()));
    chips
}

/// The log of the interaction count rounded up to a power of two (`verify_logup_gkr`).
pub fn interaction_variables(chips: &[CompressChip]) -> u32 {
    let count: usize = chips.iter().map(|c| c.sends().len() + c.receives().len()).sum();
    count.next_power_of_two().ilog2()
}

/// The fingerprint's seed dimension: the widest interaction's values and its kind, rounded up to a power of two;
/// the recursion machine has no public-value interactions to widen it.
pub fn beta_seed_dimension(chips: &[CompressChip]) -> u32 {
    let arity = chips
        .iter()
        .flat_map(|c| c.sends().iter().chain(c.receives().iter()))
        .map(|i| i.values.len() + 1)
        .max()
        .expect("the machine has interactions");
    arity.max(1).next_power_of_two().ilog2()
}

/// The `CompressShape` library.
/// Error cases:
/// - the compress machine's shape is not one the contracts read
/// - the recursion public values' layout is not contiguous
pub fn contract() -> Result<String> {
    let machine = machine();
    let chips = chips(&machine);
    ensure!(
        machine.shape().chip_clusters.len() == 1 && machine.shape().chip_clusters[0].len() == chips.len(),
        "the compress machine's one cluster is every chip"
    );
    ensure!(
        sp1_recursion_executor::ExecutionRecord::<SP1Field>::interactions_in_public_values().is_empty(),
        "the recursion machine's public values send no interaction"
    );
    let fri = recursion_fri_config();
    ensure!(fri.num_queries < 256, "a word's bits count the verifier's queries");
    let vks = VerifierRecursionVks::default();
    ensure!(RECURSIVE_PROOF_NUM_PV_ELTS <= PROOF_MAX_NUM_PVS, "the recursion public values fit a proof's");
    // Each value's offset, read through SP1's own layout: the public values 0, 1, 2, ... borrowed as the struct.
    let indices: Vec<SP1Field> = (0..RECURSIVE_PROOF_NUM_PV_ELTS).map(SP1Field::from_canonical_usize).collect();
    let layout: &RecursionPublicValues<SP1Field> = indices.as_slice().borrow();
    let at = |x: SP1Field| x.as_canonical_u32() as usize;
    ensure!(NUM_PV_ELMS_TO_HASH == at(layout.digest[0]), "the digest hashes every value before it");

    let mut names = String::new();
    let mut widths = String::new();
    for (i, chip) in chips.iter().enumerate() {
        let _ = writeln!(names, "        if (i == {i}) return \"{}\";", chip.name());
        let _ = writeln!(widths, "        if (i == {i}) return ({}, {});", chip.width(), chip.preprocessed_width());
    }
    let committed = at(layout.committed_value_digest[0][0]);
    // The committed digest's words are four bytes each, word-major, in the layout's order.
    for (w, word) in layout.committed_value_digest.iter().enumerate() {
        for (b, &offset) in word.iter().enumerate() {
            ensure!(at(offset) == committed + 4 * w + b, "the committed digest's bytes are contiguous");
        }
    }
    for (k, x) in layout.sp1_vk_digest.iter().chain(layout.vk_root.iter()).chain(layout.digest.iter()).enumerate() {
        let start = [at(layout.sp1_vk_digest[0]), at(layout.vk_root[0]), at(layout.digest[0])][k / 8];
        ensure!(at(*x) == start + k % 8, "a digest's elements are contiguous");
    }
    Ok(format!(
        r#"
/// @title CompressShape
/// @notice What SP1 6.10's compressed verifier fixes (`sp1_verifier::compressed`): the compress machine's chips,
///         by name, with their main and preprocessed widths; the verifier's parameters; the recursion public
///         values' layout; and the tree of the recursion verifying keys a compress key must be in.
library CompressShape {{
    /// @notice The chips, each in every proof: the machine's one cluster is all of them.
    uint256 internal constant NUM_CHIPS = {num_chips};
    /// @notice The trace heights' bits less one, and the stacked commitment's log height.
    uint256 internal constant MAX_LOG_ROW_COUNT = {max_log_row_count};
    uint256 internal constant LOG_STACKING_HEIGHT = {log_stacking_height};
    /// @notice The FRI parameters (`recursion_fri_config`).
    uint256 internal constant LOG_BLOWUP = {log_blowup};
    uint256 internal constant NUM_QUERIES = {num_queries};
    uint256 internal constant POW_BITS = {pow_bits};
    /// @notice The bits of proof of work before the GKR proof's challenges (`GKR_GRINDING_BITS`) and before the dense
    ///         commitment's batching point (`BATCH_GRINDING_BITS`).
    uint256 internal constant GKR_GRINDING_BITS = {gkr_grinding_bits};
    uint256 internal constant BATCH_GRINDING_BITS = {batch_grinding_bits};
    /// @notice The interaction count's log, rounded up, and the fingerprint seed's dimension.
    uint256 internal constant INTERACTION_VARIABLES = {interaction_variables};
    uint256 internal constant BETA_SEED_DIMENSION = {beta_seed_dimension};
    /// @notice A proof's public values, and how many of them the machine uses; the rest must be zero.
    uint256 internal constant NUM_PUBLIC_VALUES = {num_pvs};
    uint256 internal constant MACHINE_PUBLIC_VALUES = {machine_pvs};
    /// @notice The recursion public values' offsets (`RECURSION_PUBLIC_VALUES_COL_MAP`).
    uint256 internal constant PV_COMMITTED_VALUE_DIGEST = {committed};
    uint256 internal constant PV_SP1_VK_DIGEST = {sp1_vk_digest};
    uint256 internal constant PV_VK_ROOT = {vk_root};
    uint256 internal constant PV_IS_COMPLETE = {is_complete};
    uint256 internal constant PV_EXIT_CODE = {exit_code};
    uint256 internal constant PV_DIGEST = {pv_digest};
    uint256 internal constant NUM_PV_ELMS_TO_HASH = {to_hash};
    /// @notice The recursion verifying keys' tree: its root and how many keys it holds.
    uint256 internal constant VK_ROOT = {vk_root_digest};
    uint256 internal constant VK_NUM_KEYS = {vk_num_keys};

    /// @notice Chip `i`'s name.
    function name(uint256 i) internal pure returns (bytes memory) {{
{names}        revert();
    }}

    /// @notice Chip `i`'s main and preprocessed widths.
    function widths(uint256 i) internal pure returns (uint256 main, uint256 preprocessed) {{
{widths}        revert();
    }}
}}
"#,
        num_chips = chips.len(),
        max_log_row_count = RECURSION_MAX_LOG_ROW_COUNT,
        log_stacking_height = RECURSION_LOG_STACKING_HEIGHT,
        log_blowup = fri.log_blowup(),
        num_queries = fri.num_queries,
        pow_bits = fri.proof_of_work_bits,
        gkr_grinding_bits = sp1_hypercube::GKR_GRINDING_BITS,
        batch_grinding_bits = slop_basefold::BATCH_GRINDING_BITS,
        interaction_variables = interaction_variables(&chips),
        beta_seed_dimension = beta_seed_dimension(&chips),
        num_pvs = PROOF_MAX_NUM_PVS,
        machine_pvs = machine.num_pv_elts(),
        sp1_vk_digest = at(layout.sp1_vk_digest[0]),
        vk_root = at(layout.vk_root[0]),
        is_complete = at(layout.is_complete),
        exit_code = at(layout.exit_code),
        pv_digest = at(layout.digest[0]),
        to_hash = NUM_PV_ELMS_TO_HASH,
        vk_root_digest = digest(vks.root()),
        vk_num_keys = vks.num_keys(),
    ))
}

/// A line per chip: its widths, constraints, interactions and their widest values.
pub fn stats() -> String {
    let machine = machine();
    let mut out = String::new();
    for chip in chips(&machine) {
        let constraints =
            slop_uni_stark::get_symbolic_constraints(chip.air.as_ref(), chip.preprocessed_width(), PROOF_MAX_NUM_PVS);
        let widest = chip.sends().iter().chain(chip.receives().iter()).map(|i| i.values.len()).max().unwrap_or(0);
        let program = crate::air::constraint_program(&chip).expect("the chip's constraints compile");
        let interactions = crate::air::interactions(&chip).expect("the chip's interactions encode");
        let _ = writeln!(
            out,
            "{}: main {} preprocessed {} constraints {} sends {} receives {} widest {} ops {} constants {} code {} bytes, interactions {} bytes",
            chip.name(),
            chip.width(),
            chip.preprocessed_width(),
            constraints.len(),
            chip.sends().len(),
            chip.receives().len(),
            widest,
            program.operations,
            program.constants.len(),
            program.code.len(),
            interactions.len()
        );
    }
    let chips = chips(&machine);
    let _ = writeln!(
        out,
        "interaction variables {} beta seed dimension {} order {}",
        interaction_variables(&chips),
        beta_seed_dimension(&chips),
        SP1Field::ORDER_U32
    );
    out
}
