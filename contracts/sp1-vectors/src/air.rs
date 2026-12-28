//! Each chip's constraints and interactions as programs `AirProgram.sol` interprets, generated from SP1's own
//! symbolic constraints (`get_symbolic_constraints`, over the same `eval` the verifier's folder runs) and its own
//! interactions (`Chip::sends` and `Chip::receives`).
//!
//! A constraint program runs over a register file that starts as the main columns, then the preprocessed columns,
//! then the public values, then the program's constants, then one register for each operation's result. An
//! operation is `ADD`, `SUB` or `MUL` of two registers or `NEG` of one, writing its result register, or `ACC`, which
//! folds a register into the accumulator as SP1's folder folds an asserted constraint (`accumulator * alpha + x`),
//! in the order SP1 asserts them. Each register index is 16 bits, big-endian.

use std::collections::HashMap;
use std::rc::Rc;

use anyhow::{Result, bail, ensure};
use slop_air::{Air, AirBuilder, AirBuilderWithPublicValues, BaseAir, PairBuilder, PairCol, VirtualPairCol};
use slop_algebra::PrimeField32;
use slop_matrix::dense::RowMajorMatrix;
use slop_uni_stark::{Entry, SymbolicExpression, SymbolicVariable};
use sp1_hypercube::{
    PROOF_MAX_NUM_PVS,
    air::{EmptyMessageBuilder, MachineAir},
};

use crate::shape::CompressChip;
use crate::vectors::F;

pub const ADD: u8 = 1;
pub const SUB: u8 = 2;
pub const MUL: u8 = 3;
pub const NEG: u8 = 4;
pub const ACC: u8 = 5;

/// A symbolic builder that records a chip's constraints in the order `eval` asserts them, as p3's
/// `SymbolicAirBuilder` does, but with each preprocessed column as `Entry::Preprocessed`: p3's builder gives a
/// preprocessed column the entry of the main column at its index, which would read the wrong column.
pub struct ConstraintBuilder {
    preprocessed: RowMajorMatrix<SymbolicVariable<F>>,
    main: RowMajorMatrix<SymbolicVariable<F>>,
    public_values: Vec<SymbolicVariable<F>>,
    constraints: Vec<SymbolicExpression<F>>,
}

impl ConstraintBuilder {
    fn new(preprocessed_width: usize, width: usize, public_values: usize) -> Self {
        let rows = |width: usize, entry: fn(usize) -> Entry| {
            let values = [0, 1]
                .into_iter()
                .flat_map(|offset| (0..width).map(move |index| SymbolicVariable::new(entry(offset), index)))
                .collect();
            RowMajorMatrix::new(values, width.max(1))
        };
        Self {
            preprocessed: rows(preprocessed_width, |offset| Entry::Preprocessed { offset }),
            main: rows(width, |offset| Entry::Main { offset }),
            public_values: (0..public_values).map(|index| SymbolicVariable::new(Entry::Public, index)).collect(),
            constraints: Vec::new(),
        }
    }

    /// `chip`'s constraints, in the order its `eval` asserts them.
    pub fn constraints(chip: &CompressChip) -> Vec<SymbolicExpression<F>> {
        let mut builder = Self::new(chip.preprocessed_width(), chip.width(), PROOF_MAX_NUM_PVS);
        chip.eval(&mut builder);
        builder.constraints
    }
}

impl AirBuilder for ConstraintBuilder {
    type F = F;
    type Expr = SymbolicExpression<F>;
    type Var = SymbolicVariable<F>;
    type M = RowMajorMatrix<SymbolicVariable<F>>;

    fn main(&self) -> Self::M {
        self.main.clone()
    }

    fn is_first_row(&self) -> Self::Expr {
        SymbolicExpression::IsFirstRow
    }

    fn is_last_row(&self) -> Self::Expr {
        SymbolicExpression::IsLastRow
    }

    fn is_transition_window(&self, _: usize) -> Self::Expr {
        SymbolicExpression::IsTransition
    }

    fn assert_zero<I: Into<Self::Expr>>(&mut self, x: I) {
        self.constraints.push(x.into());
    }
}

impl PairBuilder for ConstraintBuilder {
    fn preprocessed(&self) -> Self::M {
        self.preprocessed.clone()
    }
}

impl AirBuilderWithPublicValues for ConstraintBuilder {
    type PublicVar = SymbolicVariable<F>;

    fn public_values(&self) -> &[Self::PublicVar] {
        &self.public_values
    }
}

// The verifier's folder sends no interaction; the GKR proof checks them.
impl EmptyMessageBuilder for ConstraintBuilder {}

