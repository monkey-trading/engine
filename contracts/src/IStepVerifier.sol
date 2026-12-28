// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

/// @title IStepVerifier
/// @notice A verifier of replay dispute step proofs: a zero-knowledge proof that a release's guest program, run on one
/// micro-step of a disputed command, committed the public values `StepStatement` encodes. Verifying one proof takes
/// many transactions, so it runs as a session: `ReplayDispute` opens it, binding the program and the public values,
/// whoever proves feeds the proof to the verifier across its transactions, and the game reads whether it verified.
/// @notice A session keeps the verifier it was opened with: the game records the verifier with each session, so a
/// verifier its timelock names later never decides a session opened under an earlier one.
interface IStepVerifier {
    /// @notice Opens a session that verifies a proof that `program` committed `publicValues`, the ABI encoding of a
    /// `StepStatement`. Only the caller's own sessions are its to read.
    /// @return session The session's id.
    function open(bytes32 program, bytes calldata publicValues) external returns (uint256 session);

    /// @notice Whether `session` has verified its proof in full.
    function verified(uint256 session) external view returns (bool);
}

/// @notice What a step's proof makes public, `abi.encode`d in this order, 18 words: the deployment, game, release and
/// step it is of; the disputed command's input commitment I (`inputSeal` the keccak hash of the seal's encoding); the
/// claim before the step and the claim after it; the keccak hash of the list the defender posted and of the one the
/// challenger posted, each of no bytes for a side that posted none, and each list's weight once closed over account
/// families; HALT's digest d when the continuation after the step is halted, zero otherwise; and whether the bytes I
/// commits are not the canonical encoding of a command at the seq and stamp the claim before the step names, in which
/// case the claim after it, d and the weights are zero.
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
