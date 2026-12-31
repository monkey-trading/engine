//! The guest's inputs for a log's micro-steps, as a side of a dispute builds them from its own replay: one engine runs
//! each unit for the reads an honest side lists (`witness::honest_lists`), the other builds the unit's witness from its
//! state before the unit and runs it whole, so each input's statement must reach the claim uninterrupted execution
//! reaches. The caller reads its log and writes what this gives; nothing here does IO.

use std::collections::BTreeSet;

use alloy_primitives::B256;

use crate::engine::Engine;
use crate::guest::{Binding, GuestError, GuestInput, run};
use crate::machine::{Claim, CommandInput, Continuation, StepError, UnitReads};
use crate::protocol::ProtocolVersion;
use crate::witness::{Builder, WitnessError, honest_lists};

/// The kind of a step named past its command's HALT, each the identity.
const HALTED: &str = "halted";

/// Which micro-steps to give inputs for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    /// These, each a (seq, unit) pair, the unit counted from the command's first; a unit past the command's HALT is
    /// the identity from its halted continuation.
    At(BTreeSet<(u64, u64)>),
    /// The first micro-step from `V116` on of each kind: a drain unit's, or its phase's.
    EachKind,
    /// These, as `At` names them, where the step proves them. The units a step rejects are passed over, as for a sample
    /// of a command's units: an activation's walk, and a custody change in protocol versions up to `V118`.
    Sampled(BTreeSet<(u64, u64)>),
}

/// A micro-step's input, with the statement a proof of it makes, as the guest's output computed natively.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepInput {
    pub seq: u64,
    pub unit: u64,
    /// `drain` for a unit that only puts event bytes into the digest, else its phase, in snake case.
    pub kind: String,
    /// The input's encoding (`GuestInput::encode`).
    pub input: Vec<u8>,
    /// The statement's encoding (`Statement::encode`).
    pub statement: Vec<u8>,
}

impl StepInput {
    /// `SEQ-UNIT-KIND.input`, the name a caller files the input under.
    pub fn name(&self) -> String {
        format!("{}-{}-{}.input", self.seq, self.unit, self.kind)
    }
}

/// Why a micro-step's input could not be given.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum InputsError {
    #[error("seq {seq} refused unit {unit}: {reason}")]
    Refused { seq: u64, unit: u64, reason: String },
    #[error("seq {seq} unit {unit} ({kind}): {reason}")]
    Unproved { seq: u64, unit: u64, kind: String, reason: String },
    #[error("seq {seq} unit {unit}: the guest's claim after it is not the whole replay's")]
    Diverged { seq: u64, unit: u64 },
    #[error("no micro-step the step proves at {0:?}")]
    NotFound(BTreeSet<(u64, u64)>),
}

/// A log's replay, unit by unit, giving the inputs of the selected micro-steps.
pub struct Inputs {
    lead: Engine,
    whole: Engine,
    selection: Selection,
    kinds: BTreeSet<String>,
}

impl Inputs {
    /// A replay from a new engine, giving the inputs `selection` names.
    pub fn new(selection: Selection) -> Self {
        Self::from_engines(Engine::new(), Engine::new(), selection)
    }

    /// A replay from a state two engines hold alike: `whole`, whose inline tree holds the state's root, and `lead`, a
    /// copy with its derived indexes rebuilt, which runs each unit first for the reads an honest side lists.
    pub fn from_engines(lead: Engine, whole: Engine, selection: Selection) -> Self {
        Self { lead, whole, selection, kinds: BTreeSet::new() }
    }

