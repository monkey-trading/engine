// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

/// @title ICompressConstraints
/// @notice An evaluator of compress machine chips' constraints (`generated/CompressConstraints.sol`): a chip's
///         constraints at an opened row, folded by a challenge as SP1's `VerifierConstraintFolder` folds them.
interface ICompressConstraints {
    error UnknownChip(uint256 chip);

    /// @notice Chip `chip`'s constraints at the row whose main and preprocessed columns are `main` and
    ///         `preprocessed`, with the proof's public values, folded by `alpha`. Reverts `UnknownChip` for a chip
    ///         another evaluator holds.
    function fold(
        uint256 chip,
        uint256[] calldata main,
        uint256[] calldata preprocessed,
        uint256[] calldata publicValues,
        uint256 alpha
    ) external pure returns (uint256);
}
