//! What makes a checkpoint the vault accepted provably wrong about its input counters, as `InputProof` judges it
//! (`contracts/src/InputProof.sol`), and the calls and commitments its proofs take. A checkpoint is judged by the
//! counters the copy holds at its seq, once its stored digest is the copy's there: for each source the proof resolves
//! to a contract that counts, a count past the contract's or a hash other than the contract's after that many is a
//! mismatch; else, the contract's first event the checkpoint leaves out, emitted more than the allowed lag before its
//! stamp, makes it stale; and a count below the one of the checkpoint judged before it under the same signer epoch,
//! turn and position, whichever source, is a fall. A source the engine does not count is count and hash zero.

use std::collections::BTreeMap;

use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::sol_types::{SolCall, SolValue};
use engine_core::inputs::{InputCounter, InputSource};
use serde::{Deserialize, Serialize};

use crate::watch::inputs::abi;

/// The sources a checkpoint counts, in the digest's order.
pub(crate) const SOURCES: usize = InputSource::ALL.len();

/// A checkpoint the vault accepted, as a proof reads it: its seq and root, the signer epoch, turn and position it was
/// signed under, its stamp in milliseconds and stored inputs digest, and the counters the copy holds at its seq, the
/// digest's preimage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Counted {
    pub seq: u64,
    pub root: B256,
    pub epoch: u64,
    pub turn: u64,
    pub position: u16,
    pub stamp: u64,
    pub inputs: B256,
    pub counters: [InputCounter; SOURCES],
}

/// The kinds of proof, as `InputProof.Kind` numbers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    Mismatch,
    Below,
    Stale,
}

/// What a proof names beyond the checkpoint and the source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Proof {
    Mismatch,
    /// The checkpoint judged before it under the same signer epoch, turn and position, which counts more.
    Below {
        earlier: Box<Counted>,
    },
    /// The index, from one, of the source's first event the checkpoint leaves out.
    Stale {
        index: u64,
    },
}

/// A provable fault: the checkpoint, the source, in the digest's order, the proof and what the contract showed, in
/// words, for the page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InputFault {
    pub checkpoint: Counted,
    pub source: u8,
    pub proof: Proof,
    pub why: String,
}

/// What a voted read shows of one source: the contract it resolves to, how many events it has counted, and the hashes
/// after and the times of the events a judgment needs, by index.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Shown {
    pub contract: Address,
    pub count: u64,
    pub hashes: BTreeMap<u64, B256>,
    pub times: BTreeMap<u64, u64>,
}

impl Kind {
    /// Its name, as the alerts give it.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Kind::Mismatch => "mismatch",
            Kind::Below => "below",
            Kind::Stale => "stale",
        }
    }

    /// `InputProof.Kind`'s number for it.
    fn code(self) -> u8 {
        match self {
            Kind::Mismatch => 0,
            Kind::Below => 1,
            Kind::Stale => 2,
        }
    }
}

impl Counted {
    /// The assignment it was signed under: its signer epoch, turn and position.
    pub(crate) fn assignment(&self) -> (u64, u64, u16) {
        (self.epoch, self.turn, self.position)
    }

    /// Whether a proof of it can pay: a checkpoint of turn zero names no member.
    pub(crate) fn pays(&self) -> bool {
        self.turn != 0
    }
}

impl InputFault {
    /// The proof's kind.
    pub(crate) fn kind(&self) -> Kind {
        match self.proof {
            Proof::Mismatch => Kind::Mismatch,
            Proof::Below { .. } => Kind::Below,
            Proof::Stale { .. } => Kind::Stale,
        }
    }

    /// The source's name, as the alerts give it.
    pub(crate) fn source_name(&self) -> &'static str {
        source_name(self.source)
    }

    /// The checkpoints the proof reads, its own last.
    pub(crate) fn checkpoints(&self) -> Vec<&Counted> {
        match &self.proof {
            Proof::Below { earlier } => vec![earlier, &self.checkpoint],
            _ => vec![&self.checkpoint],
        }
    }

    /// The calldata of the proof, paying `recipient`.
    pub(crate) fn call(&self, recipient: Address) -> Vec<u8> {
        let c = &self.checkpoint;
        let (seq, epoch, counters, source) = (c.seq, c.epoch, abi_counters(&c.counters), self.source);
        match &self.proof {
            Proof::Mismatch => abi::proveMismatchCall { seq, epoch, counters, source, recipient }.abi_encode(),
            Proof::Below { earlier } => abi::proveBelowCall {
                seq,
                epoch,
                counters,
                earlier: earlier.seq,
                earlierCounters: abi_counters(&earlier.counters),
                source,
                recipient,
            }
            .abi_encode(),
            Proof::Stale { index } => {
                abi::proveStaleCall { seq, epoch, counters, source, index: *index, recipient }.abi_encode()
            }
        }
    }

    /// The fault's identity: its proof's calldata naming no recipient.
    pub(crate) fn id(&self) -> B256 {
        keccak256(self.call(Address::ZERO))
    }

    /// The commitment `InputProof`'s commitment view of the proof's kind gives for `recipient`: the keccak-256 of the
    /// proof's own hash and the recipient, which names nothing of the proof. Computed here, so no provider sees the
    /// proof before its commitment lands.
    pub(crate) fn commitment(&self, recipient: Address) -> B256 {
        let c = &self.checkpoint;
        // `uint8` values encode as the words a `uint256` of the same value does.
        let (code, source) = (U256::from(self.kind().code()), U256::from(self.source));
        let counters = abi_counters(&c.counters);
        let proof = match &self.proof {
            Proof::Mismatch => (code, c.seq, c.epoch, counters, source).abi_encode_params(),
            Proof::Below { earlier } => {
                let earlier_counters = abi_counters(&earlier.counters);
                (code, c.seq, c.epoch, counters, earlier.seq, earlier_counters, source).abi_encode_params()
            }
            Proof::Stale { index } => (code, c.seq, c.epoch, counters, source, *index).abi_encode_params(),
        };
        keccak256((keccak256(proof), recipient).abi_encode_params())
    }
}

