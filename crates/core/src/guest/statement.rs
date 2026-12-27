//! The statement a step's proof makes public, in the ABI encoding a contract reads it in.

use alloy_primitives::B256;
use alloy_sol_types::{SolValue, sol};

use crate::guest::{Binding, GuestError};
use crate::machine::{Claim, InputCommitment};

sol! {
    /// A step's statement as the guest commits it: the binding, the command's input commitment I (`inputSeal` zero
    /// for an unsealed command), the claims before and after the step, each side's list's keccak-256 as posted and
    /// its weight.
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
    /// The claim after the step.
    pub post: Claim,
    /// The keccak-256 of each side's list as posted.
    pub lists: [B256; 2],
    /// Each side's weight: the addresses its list names once closed over families, and the other keys it names.
    pub weights: [u64; 2],
}

impl Statement {
    /// The statement's ABI encoding, `abi.encode(StepStatement)`, 512 bytes.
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
            lists: [s.firstList, s.secondList],
            weights: [s.firstWeight, s.secondWeight],
        })
    }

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
        }
    }
}
