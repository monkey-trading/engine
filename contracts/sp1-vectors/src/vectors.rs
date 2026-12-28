//! Random test vectors of the primitives the on-chain verifier ports, each computed by SP1's own code: the field
//! and its extension, the Poseidon2 permutation, sponge and compression, the duplex challenger, and the
//! multilinear helpers. The contracts' tests replay them (`contracts/test/sp1/Primitives.t.sol`).

use rand::{Rng, SeedableRng, rngs::StdRng};
use serde_json::{Map, Value, json};
use slop_algebra::{
    AbstractExtensionField, AbstractField, Field, PrimeField32, TwoAdicField, extension::BinomialExtensionField,
};
use slop_challenger::{CanObserve, CanSample, CanSampleBits, DuplexChallenger, FieldChallenger, GrindingChallenger};
use slop_jagged::BranchingProgram;
use slop_koala_bear::{KoalaBear, KoalaPerm, my_kb_16_perm};
use slop_multilinear::{Mle, Point, full_geq, partial_lagrange_blocking};
use slop_symmetric::{
    CryptographicHasher, PaddingFreeSponge, Permutation, PseudoCompressionFunction, TruncatedPermutation,
};

pub type F = KoalaBear;
pub type EF = BinomialExtensionField<KoalaBear, 4>;
type Challenger = DuplexChallenger<F, KoalaPerm, 16, 8>;

/// A base element as the contracts take it.
pub fn f(x: F) -> Value {
    json!(x.as_canonical_u32())
}

/// An extension element packed as the contracts hold it: coefficient i in bits 64i to 64i + 63.
pub fn packed(x: EF) -> String {
    let c: &[F] = x.as_base_slice();
    format!(
        "0x{:016x}{:016x}{:016x}{:016x}",
        c[3].as_canonical_u32(),
        c[2].as_canonical_u32(),
        c[1].as_canonical_u32(),
        c[0].as_canonical_u32()
    )
}

/// A digest packed as the contracts hold it: element i in bits 32i to 32i + 31.
pub fn digest(d: [F; 8]) -> String {
    let mut s = String::from("0x");
    for x in d.iter().rev() {
        s.push_str(&format!("{:08x}", x.as_canonical_u32()));
    }
    s
}

