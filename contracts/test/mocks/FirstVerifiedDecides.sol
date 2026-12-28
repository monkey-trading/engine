// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IStepVerifier} from "../../src/IStepVerifier.sol";

/// @notice A stand-in for the replay dispute game's proofs contract, for the verifier's tests and its development
///         scenario: it opens sessions for one step's proof as the game does, any number at once, and the first
///         session that has verified decides; a later one is refused.
contract FirstVerifiedDecides {
    IStepVerifier public immutable verifier;
    bytes32 public immutable program;
    /// @notice The session that decided; zero until one does.
    uint256 public decidedBy;
    mapping(uint256 session => bool) public opened;

    event SessionOpened(uint256 indexed session);
    event Decided(uint256 indexed session);

    error AlreadyDecided(uint256 session);
    error NotVerified(uint256 session);
    error NotOpened(uint256 session);

    constructor(IStepVerifier verifier_, bytes32 program_) {
        verifier = verifier_;
        program = program_;
    }

    function openSession(bytes calldata statement) external returns (uint256 session) {
        session = verifier.open(program, statement);
        opened[session] = true;
        emit SessionOpened(session);
    }

    function decide(uint256 session) external {
        if (!opened[session]) revert NotOpened(session);
        if (decidedBy != 0) revert AlreadyDecided(decidedBy);
        if (!verifier.verified(session)) revert NotVerified(session);
        decidedBy = session;
        emit Decided(session);
    }
}
