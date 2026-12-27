//! The guest's inputs for a log's micro-steps, as a side of a dispute builds them from its own replay: one engine runs
//! each unit for the reads an honest side lists (`witness::honest_lists`), the other builds the unit's witness from its
//! state before the unit and runs it whole, so each input's statement must reach the claim uninterrupted execution
//! reaches. The caller reads its log and writes what this gives; nothing here does IO.

use std::collections::BTreeSet;

use alloy_primitives::B256;

use crate::engine::Engine;
use crate::guest::{Binding, GuestInput, run};
use crate::machine::{Claim, CommandInput, Continuation};
use crate::protocol::ProtocolVersion;
use crate::witness::{Builder, WitnessError, honest_lists};

/// Which micro-steps to give inputs for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    /// These, each a (seq, unit) pair, the unit counted from the command's first.
    At(BTreeSet<(u64, u64)>),
    /// The first micro-step from `V116` on of each kind: a drain unit's, or its phase's.
    EachKind,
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
    /// - a unit is refused, or a named one is under a version before `V116` or one the step refuses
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
            let refused = |e: crate::machine::StepError| InputsError::Refused { seq, unit, reason: e.to_string() };
            let report;
            (ahead, report) = self.lead.step(ahead, input).map_err(refused)?;
            let kind = if report.drain { "drain".to_owned() } else { snake(&format!("{:?}", report.phase)) };
            let wanted = match &self.selection {
                Selection::At(left) => left.contains(&(seq, unit)),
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
                let (list, keep) = honest_lists(stood, ts, &report.reads);
                let unproved = |reason: String| InputsError::Unproved { seq, unit, kind: kind.clone(), reason };
                match builder.prove(&behind, input, [list, Vec::new()], keep) {
                    Ok((witness, _)) => {
                        let bytes = GuestInput::new(Binding { step: unit, ..binding }, &witness, input).encode();
                        let statement = run(&bytes).map_err(|e| unproved(e.to_string()))?;
                        stated = Some(statement.post);
                        given.push(StepInput {
                            seq,
                            unit,
                            kind: kind.clone(),
                            input: bytes,
                            statement: statement.encode(),
                        });
                        match &mut self.selection {
                            Selection::At(left) => {
                                left.remove(&(seq, unit));
                            }
                            Selection::EachKind => {
                                self.kinds.insert(kind);
                            }
                        }
                    }
                    // Each kind's first unit is the first the step proves: a custody change and an activation's walk
                    // wait for a later unit of their kind.
                    Err(WitnessError::Custody | WitnessError::Activation) if self.selection == Selection::EachKind => {}
                    Err(e) => return Err(unproved(e.to_string())),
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
        Ok(given)
    }

    /// Ends the replay.
    /// Error cases:
    /// - a named micro-step the log did not hold
    pub fn finish(self) -> Result<(), InputsError> {
        match self.selection {
            Selection::At(left) if !left.is_empty() => Err(InputsError::NotFound(left)),
            _ => Ok(()),
        }
    }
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