    /// Runs the command `input` holds, its entry hashed in chunks when `chunked`, unit by unit, and gives the selected
    /// units' inputs under `binding`, each with its own unit as the step.
    /// Error cases:
    /// - a unit is refused, or one `At` names is one the step refuses
    /// - a unit's statement reaches another claim than the whole replay
    pub fn command(
        &mut self,
        input: &CommandInput,
        chunked: bool,
        binding: Binding,
    ) -> Result<Vec<StepInput>, InputsError> {
        let (seq, ts) = (input.sequenced().seq, input.sequenced().ts);
        let init = || Continuation::init(seq, ts, input.commitment(), chunked);
        let (mut ahead, mut behind) = (init(), init());
        let mut given = Vec::new();
        while behind.halted().is_none() {
            let unit = behind.units();
            let refused = |e: StepError| InputsError::Refused { seq, unit, reason: e.to_string() };
            let report;
            (ahead, report) = self.lead.step(ahead, input).map_err(refused)?;
            let kind = if report.drain { "drain".to_owned() } else { snake(&format!("{:?}", report.phase)) };
            let wanted = match &self.selection {
                Selection::At(left) | Selection::Sampled(left) => left.contains(&(seq, unit)),
                Selection::EachKind => !self.kinds.contains(&kind),
            };
            let mut stated = None;
            if wanted && self.whole.protocol_version() >= ProtocolVersion::V116 {
                let root = B256::from(self.whole.state_root());
                let whole = &self.whole;
                let returned = report.restored.and_then(|_| whole.return_state(&behind));
                let (stood, builder) = match &returned {
                    Some(point) => (point, Builder::returning(point, root)),
                    None => (whole, Builder::new(whole)),
                };
                match give(stood, &builder, (&behind, input, &report.reads), Binding { step: unit, ..binding }, &kind)?
                {
                    Ok((step, post)) => {
                        stated = Some(post);
                        given.push(step);
                        match &mut self.selection {
                            Selection::At(left) | Selection::Sampled(left) => {
                                left.remove(&(seq, unit));
                            }
                            Selection::EachKind => {
                                self.kinds.insert(kind);
                            }
                        }
                    }
                    // Each kind's first unit is the first the step proves. A unit the step rejects waits for a later
                    // unit of its kind, and a sample passes it over.
                    Err(WitnessError::Custody | WitnessError::Activation)
                        if !matches!(self.selection, Selection::At(_)) => {}
                    Err(e) => return Err(InputsError::Unproved { seq, unit, kind, reason: e.to_string() }),
                }
            }
            behind = self.whole.step(behind, input).map_err(refused)?.0;
            if let Some(post) = stated {
                let after = Claim { root: B256::from(self.whole.state_root()), continuation: behind.hash() };
                if post != after {
                    return Err(InputsError::Diverged { seq, unit });
                }
            }
        }
        given.extend(self.halted(&behind, input, binding)?);
        Ok(given)
    }

    /// The inputs of the steps named past the command's HALT, each the identity from the halted continuation `behind`.
    /// Error cases:
    /// - a step from HALT is refused, or reaches another claim than the one it starts from
    fn halted(
        &mut self,
        behind: &Continuation,
        input: &CommandInput,
        binding: Binding,
    ) -> Result<Vec<StepInput>, InputsError> {
        let Selection::At(left) = &mut self.selection else { return Ok(Vec::new()) };
        let seq = input.sequenced().seq;
        let named: Vec<u64> = left.range((seq, behind.units())..=(seq, u64::MAX)).map(|(_, unit)| *unit).collect();
        let mut given = Vec::new();
        for unit in named {
            let refused = |e: StepError| InputsError::Refused { seq, unit, reason: e.to_string() };
            let (_, report) = self.lead.step(behind.clone(), input).map_err(refused)?;
            let pre = Claim { root: B256::from(self.whole.state_root()), continuation: behind.hash() };
            let builder = Builder::new(&self.whole);
            let unproved =
                |e: WitnessError| InputsError::Unproved { seq, unit, kind: HALTED.into(), reason: e.to_string() };
            let (step, post) =
                give(&self.whole, &builder, (behind, input, &report.reads), Binding { step: unit, ..binding }, HALTED)?
                    .map_err(unproved)?;
            if post != pre {
                return Err(InputsError::Diverged { seq, unit });
            }
            given.push(step);
            left.remove(&(seq, unit));
        }
        Ok(given)
    }

    /// Ends the replay.
    /// Error cases:
    /// - a micro-step `At` named that the log did not hold, or held under a version before `V116`, which gives none
    pub fn finish(self) -> Result<(), InputsError> {
        match self.selection {
            Selection::At(left) if !left.is_empty() => Err(InputsError::NotFound(left)),
            _ => Ok(()),
        }
    }
}

/// The input of the unit `continuation` runs next of the command `input` holds, from `builder`, over `stood`, for the
/// list an honest side posts from the unit's `reads`, under `binding`, with its statement and the claim after it; or
/// why the witness's step refused it.
/// Error cases:
/// - the guest refuses an input its step proves (`run`)
fn give(
    stood: &Engine,
    builder: &Builder<'_>,
    (continuation, input, reads): (&Continuation, &CommandInput, &UnitReads),
    binding: Binding,
    kind: &str,
) -> Result<Result<(StepInput, Claim), WitnessError>, InputsError> {
    let (seq, unit) = (input.sequenced().seq, binding.step);
    let (list, keep) = honest_lists(stood, input.sequenced().ts, reads);
    let witness = match builder.prove(continuation, input, [list, Vec::new()], keep) {
        Ok((witness, _)) => witness,
        Err(e) => return Ok(Err(e)),
    };
    let bytes = GuestInput::new(binding, &witness, input).encode();
    let unproved = |e: GuestError| InputsError::Unproved { seq, unit, kind: kind.into(), reason: e.to_string() };
    let statement = run(&bytes).map_err(unproved)?;
    let step = StepInput { seq, unit, kind: kind.into(), input: bytes, statement: statement.encode() };
    Ok(Ok((step, statement.post)))
}

/// `CamelCase` in snake case.
fn snake(name: &str) -> String {
    name.chars().enumerate().fold(String::new(), |mut out, (at, c)| {
        if c.is_ascii_uppercase() && at > 0 {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
        out
    })
}
