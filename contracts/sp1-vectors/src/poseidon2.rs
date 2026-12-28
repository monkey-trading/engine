//! SP1 6.10's Poseidon2 permutation over KoalaBear, width 16, as Yul: its round constants read from
//! `slop_koala_bear`, its linear layers probed from the permutation's own layers and held to the shapes the Yul
//! computes, so the generated contract cannot drift from the permutation SP1 hashes with.

use std::fmt::Write;

use anyhow::{Result, ensure};
use slop_algebra::{AbstractField, Field, PrimeField32, PrimeField64};
use slop_koala_bear::{
    DiffusionMatrixKoalaBear, KoalaBear, KoalaBear_BEGIN_EXT_CONSTS, KoalaBear_END_EXT_CONSTS, KoalaBear_PARTIAL_CONSTS,
};
use slop_poseidon2::Poseidon2ExternalMatrixGeneral;
use slop_symmetric::Permutation;

pub const WIDTH: usize = 16;
/// Where the permutation keeps its state in memory: lane i at `BASE + 32 i`.
pub const BASE: usize = 0x80;
const P: u64 = KoalaBear::ORDER_U64;

/// The internal layer as the Yul computes it: `out_i = C * (sum + D_i * s_i)`, `sum` the state's sum.
pub struct InternalLayer {
    pub scale: u32,
    pub diagonal: [u32; WIDTH],
}

fn basis(j: usize) -> [KoalaBear; WIDTH] {
    let mut v = [KoalaBear::zero(); WIDTH];
    v[j] = KoalaBear::one();
    v
}

/// The internal layer's matrix, read column by column from SP1's own layer, and held to `C * (J + D)`.
/// Error cases:
/// - SP1's internal layer is not `C * (J + D)`
pub fn internal_layer() -> Result<InternalLayer> {
    let columns: Vec<[KoalaBear; WIDTH]> = (0..WIDTH)
        .map(|j| {
            let mut v = basis(j);
            DiffusionMatrixKoalaBear.permute_mut(&mut v);
            v
        })
        .collect();
    // Off the diagonal every entry is C, so C is the (1, 0) entry.
    let scale = columns[0][1];
    for (j, column) in columns.iter().enumerate() {
        for (i, entry) in column.iter().enumerate() {
            if i != j {
                ensure!(*entry == scale, "the internal layer is not C (J + D) at ({i}, {j})");
            }
        }
    }
    let inverse = scale.inverse();
    let diagonal = std::array::from_fn(|i| (columns[i][i] * inverse - KoalaBear::one()).as_canonical_u32());
    Ok(InternalLayer { scale: scale.as_canonical_u32(), diagonal })
}

/// p3's `apply_mat4`, which the external layer applies to each block of four.
fn mat4(x: [u64; 4]) -> [u64; 4] {
    [
        2 * x[0] + 3 * x[1] + x[2] + x[3],
        x[0] + 2 * x[1] + 3 * x[2] + x[3],
        x[0] + x[1] + 2 * x[2] + 3 * x[3],
        3 * x[0] + x[1] + x[2] + 2 * x[3],
    ]
}

/// The external layer as the Yul computes it, on canonical integers.
fn external_as_generated(state: [u64; WIDTH]) -> [u64; WIDTH] {
    let mut out = [0u64; WIDTH];
    for block in 0..4 {
        let m = mat4(std::array::from_fn(|k| state[4 * block + k]));
        out[4 * block..4 * block + 4].copy_from_slice(&m);
    }
    let sums: [u64; 4] = std::array::from_fn(|k| (0..4).map(|b| out[4 * b + k]).sum());
    std::array::from_fn(|i| (out[i] + sums[i % 4]) % P)
}

/// Holds the external layer the Yul computes to SP1's on every basis vector.
/// Error cases:
/// - the generated external layer differs from SP1's on a basis vector
pub fn check_external_layer() -> Result<()> {
    for j in 0..WIDTH {
        let mut v = basis(j);
        Poseidon2ExternalMatrixGeneral.permute_mut(&mut v);
        let mut e = [0u64; WIDTH];
        e[j] = 1;
        let generated = external_as_generated(e);
        for i in 0..WIDTH {
            ensure!(u64::from(v[i].as_canonical_u32()) == generated[i], "the external layer differs at ({i}, {j})");
        }
    }
    Ok(())
}

