//! The step a release's zkVM guest proves for a replay dispute: one micro-step of a disputed command, run from its
//! witness (`witness`) with the lists each side posted, and the statement a proof of it makes public.
//!
//! The guest program (`guest/program`) reads a `GuestInput`, runs `run` and commits the `Statement`'s encoding; a side
//! of a dispute runs the same natively to know what its proof will say. The statement names what the dispute names of
//! the step (`Binding`: the deployment, the game, the checkpoint's release and the step's index), the command's input
//! commitment I, the claims before and after the step, the hash of each side's list as posted and each list's weight
//! once closed over families. The program hash a release records selects the guest, so a proof is of the release's
//! own code; the statement's release is the one the disputed checkpoint binds.
//!
//! The guest refuses, proving nothing: an input that does not decode; a pre-state or a command naming a protocol
//! version its build does not know, which is any version newer than its `ProtocolVersion::LATEST`, an activation's
//! target included (`GuestError::VersionAhead`); a step index other than the units the claim before it counts; and
//! whatever the witness's step refuses, as a pre-state before `V116`.

mod inputs;
mod statement;
mod version;
pub use inputs::{Inputs, InputsError, Selection, StepInput};
pub use statement::Statement;

use alloy_primitives::{Address, B256, keccak256};
use serde::{Deserialize, Serialize};

use crate::command::Sequenced;
use crate::machine::{CommandInput, Continuation};
use crate::protocol::ProtocolVersion;
use crate::witness::{Listed, Witness, WitnessError};

/// What a dispute names of the step it proves, which the guest passes into its statement unchanged but for the step
/// index, which it holds to the claim before the step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    /// The chain the vault is on.
    pub chain_id: u64,
    /// The vault whose log the disputed checkpoint is of.
    pub vault: Address,
    /// The dispute game the proof is for.
    pub game: Address,
    /// The release the disputed checkpoint binds, whose guest the game selects.
    pub release: B256,
    /// The step's index in the command's trace: the transition from the state after `step` units.
    pub step: u64,
}

/// What the guest reads: the binding, each side's list as it posted it, the step's witness and the disputed command's
/// input, its canonical encoding and its seal's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestInput {
    pub binding: Binding,
    /// Each side's list as posted: the JSON of its `Listed` entries, or bytes that do not decode as such, which list
    /// nothing, as a side that posts nothing lists nothing.
    pub lists: [Vec<u8>; 2],
    /// The command's canonical `Sequenced` encoding.
    pub command: Vec<u8>,
    /// The canonical encoding of the command's seal, for a sealed command.
    pub seal: Option<Vec<u8>>,
    /// The step's witness (`Witness::encode`), whose own lists the posted ones replace.
    pub witness: Vec<u8>,
}

/// Why the guest refused its input.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum GuestError {
    #[error("the guest's input does not decode: {0}")]
    Malformed(String),
    #[error("the step names protocol {found}, newer than this guest's latest, {latest:?}")]
    VersionAhead { found: String, latest: ProtocolVersion },
    #[error("the claim before the step has taken {units} units, so it is not step {step}")]
    StepIndex { step: u64, units: u64 },
    #[error(transparent)]
    Witness(#[from] WitnessError),
}

impl GuestInput {
    /// The input of the step `witness` proves of the command `input` holds, under `binding`, the lists as the witness
    /// names them, each encoded as a side posts it.
    pub fn new(binding: Binding, witness: &Witness, input: &CommandInput) -> Self {
        // A list is a vector of plain enums of strings and addresses.
        let lists = witness.lists().clone().map(|list| serde_json::to_vec(&list).expect("a list encodes"));
        Self {
            binding,
            lists,
            command: input.bytes().to_vec(),
            seal: input.seal().map(<[u8]>::to_vec),
            witness: witness.encode(),
        }
    }

    /// The input as bytes: the binding's fixed fields, then each list, the command and the seal after its length as a
    /// little-endian `u64`, the seal's after a byte saying whether there is one, then the witness.
    pub fn encode(&self) -> Vec<u8> {
        let Binding { chain_id, vault, game, release, step } = self.binding;
        let parts = self.lists[0].len() + self.lists[1].len() + self.command.len() + self.witness.len();
        let mut out = Vec::with_capacity(parts + 256);
        out.extend_from_slice(&chain_id.to_le_bytes());
        out.extend_from_slice(vault.as_slice());
        out.extend_from_slice(game.as_slice());
        out.extend_from_slice(release.as_slice());
        out.extend_from_slice(&step.to_le_bytes());
        for part in [&self.lists[0], &self.lists[1], &self.command] {
            out.extend_from_slice(&(part.len() as u64).to_le_bytes());
            out.extend_from_slice(part);
        }
        match &self.seal {
            Some(seal) => {
                out.push(1);
                out.extend_from_slice(&(seal.len() as u64).to_le_bytes());
                out.extend_from_slice(seal);
            }
            None => out.push(0),
        }
        out.extend_from_slice(&self.witness);
        out
    }