fn ext(rng: &mut StdRng) -> EF {
    EF::from_base_fn(|_| rng.r#gen::<F>())
}

fn point(rng: &mut StdRng, n: usize) -> Point<EF> {
    (0..n).map(|_| ext(rng)).collect()
}

fn bits_point(rng: &mut StdRng, n: usize) -> Point<F> {
    (0..n).map(|_| F::from_canonical_u32(rng.gen_range(0..2))).collect()
}

fn field_vectors(rng: &mut StdRng, out: &mut Map<String, Value>) {
    let (mut a, mut b, mut add, mut sub, mut mul, mut inv) = (vec![], vec![], vec![], vec![], vec![], vec![]);
    for i in 0..64 {
        // The first pairs take the edges of the field.
        let x = match i {
            0 => F::zero(),
            1 => F::one(),
            2 => -F::one(),
            _ => rng.r#gen::<F>(),
        };
        let y = if i < 3 { -F::one() } else { rng.r#gen::<F>() };
        a.push(f(x));
        b.push(f(y));
        add.push(f(x + y));
        sub.push(f(x - y));
        mul.push(f(x * y));
        inv.push(f(if y.is_zero() { F::zero() } else { y.inverse() }));
    }
    out.insert("base".into(), json!({"a": a, "b": b, "add": add, "sub": sub, "mul": mul, "inv": inv}));

    let (mut a, mut b, mut add, mut sub, mut mul, mut inv, mut mul_base) =
        (vec![], vec![], vec![], vec![], vec![], vec![], vec![]);
    let mut base = vec![];
    for i in 0..64 {
        let x = if i == 0 { EF::zero() } else { ext(rng) };
        let y = if i == 1 {
            EF::one()
        } else if i == 2 {
            -EF::one()
        } else {
            ext(rng)
        };
        let z = rng.r#gen::<F>();
        a.push(packed(x));
        b.push(packed(y));
        base.push(f(z));
        add.push(packed(x + y));
        sub.push(packed(x - y));
        mul.push(packed(x * y));
        mul_base.push(packed(x * z));
        inv.push(packed(y.inverse()));
    }
    out.insert(
        "ext".into(),
        json!({"a": a, "b": b, "base": base, "add": add, "sub": sub, "mul": mul, "mulBase": mul_base, "inv": inv}),
    );
    let generators: Vec<Value> = (0..=F::TWO_ADICITY).map(|bits| f(F::two_adic_generator(bits))).collect();
    out.insert("twoAdicGenerators".into(), json!(generators));
}

fn hash_vectors(rng: &mut StdRng, out: &mut Map<String, Value>) {
    let perm = my_kb_16_perm();
    let (mut inputs, mut outputs) = (vec![], vec![]);
    for i in 0..16 {
        let state: [F; 16] = std::array::from_fn(|_| if i == 0 { F::zero() } else { rng.r#gen::<F>() });
        inputs.push(state.iter().map(|x| f(*x)).collect::<Vec<_>>());
        outputs.push(perm.permute(state).iter().map(|x| f(*x)).collect::<Vec<_>>());
    }
    out.insert("permute".into(), json!({"inputs": inputs, "outputs": outputs}));

    let hasher = PaddingFreeSponge::<KoalaPerm, 16, 8, 8>::new(perm.clone());
    let (mut messages, mut digests) = (vec![], vec![]);
    for len in [0usize, 1, 7, 8, 9, 15, 16, 17, 26, 40] {
        let m: Vec<F> = (0..len).map(|_| rng.r#gen::<F>()).collect();
        messages.push(m.iter().map(|x| f(*x)).collect::<Vec<_>>());
        digests.push(digest(hasher.hash_iter(m)));
    }
    out.insert("hash".into(), json!({"messages": messages, "digests": digests}));

    let compressor = TruncatedPermutation::<KoalaPerm, 2, 8, 16>::new(perm);
    let (mut left, mut right, mut compressed) = (vec![], vec![], vec![]);
    for _ in 0..16 {
        let l: [F; 8] = std::array::from_fn(|_| rng.r#gen::<F>());
        let r: [F; 8] = std::array::from_fn(|_| rng.r#gen::<F>());
        left.push(digest(l));
        right.push(digest(r));
        compressed.push(digest(compressor.compress([l, r])));
    }
    out.insert("compress".into(), json!({"left": left, "right": right, "out": compressed}));
}

/// A challenger script: each step an operation, its argument and what SP1's challenger gave.
/// Operations: 0 observe, 1 sample, 2 sample an extension element, 3 sample bits, 4 observe a digest,
/// 5 check a proof-of-work witness at `bits` (the argument's low byte; the witness above it).
fn challenger_vectors(rng: &mut StdRng, out: &mut Map<String, Value>) {
    let mut challenger = Challenger::new(my_kb_16_perm());
    let (mut ops, mut args, mut outs) = (vec![], vec![], vec![]);
    for _ in 0..400 {
        let op = rng.gen_range(0..6u32);
        // Every argument and result is a hex string, so the contracts' JSON reader takes each array as one type.
        let hex = |v: u64| json!(format!("0x{v:x}"));
        let (arg, result): (Value, Value) = match op {
            0 => {
                let x = rng.r#gen::<F>();
                challenger.observe(x);
                (hex(x.as_canonical_u32().into()), hex(0))
            }
            1 => (hex(0), hex(CanSample::<F>::sample(&mut challenger).as_canonical_u32().into())),
            2 => (hex(0), json!(packed(challenger.sample_ext_element::<EF>()))),
            3 => {
                let bits = rng.gen_range(1..=22usize);
                (hex(bits as u64), hex(challenger.sample_bits(bits) as u64))
            }
            4 => {
                let d: [F; 8] = std::array::from_fn(|_| rng.r#gen::<F>());
                challenger.observe(d);
                (json!(digest(d)), hex(0))
            }
            _ => {
                let bits = rng.gen_range(0..=3usize);
                let w = rng.r#gen::<F>();
                let ok = challenger.check_witness(bits, w);
                (hex((u64::from(w.as_canonical_u32()) << 8) | bits as u64), hex(u64::from(ok)))
            }
        };
        ops.push(op);
        args.push(arg);
        outs.push(result);
    }
    out.insert("challenger".into(), json!({"ops": ops, "args": args, "outs": outs}));
}

fn multilinear_vectors(rng: &mut StdRng, out: &mut Map<String, Value>) {
    let (mut xs, mut ys, mut eq, mut geq_bits, mut geq) = (vec![], vec![], vec![], vec![], vec![]);
    for n in [1usize, 2, 5, 21, 28] {
        let x = point(rng, n);
        let y = point(rng, n);
        xs.push(x.iter().map(|e| packed(*e)).collect::<Vec<_>>());
        ys.push(y.iter().map(|e| packed(*e)).collect::<Vec<_>>());
        eq.push(packed(Mle::full_lagrange_eval(&x, &y)));
        let t = bits_point(rng, n);
        geq_bits.push(t.iter().map(|b| f(*b)).collect::<Vec<_>>());
        geq.push(packed(full_geq(&t, &y)));
    }
    out.insert("lagrange".into(), json!({"x": xs, "y": ys, "eq": eq, "thresholds": geq_bits, "geq": geq}));

    let (mut points, mut values, mut evals, mut partial) = (vec![], vec![], vec![], vec![]);
    for n in [1usize, 3, 6] {
        let z = point(rng, n);
        let v: Vec<EF> = (0..1 << n).map(|_| ext(rng)).collect();
        points.push(z.iter().map(|e| packed(*e)).collect::<Vec<_>>());
        values.push(v.iter().map(|e| packed(*e)).collect::<Vec<_>>());
        evals.push(packed(Mle::from(v.clone()).blocking_eval_at(&z)[0]));
        partial.push(partial_lagrange_blocking(&z).as_slice().iter().map(|e| packed(*e)).collect::<Vec<_>>());
    }
    out.insert("mle".into(), json!({"points": points, "values": values, "evals": evals, "partial": partial}));

    let (mut rows, mut indices, mut prefixes, mut nexts, mut results) = (vec![], vec![], vec![], vec![], vec![]);
    for (row_dim, index_dim) in [(3usize, 5usize), (21, 28), (5, 5)] {
        let z_row = point(rng, row_dim);
        let z_index = point(rng, index_dim);
        let program = BranchingProgram::new(z_row.clone(), z_index.clone());
        let a = point(rng, index_dim + 1);
        let b = point(rng, index_dim + 1);
        rows.push(z_row.iter().map(|e| packed(*e)).collect::<Vec<_>>());
        indices.push(z_index.iter().map(|e| packed(*e)).collect::<Vec<_>>());
        prefixes.push(a.iter().map(|e| packed(*e)).collect::<Vec<_>>());
        nexts.push(b.iter().map(|e| packed(*e)).collect::<Vec<_>>());
        results.push(packed(program.eval(&a, &b)));
    }
    out.insert(
        "branching".into(),
        json!({"rows": rows, "indices": indices, "prefixes": prefixes, "nexts": nexts, "results": results}),
    );
}

/// Each chip's constraints folded at a random row by SP1's own folder (`ShardVerifier::eval_constraints`), and at a
/// zero row (`compute_padded_row_adjustment`), with random public values.
fn constraint_vectors(rng: &mut StdRng, out: &mut Map<String, Value>) {
    use sp1_hypercube::{AirOpenedValues, ChipOpenedValues, PROOF_MAX_NUM_PVS, ShardVerifier, air::MachineAir};
    type V = ShardVerifier<
        sp1_primitives::SP1GlobalContext,
        sp1_hypercube::SP1SC<sp1_primitives::SP1GlobalContext, crate::shape::CompressAir>,
    >;
    let machine = crate::shape::machine();
    let public_values: Vec<F> = (0..PROOF_MAX_NUM_PVS).map(|_| rng.r#gen::<F>()).collect();
    let (mut chips, mut alphas, mut mains, mut preprocessed, mut folds, mut padded) =
        (vec![], vec![], vec![], vec![], vec![], vec![]);
    for (i, chip) in crate::shape::chips(&machine).iter().enumerate() {
        let opening = ChipOpenedValues {
            preprocessed: AirOpenedValues { local: (0..chip.preprocessed_width()).map(|_| ext(rng)).collect() },
            main: AirOpenedValues { local: (0..slop_air::BaseAir::width(chip)).map(|_| ext(rng)).collect() },
            degree: Point::from(vec![F::zero()]),
        };
        let alpha = ext(rng);
        chips.push(json!(i));
        alphas.push(json!(packed(alpha)));
        mains.push(opening.main.local.iter().map(|e| packed(*e)).collect::<Vec<_>>());
        preprocessed.push(opening.preprocessed.local.iter().map(|e| packed(*e)).collect::<Vec<_>>());
        folds.push(json!(packed(V::eval_constraints(chip, &opening, alpha, &public_values))));
        padded.push(json!(packed(V::compute_padded_row_adjustment(chip, alpha, &public_values))));
    }
    out.insert(
        "constraints".into(),
        json!({
            "publicValues": public_values.iter().map(|x| f(*x)).collect::<Vec<_>>(),
            "chips": chips, "alphas": alphas, "main": mains, "preprocessed": preprocessed,
            "folds": folds, "padded": padded,
        }),
    );
}

/// Every primitive's vectors, from a fixed seed.
pub fn all() -> Value {
    let mut rng = StdRng::seed_from_u64(1879);
    let mut out = Map::new();
    field_vectors(&mut rng, &mut out);
    hash_vectors(&mut rng, &mut out);
    challenger_vectors(&mut rng, &mut out);
    multilinear_vectors(&mut rng, &mut out);
    constraint_vectors(&mut rng, &mut out);
    Value::Object(out)
}