/// The round constants: the four external rounds before the partial rounds, the partial rounds' and the four
/// after them.
pub fn round_constants() -> (Vec<[u32; WIDTH]>, Vec<u32>, Vec<[u32; WIDTH]>) {
    let row = |r: &[KoalaBear; WIDTH]| std::array::from_fn(|i| r[i].as_canonical_u32());
    (
        KoalaBear_BEGIN_EXT_CONSTS.iter().map(row).collect(),
        KoalaBear_PARTIAL_CONSTS.iter().map(|c| c.as_canonical_u32()).collect(),
        KoalaBear_END_EXT_CONSTS.iter().map(row).collect(),
    )
}

/// Lane `i`'s memory address, a constant: the contract compiles without the optimiser, which would keep every load
/// in a variable of its own, past the stack's reach.
fn at(i: usize) -> String {
    format!("{:#x}", BASE + 32 * i)
}

/// How an external round reads a lane: as memory holds it; with its column's carried sum `c_k` added, which the round
/// before left unadded; or times a factor, the partial rounds' scale.
#[derive(Clone, Copy)]
enum Input {
    Plain,
    Carried,
    Scaled(u32),
}

/// One external round on the state: read each lane, add the round's constants and cube, block by block apply the
/// matrix of four, then sum each column across the blocks into `c0` to `c3`, which the next round, or whoever reads
/// the lanes next, adds. A cube reduces its input, so the outputs stay unreduced: each is below 2^40.
fn external_round(out: &mut String, constants: Option<&[u32; WIDTH]>, input: Input) {
    for block in 0..4 {
        out.push_str("            {\n");
        for k in 0..4 {
            let i = 4 * block + k;
            let lane = match input {
                Input::Plain => format!("mload({})", at(i)),
                Input::Carried => format!("add(mload({}), c{k})", at(i)),
                Input::Scaled(f) => format!("mulmod(mload({}), {f:#x}, P)", at(i)),
            };
            match constants {
                Some(rc) => {
                    let _ = writeln!(out, "                let x{k} := add({lane}, {:#x})", rc[i]);
                    let _ = writeln!(out, "                x{k} := mulmod(mulmod(x{k}, x{k}, P), x{k}, P)");
                }
                None => {
                    let _ = writeln!(out, "                let x{k} := {lane}");
                }
            }
        }
        // p3's `apply_mat4`, [2 3 1 1; 1 2 3 1; 1 1 2 3; 3 1 1 2], its sums taken in integers.
        let [a0, a1, a2, a3] = [0, 1, 2, 3].map(|k| at(4 * block + k));
        let _ = writeln!(
            out,
            "                let t01 := add(x0, x1)\n                let t23 := add(x2, x3)\n                let t0123 := add(t01, t23)\n                mstore({a0}, add(add(t0123, x1), t01))\n                mstore({a1}, add(add(t0123, x1), add(x2, x2)))\n                mstore({a2}, add(add(t0123, x3), t23))\n                mstore({a3}, add(add(t0123, x3), add(x0, x0)))"
        );
        out.push_str("            }\n");
    }
    for k in 0..4 {
        let _ = writeln!(
            out,
            "            c{k} := add(add(mload({}), mload({})), add(mload({}), mload({})))",
            at(k),
            at(4 + k),
            at(8 + k),
            at(12 + k)
        );
    }
}

/// Adds each column's carried sum into its lanes, reduced when `reduce` says.
fn add_carried(out: &mut String, reduce: bool) {
    for i in 0..WIDTH {
        if reduce {
            let _ = writeln!(out, "            mstore({0}, mod(add(mload({0}), c{1}), P))", at(i), i % 4);
        } else {
            let _ = writeln!(out, "            mstore({0}, add(mload({0}), c{1}))", at(i), i % 4);
        }
    }
}

