//! The step a release's zkVM guest proves for a replay dispute: one micro-step of a disputed command, run from its
//! witness (`witness`) with the lists each side posted, and the statement a proof of it makes public.
//!
//! The guest program (`guest/program`) reads a `GuestInput`, runs `run_owned` and commits the `Statement`'s encoding; a side
//! of a dispute runs the same natively to know what its proof will say. The statement names what the dispute names of
//! the step (`Binding`: the deployment, the game, the checkpoint's release and the step's index), the command's input
//! commitment I, the claims before and after the step, HALT's d once the step leaves the command halted, the hash of
//! the defender's and the challenger's list as posted and each list's weight once closed over families. The program
//! hash a release records selects the guest, so a proof is of the release's own code; the statement's release is the
//! one the disputed checkpoint binds.
//!
//! Command bytes that hash to I but are no canonical encoding of a command at the claim's seq and stamp, or a canonical
//! command the state before it cannot sequence there, make a statement of their own, `malformed`, so the defender that
//! posted I loses rather than leaving the dispute inconclusive. A command naming a protocol version its build does not
//! know, any version newer than its `ProtocolVersion::LATEST`, an activation command's target included, does not decode
//! and is stated malformed with the rest, since no honest release signs a checkpoint over it. The guest refuses,
//! proving nothing: an input that does not decode; command bytes that do not hash to the I the claim's continuation
//! holds; a pre-state's `protocol_version` naming such a version (`GuestError::VersionAhead`), while a witness that
//! fails to decode elsewhere, as a continuation part way through an activation to such a version does, refuses as
//! malformed; a step index other than the units the claim before it counts; and whatever the witness's step
//! refuses, as a pre-state before `V116`.

mod inputs;
mod statement;
mod version;
pub use inputs::{Inputs, InputsError, Selection, StepInput};
pub use statement::Statement;

use std::sync::Arc;

use alloy_primitives::{Address, B256, keccak256};
use serde::{Deserialize, Serialize};

use crate::command::Sequenced;
use crate::engine::Engine;
use crate::machine::{CommandInput, Continuation, Hashed, StepError};
use crate::protocol::ProtocolVersion;
use crate::witness::{Class, Listed, Witness, WitnessError, collection_kind, leaf_key};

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
    /// The defender's list and then the challenger's, each as posted: the JSON of its `Listed` entries, or bytes that
    /// do not decode as such, which list nothing, as a side that posts nothing lists nothing.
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
    #[error("the command and seal bytes do not hash to the I the claim's continuation holds")]
    InputMismatch,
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
/// and the statement a proof of it makes public; or, for command bytes that hash to the claim's I but are no canonical
/// encoding of a command at its seq and stamp, the statement that says so.
/// Error cases: as `run_owned`.
pub fn run(bytes: &[u8]) -> Result<Statement, GuestError> {
    run_owned(bytes.to_vec())
}

/// Runs the guest on its input's encoding, in the same way as `run`. The markets' specs and quotes stay in `input`, where
/// the step reads them, and are not copied to another buffer. Each market's tail, the JSON after its quotes, is still
/// copied when the witness is decoded (`witness::markets`).
///
/// Command bytes that are no canonical encoding of a command at its seq and stamp give a statement marked malformed,
/// not an error. So does a command that names a protocol version this build does not know, and a command that the
/// state cannot sequence.
/// Error cases:
/// - the input does not decode
/// - the witness does not decode
/// - the witness's continuation does not hash to its claim's
/// - before HALT, the step index is not the number of units the claim before the step counts
/// - from HALT, the step index is less than that number
/// - the command and seal bytes do not hash to the continuation's I
/// - the state names a protocol version this build does not know (`GuestError::VersionAhead`)
/// - the step rejects its witness (`Witness::step`)
pub fn run_owned(input: Vec<u8>) -> Result<Statement, GuestError> {
    let input = Arc::new(input);
    let Parts { binding, lists, command, seal, witness: encoded } = Parts::read(&input)?;
    let mut witness = Witness::decode_at(&input, input.len() - encoded.len())?;
    if witness.continuation.hash() != witness.claim.continuation {
        return Err(WitnessError::Continuation.into());
    }
    check_step(&binding, &witness.continuation)?;
    let hashed = Hashed::of(command, seal);
    let commitment = hashed.commitment;
    if commitment != witness.continuation.input {
        return Err(GuestError::InputMismatch);
    }
    let (pre, list_hashes) = (witness.claim(), lists.map(keccak256));
    let malformed = || Statement::malformed(binding, commitment, pre, list_hashes);
    witness.lists = lists.map(posted_list);
    let Some(sequenced) = canonical(command, &witness.continuation) else {
        // A command is stated malformed only over the claim's state, proven, and one the step would take.
        taken_state(&witness)?;
        return Ok(malformed());
    };
    let input = CommandInput::encoded(sequenced, command.to_vec(), seal.map(<[u8]>::to_vec), hashed);
    let outcome = match witness.step(&input) {
        Ok(outcome) => outcome,
        // A canonical command its state cannot sequence, at a seq or a stamp `apply` refuses, is the poster's fault.
        Err(WitnessError::Step(StepError::Sequence(_))) => return Ok(malformed()),
        Err(WitnessError::Malformed(reason)) => {
            let engine = Witness::decode(encoded).map(|witness| witness.engine).unwrap_or_default();
            return Err(version::refusal::<Engine>(&engine, reason));
        }
        Err(other) => return Err(other.into()),
    };
    Ok(Statement {
        binding,
        input: commitment,
        pre,
        post: outcome.claim,
        halt: outcome.continuation.halted(),
        lists: list_hashes,
        weights: outcome.weights,
        malformed: false,
    })
}

