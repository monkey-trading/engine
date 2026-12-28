// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Challenger} from "./Challenger.sol";
import {ProofReader} from "./ProofReader.sol";
import {CompressShape} from "./generated/CompressShape.sol";

/// @title Openings
/// @notice Every chip's opened columns, main and preprocessed, at one point: the GKR proof's trace evaluations
///         (`LogUpEvaluations::chip_openings`) or the zerocheck's opened values (`ShardOpenedValues`). Their keccak-256
///         carries them from the transaction that observes them to those that read them again.
/// @notice Layout, chip by chip in `CompressShape`'s order. The GKR proof's: an 8-bit name length and the name, an
///         8-bit flag that the chip has preprocessed evaluations and, if set, a 32-bit count and them, then a 32-bit
///         count of main evaluations and them. The zerocheck's, whose names and heights the header read: a 32-bit
///         count of preprocessed values and them, then a 32-bit count of main values and them.
library Openings {
    using ProofReader for ProofReader.Reader;
    using Challenger for Challenger.State;

    struct Chips {
        uint256[][] main;
        uint256[][] preprocessed;
        /// Whether the GKR proof gives the chip's preprocessed evaluations; the zerocheck's always does.
        bool[] hasPreprocessed;
    }

    error InvalidShape();

    /// @notice Reads every chip's openings in the GKR proof's layout (`gkr`) or the zerocheck's, holding each to its
    ///         chip's name and widths.
    function read(ProofReader.Reader memory r, bool gkr) internal pure returns (Chips memory o) {
        uint256 n = CompressShape.NUM_CHIPS;
        o.main = new uint256[][](n);
        o.preprocessed = new uint256[][](n);
        o.hasPreprocessed = new bool[](n);
        for (uint256 i = 0; i < n; ++i) {
            (uint256 mainWidth, uint256 preprocessedWidth) = CompressShape.widths(i);
            if (gkr) {
                bytes memory name = new bytes(r.u8());
                for (uint256 j = 0; j < name.length; ++j) {
                    name[j] = bytes1(uint8(r.u8()));
                }
                if (keccak256(name) != keccak256(CompressShape.name(i))) revert InvalidShape();
                // A chip with preprocessed columns has their evaluations.
                o.hasPreprocessed[i] = r.u8() != 0;
                if (!o.hasPreprocessed[i] && preprocessedWidth != 0) revert InvalidShape();
                o.preprocessed[i] = o.hasPreprocessed[i] ? r.exts(r.u32()) : new uint256[](0);
            } else {
                o.hasPreprocessed[i] = true;
                o.preprocessed[i] = r.exts(r.u32());
            }
            if (o.preprocessed[i].length != preprocessedWidth) revert InvalidShape();
            o.main[i] = r.exts(r.u32());
            if (o.main[i].length != mainWidth) revert InvalidShape();
        }
    }

    /// @notice Observes the chip count, then each chip's preprocessed openings, when given, and its main openings,
    ///         each with its length first.
    function observe(Challenger.State memory c, Chips memory o) internal view {
        c.observe(o.main.length);
        for (uint256 i = 0; i < o.main.length; ++i) {
            if (o.hasPreprocessed[i]) _observeVariable(c, o.preprocessed[i]);
            _observeVariable(c, o.main[i]);
        }
    }

    /// @notice The keccak-256 the openings travel under.
    function hash(Chips memory o) internal pure returns (bytes32) {
        return keccak256(abi.encode(o.main, o.preprocessed, o.hasPreprocessed));
    }

    function _observeVariable(Challenger.State memory c, uint256[] memory es) private view {
        c.observe(es.length);
        for (uint256 i = 0; i < es.length; ++i) {
            c.observeExt(es[i]);
        }
    }
}