/// A chip's constraint program.
pub struct Program {
    pub constants: Vec<u32>,
    pub code: Vec<u8>,
    pub registers: usize,
    pub operations: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Operand {
    Input(usize),
    Constant(usize),
    Temp(usize),
}

#[derive(Default)]
struct Builder {
    main: usize,
    preprocessed: usize,
    constants: Vec<u32>,
    constant_index: HashMap<u32, usize>,
    temps: usize,
    memo: HashMap<*const SymbolicExpression<F>, usize>,
    // Each operation already written, by its operation and operands: equal subexpressions are computed once.
    written: HashMap<(u8, Operand, Option<Operand>), usize>,
    ops: Vec<(u8, Option<usize>, Operand, Option<Operand>)>,
}

impl Builder {
    /// The operand of the column or public value `entry` names at `index`.
    /// Error cases:
    /// - the entry is not the local row's main or preprocessed columns or a public value
    fn input(&self, entry: Entry, index: usize) -> Result<Operand> {
        match entry {
            Entry::Main { offset: 0 } => Ok(Operand::Input(index)),
            Entry::Preprocessed { offset: 0 } => Ok(Operand::Input(self.main + index)),
            Entry::Public => Ok(Operand::Input(self.main + self.preprocessed + index)),
            other => {
                bail!("the compress machine's constraints read only the local row and public values, not {other:?}")
            }
        }
    }

    fn constant(&mut self, c: F) -> Operand {
        let v = c.as_canonical_u32();
        let next = self.constants.len();
        let k = *self.constant_index.entry(v).or_insert(next);
        if k == next {
            self.constants.push(v);
        }
        Operand::Constant(k)
    }

    fn op(&mut self, op: u8, a: Operand, b: Option<Operand>) -> Operand {
        // Addition and multiplication commute, so their operands are taken in one order.
        let (a, b) = match b {
            Some(b) if (op == ADD || op == MUL) && b < a => (b, Some(a)),
            _ => (a, b),
        };
        if let Some(&t) = self.written.get(&(op, a, b)) {
            return Operand::Temp(t);
        }
        self.written.insert((op, a, b), self.temps);
        let dst = self.temps;
        self.temps += 1;
        self.ops.push((op, Some(dst), a, b));
        Operand::Temp(dst)
    }

    /// `e`'s operand, emitted once for every expression the `Rc` shares.
    /// Error cases:
    /// - `e` reads an entry `input` refuses
    fn emit_rc(&mut self, e: &Rc<SymbolicExpression<F>>) -> Result<Operand> {
        let key = Rc::as_ptr(e);
        if let Some(&t) = self.memo.get(&key) {
            return Ok(Operand::Temp(t));
        }
        let out = self.emit(e)?;
        if let Operand::Temp(t) = out {
            self.memo.insert(key, t);
        }
        Ok(out)
    }