/// The command `bytes` encode, when they are its canonical encoding and it is at the seq and stamp `continuation`
/// names; none otherwise, bytes that do not decode as a command included, one naming a protocol version past this
/// build's latest as well, which no honest release signs a checkpoint over, so such a command is the poster's fault.
fn canonical(bytes: &[u8], continuation: &Continuation) -> Option<Sequenced> {
    let sequenced: Sequenced = serde_json::from_slice(bytes).ok()?;
    // Every command is a struct of encodable fields.
    let encoded = serde_json::to_vec(&sequenced).expect("a sequenced command encodes");
    let placed = (sequenced.seq, sequenced.ts) == (continuation.seq, continuation.ts);
    (encoded == bytes && placed).then_some(sequenced)
}

/// The entries a side's posted list names that a witness can give: none for bytes that do not decode as a list, and of
/// its keys only those an honest list names (`witness::honest_lists`), a walked member (`Class::CountedWalk`) of a
/// collection that is no account's, whose leaf its own key derives. Any other key would keep any witness from proving
/// the step: one no leaf is keyed by, one of an account's entries, which a list names by the account and whose leaf a
/// witness gives only for an account its lists close over, and one whose key is a raw leaf key, as an approval's is,
/// or derives a leaf another collection's entries take (`shares_a_leaf`), which can name another collection's leaf.
/// A side computing the statement a proof makes reads a posted list through it, as the guest does.
pub fn posted_list(posted: &[u8]) -> Vec<Listed> {
    let listed: Vec<Listed> = serde_json::from_slice(posted).unwrap_or_default();
    listed
        .into_iter()
        .filter(|entry| match entry {
            Listed::Account(_) => true,
            Listed::Key { collection, key } => {
                let walked = collection_kind(collection).is_some_and(|kind| {
                    let classes = kind.classes();
                    classes.contains(&Class::CountedWalk) && !classes.contains(&Class::AccountKeyed)
                });
                walked && leaf_key(collection, key).is_some() && !shares_a_leaf(collection, key)
            }
        })
        .collect()
}

/// Returns whether `key` of `collection` derives a leaf that another collection's entries also take. A held deposit's
/// leaf key hashes its reference under kind byte 33. A queued withdrawal's leaf key hashes the 8 bytes of its request
/// seq under the same byte, so a held deposit's reference of 8 bytes can give the same key. In protocol version `V124`
/// and later, the engine rejects a custody reference of 8 bytes, so it records no new held deposit under one
/// (`bounds::input`). A log from an earlier version may still hold such a deposit, so the guest drops the key whatever
/// the version.
fn shares_a_leaf(collection: &str, key: &str) -> bool {
    collection == "held_deposits" && serde_json::from_str::<String>(key).is_ok_and(|reference| reference.len() == 8)
}

/// Refuses the witness's state before the step as the step would refuse it (`Witness::check_state`), one naming a
/// version past the latest by name (`version::refusal`), so no command is stated malformed over a state that is not
/// the claim's or that this build cannot read.
/// Error cases:
/// - the state does not decode, names a version before `V116`, is not one the step takes, or does not prove against
///   the claim's root
fn taken_state(witness: &Witness) -> Result<(), GuestError> {
    match witness.check_state() {
        Ok(()) => Ok(()),
        Err(WitnessError::Malformed(reason)) => Err(version::refusal::<Engine>(&witness.engine, reason)),
        Err(other) => Err(other.into()),
    }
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