    /// An input from its encoding.
    /// Error cases:
    /// - as `Parts::read`
    pub fn decode(bytes: &[u8]) -> Result<Self, GuestError> {
        let Parts { binding, lists, command, seal, witness } = Parts::read(bytes)?;
        let lists = lists.map(<[u8]>::to_vec);
        Ok(Self {
            binding,
            lists,
            command: command.to_vec(),
            seal: seal.map(<[u8]>::to_vec),
            witness: witness.to_vec(),
        })
    }
}

/// An input's parts, borrowed from its encoding, so the guest copies none of them.
struct Parts<'a> {
    binding: Binding,
    lists: [&'a [u8]; 2],
    command: &'a [u8],
    seal: Option<&'a [u8]>,
    witness: &'a [u8],
}

impl<'a> Parts<'a> {
    /// The parts of the input `bytes` encodes (`GuestInput::encode`).
    /// Error cases:
    /// - bytes shorter than the binding, a length running past the bytes, or a seal flag other than 0 or 1
    fn read(bytes: &'a [u8]) -> Result<Self, GuestError> {
        let mut reader = Reader { bytes, at: 0 };
        let chain_id = u64::from_le_bytes(reader.array()?);
        let vault = Address::from(reader.array::<20>()?);
        let game = Address::from(reader.array::<20>()?);
        let release = B256::from(reader.array::<32>()?);
        let step = u64::from_le_bytes(reader.array()?);
        let lists = [reader.part()?, reader.part()?];
        let command = reader.part()?;
        let seal = match reader.array::<1>()? {
            [0] => None,
            [1] => Some(reader.part()?),
            _ => return Err(GuestError::Malformed("the seal's flag".into())),
        };
        let binding = Binding { chain_id, vault, game, release, step };
        Ok(Self { binding, lists, command, seal, witness: &bytes[reader.at..] })
    }
}

/// Runs the guest on its input's encoding: the witness's step with the posted lists, from the claim the witness names,
/// and the statement a proof of it makes public.
/// Error cases:
/// - the input, its command or its witness does not decode, or names a protocol version this build does not know
/// - the step index is not the units the claim before the step counts, or, from HALT, fewer
/// - the step refuses its witness (`Witness::step`)
pub fn run(bytes: &[u8]) -> Result<Statement, GuestError> {
    let Parts { binding, lists, command, seal, witness } = Parts::read(bytes)?;
    let sequenced: Sequenced = serde_json::from_slice(command).map_err(version::refusal)?;
    let input = CommandInput::new(sequenced, seal.map(<[u8]>::to_vec));
    let mut witness = Witness::decode(witness)?;
    check_step(&binding, &witness.continuation)?;
    let list_hashes = lists.map(keccak256);
    witness.lists = lists.map(posted_list);
    let pre = witness.claim();
    let outcome = witness.step(&input).map_err(|e| match e {
        WitnessError::Malformed(reason) => version::refusal(reason),
        other => GuestError::Witness(other),
    })?;
    Ok(Statement {
        binding,
        input: input.commitment(),
        pre,
        post: outcome.claim,
        lists: list_hashes,
        weights: outcome.weights,
    })
}

/// The entries a side's posted list names: none for bytes that do not decode as a list.
fn posted_list(posted: &[u8]) -> Vec<Listed> {
    serde_json::from_slice(posted).unwrap_or_default()
}

/// Holds the binding's step index to the claim before the step: the units it has taken, or from HALT, whose steps are
/// each the identity, no more than the index.
/// Error cases:
/// - another index
fn check_step(binding: &Binding, continuation: &Continuation) -> Result<(), GuestError> {
    let (step, units) = (binding.step, continuation.units());
    let matches = if continuation.halted().is_some() { units <= step } else { units == step };
    if matches { Ok(()) } else { Err(GuestError::StepIndex { step, units }) }
}

/// Reads an encoding's parts in order.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    /// The next `N` bytes.
    /// Error cases:
    /// - fewer than `N` bytes left
    fn array<const N: usize>(&mut self) -> Result<[u8; N], GuestError> {
        let end = self.at.checked_add(N).filter(|end| *end <= self.bytes.len());
        let end = end.ok_or_else(|| GuestError::Malformed("the input ends early".into()))?;
        let out = self.bytes[self.at..end].try_into().expect("N bytes");
        self.at = end;
        Ok(out)
    }

    /// The next part: a little-endian `u64` length, then that many bytes.
    /// Error cases:
    /// - a length running past the bytes
    fn part(&mut self) -> Result<&'a [u8], GuestError> {
        let len = usize::try_from(u64::from_le_bytes(self.array()?))
            .map_err(|_| GuestError::Malformed("a part's length".into()))?;
        let end = self.at.checked_add(len).filter(|end| *end <= self.bytes.len());
        let end = end.ok_or_else(|| GuestError::Malformed("a part runs past the input".into()))?;
        let part = &self.bytes[self.at..end];
        self.at = end;
        Ok(part)
    }
}

#[cfg(test)]
mod tests;