    /// `e`'s operand, emitting the operations that compute it.
    /// Error cases:
    /// - `e` reads an entry `input` refuses
    fn emit(&mut self, e: &SymbolicExpression<F>) -> Result<Operand> {
        Ok(match e {
            SymbolicExpression::Variable(v) => self.input(v.entry, v.index)?,
            SymbolicExpression::Constant(c) => self.constant(*c),
            SymbolicExpression::Add { x, y, .. } => {
                let (a, b) = (self.emit_rc(x)?, self.emit_rc(y)?);
                self.op(ADD, a, Some(b))
            }
            SymbolicExpression::Sub { x, y, .. } => {
                let (a, b) = (self.emit_rc(x)?, self.emit_rc(y)?);
                self.op(SUB, a, Some(b))
            }
            SymbolicExpression::Mul { x, y, .. } => {
                let (a, b) = (self.emit_rc(x)?, self.emit_rc(y)?);
                self.op(MUL, a, Some(b))
            }
            SymbolicExpression::Neg { x, .. } => {
                let a = self.emit_rc(x)?;
                self.op(NEG, a, None)
            }
            other => bail!("SP1's verifier folder has no {other:?}, so no compress chip's constraint uses one"),
        })
    }
}

/// `chip`'s constraint program.
/// Error cases:
/// - a constraint reads an entry `input` refuses
/// - the program needs 2^16 registers or more
pub fn constraint_program(chip: &CompressChip) -> Result<Program> {
    let constraints = ConstraintBuilder::constraints(chip);
    let mut b = Builder { main: chip.width(), preprocessed: chip.preprocessed_width(), ..Default::default() };
    for c in &constraints {
        let r = b.emit(c)?;
        b.ops.push((ACC, None, r, None));
    }
    let inputs = b.main + b.preprocessed + PROOF_MAX_NUM_PVS;
    let base = inputs + b.constants.len();
    let registers = base + b.temps;
    ensure!(registers < 1 << 16, "{registers} registers do not fit 16 bits");
    let index = |o: Operand| -> u16 {
        (match o {
            Operand::Input(i) => i,
            Operand::Constant(k) => inputs + k,
            Operand::Temp(t) => base + t,
        }) as u16
    };
    let mut code = Vec::new();
    for (op, dst, a, x) in &b.ops {
        code.push(*op);
        if let Some(dst) = dst {
            code.extend_from_slice(&((base + dst) as u16).to_be_bytes());
        }
        code.extend_from_slice(&index(*a).to_be_bytes());
        if let Some(x) = x {
            code.extend_from_slice(&index(*x).to_be_bytes());
        }
    }
    Ok(Program { constants: b.constants, code, registers, operations: b.ops.len() })
}

/// One `VirtualPairCol` as `AirProgram.sol` reads it: the constant, a count of terms, and each term's column (main
/// columns first, then preprocessed) and weight.
/// Error cases:
/// - the value has 256 terms or more
/// - a column's index does not fit 16 bits
fn virtual_column(out: &mut Vec<u8>, v: &VirtualPairCol<F>, main: usize) -> Result<()> {
    out.extend_from_slice(&v.constant.as_canonical_u32().to_be_bytes());
    ensure!(v.column_weights.len() < 256, "an interaction value has under 256 terms");
    out.push(v.column_weights.len() as u8);
    for (column, weight) in &v.column_weights {
        let index = match column {
            PairCol::Main(i) => *i,
            PairCol::Preprocessed(i) => main + *i,
        };
        ensure!(index < 1 << 16, "a column index fits 16 bits");
        out.extend_from_slice(&(index as u16).to_be_bytes());
        out.extend_from_slice(&weight.as_canonical_u32().to_be_bytes());
    }
    Ok(())
}

/// `chip`'s interactions, its sends then its receives: a count, then each one's direction (1 a send), its argument
/// index, its multiplicity, and a count of values with each value.
/// Error cases:
/// - the chip has 256 interactions or more
/// - an interaction's value is one `virtual_column` refuses
pub fn interactions(chip: &CompressChip) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let all: Vec<_> =
        chip.sends().iter().map(|i| (i, true)).chain(chip.receives().iter().map(|i| (i, false))).collect();
    ensure!(all.len() < 256, "a chip has under 256 interactions");
    out.push(all.len() as u8);
    for (interaction, is_send) in all {
        out.push(u8::from(is_send));
        ensure!(interaction.argument_index() < 256, "an argument index fits a byte");
        out.push(interaction.argument_index() as u8);
        virtual_column(&mut out, &interaction.multiplicity, chip.width())?;
        ensure!(interaction.values.len() < 256, "an interaction has under 256 values");
        out.push(interaction.values.len() as u8);
        for value in &interaction.values {
            virtual_column(&mut out, value, chip.width())?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vectors::EF;
    use rand::{Rng, SeedableRng, rngs::StdRng};
    use slop_algebra::{AbstractExtensionField, AbstractField};
    use sp1_hypercube::{AirOpenedValues, ChipOpenedValues, PROOF_MAX_NUM_PVS, ShardVerifier};

    type V = ShardVerifier<
        sp1_primitives::SP1GlobalContext,
        sp1_hypercube::SP1SC<sp1_primitives::SP1GlobalContext, crate::shape::CompressAir>,
    >;

    /// The program run as `AirProgram.sol` runs it.
    fn run(p: &Program, main: &[EF], preprocessed: &[EF], pv: &[F], alpha: EF) -> EF {
        let mut reg: Vec<EF> = main.iter().chain(preprocessed).copied().collect();
        reg.extend(pv.iter().map(|x| EF::from_base(*x)));
        reg.extend(p.constants.iter().map(|c| EF::from_canonical_u32(*c)));
        reg.resize(p.registers, EF::zero());
        let mut acc = EF::zero();
        let mut pc = 0;
        let r = |pc: usize| u16::from_be_bytes([p.code[pc], p.code[pc + 1]]) as usize;
        while pc < p.code.len() {
            match p.code[pc] {
                ACC => {
                    acc = acc * alpha + reg[r(pc + 1)];
                    pc += 3;
                }
                NEG => {
                    reg[r(pc + 1)] = -reg[r(pc + 3)];
                    pc += 5;
                }
                op => {
                    let (a, b) = (reg[r(pc + 3)], reg[r(pc + 5)]);
                    reg[r(pc + 1)] = match op {
                        ADD => a + b,
                        SUB => a - b,
                        MUL => a * b,
                        _ => panic!("unknown operation"),
                    };
                    pc += 7;
                }
            }
        }
        acc
    }

    #[test]
    fn each_chips_program_folds_its_constraints_as_sp1s_folder_does() {
        let mut rng = StdRng::seed_from_u64(7);
        let machine = crate::shape::machine();
        let pv: Vec<F> = (0..PROOF_MAX_NUM_PVS).map(|_| rng.r#gen::<F>()).collect();
        for chip in crate::shape::chips(&machine) {
            let rand = |rng: &mut StdRng, n: usize| -> Vec<EF> {
                (0..n).map(|_| EF::from_base_fn(|_| rng.r#gen::<F>())).collect()
            };
            let opening = ChipOpenedValues {
                preprocessed: AirOpenedValues { local: rand(&mut rng, chip.preprocessed_width()) },
                main: AirOpenedValues { local: rand(&mut rng, chip.width()) },
                degree: slop_multilinear::Point::from(vec![F::zero()]),
            };
            let alpha = EF::from_base_fn(|_| rng.r#gen::<F>());
            let program = constraint_program(&chip).expect("compiles");
            let ours = run(&program, &opening.main.local, &opening.preprocessed.local, &pv, alpha);
            assert_eq!(ours, V::eval_constraints(&chip, &opening, alpha, &pv), "{}", chip.name());
        }
    }
}
