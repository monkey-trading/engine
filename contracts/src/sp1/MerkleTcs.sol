// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IPoseidon2} from "./Challenger.sol";
import {KoalaBear} from "./KoalaBear.sol";

/// @title MerkleTcs
/// @notice `slop_merkle_tree::MerkleTreeTcs`'s check of a tensor's openings, one opened row at a time: the row's
///         sponge hash walked up its path to the tree's root, the path as long as the tree is high and the index
///         within it; and the commitment, which binds the root to the tree's height and width, the compression of
///         the root with the hash of the height and the width.
library MerkleTcs {
    error IncorrectShape();
    error RootMismatch();
    error InconsistentCommitmentShape();
    error BaseFieldOverflow();

    /// @notice Checks that `commitment` binds `root` to a tree of `logHeight` levels over rows of `width`
    ///         elements.
    function checkCommitment(IPoseidon2 hasher, uint256 commitment, uint256 root, uint256 logHeight, uint256 width)
        internal
        view
    {
        if (logHeight >= KoalaBear.P || width >= KoalaBear.P) revert BaseFieldOverflow();
        uint256[] memory shape = new uint256[](2);
        shape[0] = logHeight;
        shape[1] = width;
        if (hasher.compress(root, hasher.hash(shape)) != commitment) revert InconsistentCommitmentShape();
    }

    /// @notice Checks that `row` is the row at `index` of the tree at `root`, `siblings` its path from the leaf's
    ///         sibling up, as long as the tree is high.
    function checkRow(
        IPoseidon2 hasher,
        uint256 root,
        uint256 logHeight,
        uint256 index,
        uint256[] memory row,
        uint256[] memory siblings
    ) internal view {
        if (siblings.length != logHeight) revert IncorrectShape();
        (uint256 reached, uint256 rest) = hasher.walk(hasher.hash(row), index, siblings);
        if (reached != root) revert RootMismatch();
        if (rest != 0) revert IncorrectShape();
    }
}