/// The partial rounds keep the state scaled: before round r the lanes hold `t = s / C^r`, where `s` is the true state
/// and `C` the internal layer's scale. Round r cubes lane 0's true value, `(C^r t0 + rc)^3`, and takes it back to
/// the scale, times `C^-r`; then the internal layer in scaled form is `t'_i = sum(t) + D_i t_i`, which multiplies by
/// no `C`, and each `D_i` past lane 0 is a power of two, a shift. The lanes stay unreduced, each growing by at most
/// 2^16 a round from below 2^40, so they are reduced after `REDUCE_AFTER` rounds, before they could pass 2^256; the
/// next external round reads them scaled back, times `C^20`, which reduces them.
const REDUCE_AFTER: usize = 13;

/// `C^k` and `C^-k` in the field.
fn scale_powers(c: u32, k: usize) -> (u32, u32) {
    let c = KoalaBear::from_canonical_u32(c);
    let power = c.exp_u64(k as u64);
    (power.as_canonical_u32(), power.inverse().as_canonical_u32())
}

/// One partial round, `round` of them before it: lane 0's S-box at its true value, then the scaled internal layer.
/// Error cases:
/// - an internal layer coefficient past lane 0 is not a power of two
fn partial_round(out: &mut String, round: usize, constant: u32, layer: &InternalLayer) -> Result<()> {
    let (up, down) = scale_powers(layer.scale, round);
    out.push_str("            {\n");
    let _ = writeln!(out, "                let x := add(mulmod(mload({}), {up:#x}, P), {constant:#x})", at(0));
    let _ = writeln!(out, "                x := mulmod(mulmod(mulmod(x, x, P), x, P), {down:#x}, P)");
    // The sum as one expression: an assignment for each term would cost a swap and a pop more.
    let mut sum = String::from("x");
    for i in 1..WIDTH {
        sum = format!("add({sum}, mload({}))", at(i));
    }
    let _ = writeln!(out, "                let sum := {sum}");
    // Lane 0's coefficient is the field's -2, a multiplication; it is reduced again at the next round's start.
    let _ = writeln!(out, "                mstore({}, add(sum, mul(x, {:#x})))", at(0), layer.diagonal[0]);
    for (i, &d) in layer.diagonal.iter().enumerate().skip(1) {
        ensure!(d.is_power_of_two(), "the internal layer's coefficient {i} is a power of two");
        let _ = writeln!(out, "                mstore({0}, add(sum, shl({1}, mload({0}))))", at(i), d.trailing_zeros());
    }
    out.push_str("            }\n");
    Ok(())
}

/// Reduces every lane.
fn reduce(out: &mut String) {
    for i in 0..WIDTH {
        let _ = writeln!(out, "            mstore({0}, mod(mload({0}), P))", at(i));
    }
}

/// The body of the Yul function `permute()`, which permutes the 16 words at memory `BASE` in place: canonical in,
/// canonical out. `P` is the field's order.
/// Error cases:
/// - SP1's linear layers are not the structure the generated code computes
pub fn permutation_body() -> Result<String> {
    check_external_layer()?;
    let layer = internal_layer()?;
    let (begin, partial, end) = round_constants();
    ensure!(begin.len() == 4 && end.len() == 4 && partial.len() == 20, "SP1's Poseidon2 has 8 + 20 rounds");
    let mut out = String::from(
        "            let c0 := 0\n            let c1 := 0\n            let c2 := 0\n            let c3 := 0\n",
    );
    // The initial external layer and four external rounds, their column sums carried round to round.
    external_round(&mut out, None, Input::Plain);
    for rc in &begin {
        external_round(&mut out, Some(rc), Input::Carried);
    }
    add_carried(&mut out, false);
    for (round, &c) in partial.iter().enumerate() {
        partial_round(&mut out, round, c, &layer)?;
        if round + 1 == REDUCE_AFTER {
            reduce(&mut out);
        }
    }
    // The first of the last four external rounds reads the lanes scaled back from the partial rounds' scale.
    let mut input = Input::Scaled(scale_powers(layer.scale, partial.len()).0);
    for rc in &end {
        external_round(&mut out, Some(rc), input);
        input = Input::Carried;
    }
    add_carried(&mut out, true);
    Ok(out)
}
