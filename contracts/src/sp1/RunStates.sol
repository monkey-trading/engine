// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {BasefoldQueries} from "./BasefoldQueries.sol";

/// @title RunStates
/// @notice What a run carries from one phase of the transcript to the next, each phase's state ABI-encoded: the
///         challenger, packed (`Challenger.pack`), and what the later phases read. Data a later phase reads again
///         from the proof travels as its keccak-256, and the part that reads it gives it again.
library RunStates {
    /// @notice The GKR proof's layers, from layer `round`.
    struct Gkr {
        uint256[4] challenger;
        uint256 preprocessedCommitment;
        uint256 mainCommitment;
        uint256[] heights;
        bytes32 publicValuesHash;
        uint256 alpha;
        uint256[] betaSeed;
        uint256[] point;
        uint256 numerator;
        uint256 denominator;
        uint256 round;
    }

    /// @notice The zerocheck.
    struct Zerocheck {
        uint256[4] challenger;
        uint256 preprocessedCommitment;
        uint256 mainCommitment;
        uint256[] heights;
        bytes32 publicValuesHash;
        uint256[] gkrPoint;
        bytes32 gkrOpeningsHash;
    }

    /// @notice The jagged commitment's check.
    struct Jagged {
        uint256[4] challenger;
        uint256 preprocessedCommitment;
        uint256 mainCommitment;
        uint256[] heights;
        uint256[] zerocheckPoint;
        bytes32 openingsHash;
    }

    /// @notice The dense commitment's check up to its queries.
    struct Basefold {
        uint256[4] challenger;
        uint256[] originalCommitments;
        uint256[] totalAreas;
        uint256[] point;
        uint256 expectedEval;
    }

    /// @notice The queries: their terms and indices, and the challenger as the transcript left it, which no query
    ///         reads but a test holds to SP1's.
    struct Queries {
        BasefoldQueries.Terms terms;
        uint256[] indices;
        uint256[4] challenger;
    }
}
