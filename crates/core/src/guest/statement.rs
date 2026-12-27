//! The statement a step's proof makes public, in the ABI encoding a contract reads it in.

use alloy_primitives::B256;
use alloy_sol_types::{SolValue, sol};

use crate::guest::{Binding, GuestError};
use crate::machine::{Claim, InputCommitment};

sol! {
    /// A step's statement as the guest commits it: the binding, the command's input commitment I (`inputSeal` zero
    /// for an unsealed command), the claims before and after the step, the defender's (first) and the challenger's
    /// (second) list's keccak-256 as posted and its weight, HALT's d when the step leaves the command halted (zero
    /// otherwise), and whether the command bytes I commits to are no canonical encoding of a command at the claim's
    /// seq and stamp, or a command the state before it cannot sequence there, which zeroes the claim after, d and the
    /// weights.
    struct StepStatement {
        uint64 chainId;
        address vault;
        address game;
        bytes32 release;
        uint64 step;
        bytes32 inputRoot;
        uint64 inputLength;
        bytes32 inputSeal;
        bytes32 preRoot;
        bytes32 preContinuation;
        bytes32 postRoot;
        bytes32 postContinuation;
        bytes32 firstList;
        bytes32 secondList;
        uint64 firstWeight;
        uint64 secondWeight;
        bytes32 postHalt;
        bool malformed;
    }
}

/// What a step's proof makes public.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Statement {
    pub binding: Binding,
    /// I, the disputed command's input commitment.
    pub input: InputCommitment,
    /// The claim the step starts from.
    pub pre: Claim,
    /// The claim after the step; zero for a malformed command.
    pub post: Claim,
    /// HALT's d, the entry's digest, when the step leaves the command halted.
    pub halt: Option<B256>,
    /// The keccak-256 of the defender's list and then the challenger's, as each posted it.
    pub lists: [B256; 2],
    /// Each side's weight: the addresses its list names once closed over families, and the other keys it names; zero
    /// for a malformed command.
    pub weights: [u64; 2],
    /// Whether the bytes I commits to are no canonical encoding of a command at the claim's seq and stamp, or a command
    /// the state before it cannot sequence there: they do not decode, encode back to other bytes, name another seq or
    /// stamp, or name one the state refuses to sequence (`StepError::Sequence`).
    pub malformed: bool,
}

impl Statement {
    /// The statement of a step whose command bytes, committed by `input`, are malformed: the claim after it, d and the
    /// weights are zero.
    pub(crate) fn malformed(binding: Binding, input: InputCommitment, pre: Claim, lists: [B256; 2]) -> Self {
        let post = Claim { root: B256::ZERO, continuation: B256::ZERO };
        Self { binding, input, pre, post, halt: None, lists, weights: [0, 0], malformed: true }
    }

    /// The statement's ABI encoding, `abi.encode(StepStatement)`, 576 bytes.
    pub fn encode(&self) -> Vec<u8> {
        self.abi().abi_encode()
    }

    /// A statement from its ABI encoding.
    /// Error cases:
    /// - bytes that are not a `StepStatement`'s ABI encoding
    pub fn decode(bytes: &[u8]) -> Result<Self, GuestError> {
        let s = StepStatement::abi_decode(bytes).map_err(|e| GuestError::Malformed(e.to_string()))?;
        let seal = (s.inputSeal != B256::ZERO).then_some(s.inputSeal);
        Ok(Self {
            binding: Binding { chain_id: s.chainId, vault: s.vault, game: s.game, release: s.release, step: s.step },
            input: InputCommitment { root: s.inputRoot, len: s.inputLength, seal },
            pre: Claim { root: s.preRoot, continuation: s.preContinuation },
            post: Claim { root: s.postRoot, continuation: s.postContinuation },
            halt: (s.postHalt != B256::ZERO).then_some(s.postHalt),
            lists: [s.firstList, s.secondList],
            weights: [s.firstWeight, s.secondWeight],
            malformed: s.malformed,
        })
    }

    /// The statement in the order and types `StepStatement` gives a contract.
    fn abi(&self) -> StepStatement {
        let Binding { chain_id, vault, game, release, step } = self.binding;
        StepStatement {
            chainId: chain_id,
            vault,
            game,
            release,
            step,
            inputRoot: self.input.root,
            inputLength: self.input.len,
            inputSeal: self.input.seal.unwrap_or_default(),
            preRoot: self.pre.root,
            preContinuation: self.pre.continuation,
            postRoot: self.post.root,
            postContinuation: self.post.continuation,
            firstList: self.lists[0],
            secondList: self.lists[1],
            firstWeight: self.weights[0],
            secondWeight: self.weights[1],
            postHalt: self.halt.unwrap_or_default(),
            malformed: self.malformed,
        }
    }
}