/// A source's name, as the alerts give it: the engine's own for it.
pub(crate) fn source_name(source: u8) -> &'static str {
    match InputSource::ALL.get(usize::from(source)) {
        Some(InputSource::Vault) => "vault",
        Some(InputSource::Staking) => "staking",
        Some(InputSource::Registry) => "registry",
        Some(InputSource::Schedule) => "schedule",
        Some(InputSource::Vote) => "vote",
        Some(InputSource::FaultProof) => "fault_proof",
        None => "unknown",
    }
}

/// `counters` as `InputProof` takes them.
fn abi_counters(counters: &[InputCounter; SOURCES]) -> [abi::InputCounter; SOURCES] {
    counters.map(|counter| abi::InputCounter { count: counter.count, hash: counter.hash })
}

/// What a judgment of a checkpoint counting `claimed` of a source that shows `count` reads of it: the hash after the
/// checkpoint's count, where the source has emitted that many and they are some, and the time of the first event it
/// leaves out, where the source has emitted it.
pub(crate) fn needs(claimed: InputCounter, count: u64) -> (Option<u64>, Option<u64>) {
    if claimed.count > count {
        return (None, None);
    }
    let hash = (claimed.count > 0).then_some(claimed.count);
    let time = (claimed.count < count).then(|| claimed.count + 1);
    (hash, time)
}

/// The faults `checkpoint` shows against `sources`, each source's as a voted read shows it, none where the input proof
/// resolves it to no contract that counts, with `lag` the allowed lag in seconds, and against `earlier`, the checkpoint
/// judged before it under the same signer epoch, turn and position: per source a mismatch, or else a stale count, and a
/// fall. A hash or time a read did not give leaves the source unjudged.
pub(crate) fn faults(
    checkpoint: &Counted,
    earlier: Option<&Counted>,
    sources: &[Option<Shown>; SOURCES],
    lag: u64,
) -> Vec<InputFault> {
    let mut found = Vec::new();
    let stamp = checkpoint.stamp / 1_000;
    for (source, shown) in (0u8..).zip(sources) {
        let claimed = checkpoint.counters[usize::from(source)];
        let name = source_name(source);
        let fault = |proof, why| InputFault { checkpoint: checkpoint.clone(), source, proof, why };
        if let Some(shown) = shown {
            let contract = shown.contract;
            let hash = if claimed.count == 0 { Some(B256::ZERO) } else { shown.hashes.get(&claimed.count).copied() };
            if claimed.count > shown.count {
                let why = format!(
                    "it counts {} of the {name} source's events, and {contract} has emitted {}",
                    claimed.count, shown.count
                );
                found.push(fault(Proof::Mismatch, why));
            } else if let Some(hash) = hash.filter(|hash| *hash != claimed.hash) {
                let why = format!(
                    "its hash after {} of the {name} source's events is {}, and {contract}'s is {hash}",
                    claimed.count, claimed.hash
                );
                found.push(fault(Proof::Mismatch, why));
            } else if let Some(index) = (claimed.count < shown.count).then(|| claimed.count + 1)
                && let Some(time) = shown.times.get(&index).copied()
                && hash.is_some()
                && time.saturating_add(lag) < stamp
            {
                let why = format!(
                    "it counts {} of the {name} source's events, and {contract} emitted event {index} at {time} s, \
                     more than the allowed lag of {lag} s before the checkpoint's stamp at {stamp} s",
                    claimed.count
                );
                found.push(fault(Proof::Stale { index }, why));
            }
        }
        let before = earlier.filter(|earlier| {
            earlier.seq < checkpoint.seq
                && earlier.assignment() == checkpoint.assignment()
                && claimed.count < earlier.counters[usize::from(source)].count
        });
        if let Some(earlier) = before {
            let why = format!(
                "it counts {} of the {name} source's events, fewer than the {} checkpoint {} of the same signer epoch, \
                 turn and position counts",
                claimed.count,
                earlier.counters[usize::from(source)].count,
                earlier.seq
            );
            found.push(fault(Proof::Below { earlier: Box::new(earlier.clone()) }, why));
        }
    }
    found
}
