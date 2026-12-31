// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {ECDSA} from "@openzeppelin-contracts/utils/cryptography/ECDSA.sol";

import {IStepVerifier} from "../../src/IStepVerifier.sol";

/// @notice A stand-in step verifier for the tests and the development stack, until the zkVM's on-chain verifier is
/// deployed: a session verifies once `prover` signs its program and public values, which stands in for a proof, in as
/// many calls as the session asks so a test can see sessions run at once. It checks nothing a proof would; it names a
/// published development key.
contract StepVerifierStandIn is IStepVerifier {
    struct Session {
        address opener;
        bytes32 program;
        bytes32 publicValues;
        uint32 steps;
        bool verified;
    }

    /// @notice The key whose signature stands in for a proof.
    address public immutable prover;
    /// @notice The calls a session takes to verify, the last carrying the signature.
    uint32 public immutable steps;
    uint256 public sessionCount;
    mapping(uint256 session => Session) public sessions;

    event Opened(uint256 indexed session, address indexed opener, bytes32 program, bytes32 publicValues);
    event Verified(uint256 indexed session);

    error UnknownSession(uint256 session);
    error NotProver();

    constructor(address prover_, uint32 steps_) {
        prover = prover_;
        steps = steps_ == 0 ? 1 : steps_;
    }

    function open(bytes32 program, bytes calldata publicValues) external returns (uint256 session) {
        session = ++sessionCount;
        sessions[session] = Session(msg.sender, program, keccak256(publicValues), 0, false);
        emit Opened(session, msg.sender, program, keccak256(publicValues));
    }

    /// @notice Takes one call of `session`'s verification; the last needs `signature`, the prover's over
    /// `proofDigest`.
    function step(uint256 session, bytes calldata signature) external {
        Session storage s = sessions[session];
        if (s.opener == address(0)) revert UnknownSession(session);
        if (++s.steps < steps) return;
        if (ECDSA.recover(proofDigest(session), signature) != prover) revert NotProver();
        s.verified = true;
        emit Verified(session);
    }

    function verified(uint256 session) external view returns (bool) {
        return sessions[session].verified;
    }

    /// @notice What the prover signs for `session`: keccak of `engine.step-proof.stand-in.v1`, this verifier, the
    /// session, its program and its public values' hash.
    function proofDigest(uint256 session) public view returns (bytes32) {
        Session storage s = sessions[session];
        return
            keccak256(
                abi.encodePacked("engine.step-proof.stand-in.v1", address(this), session, s.program, s.publicValues)
            );
    }
}
