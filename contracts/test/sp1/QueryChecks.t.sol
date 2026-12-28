// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Test} from "forge-std/Test.sol";

import {BasefoldQueries} from "../../src/sp1/BasefoldQueries.sol";
import {IPoseidon2} from "../../src/sp1/Challenger.sol";
import {MerkleTcs} from "../../src/sp1/MerkleTcs.sol";
import {ProofReader} from "../../src/sp1/ProofReader.sol";

/// @notice Calls the libraries' internal checks, one that refuses at a time.
contract QueryCheckHarness {
    function checkCommitment(IPoseidon2 hasher, uint256 commitment, uint256 root, uint256 logHeight, uint256 width)
        external
        view
    {
        MerkleTcs.checkCommitment(hasher, commitment, root, logHeight, width);
    }

    function checkQuery(IPoseidon2 hasher, BasefoldQueries.Terms memory t, uint256 index, bytes calldata data)
        external
        view
    {
        ProofReader.Reader memory r = ProofReader.reader(data);
        BasefoldQueries.check(hasher, t, index, r);
    }
}

/// @notice Each check of the commitments' and the query phase's that a mutation of the fixture proof reaches only
///         after an earlier one refuses it, called on its own with every other input honest, so that only it refuses.
contract Sp1QueryChecksTest is Test {
    IPoseidon2 internal hasher;
    QueryCheckHarness internal harness;

    function setUp() public {
        hasher = IPoseidon2(deployCode("Poseidon2KoalaBear.sol:Poseidon2KoalaBear"));
        harness = new QueryCheckHarness();
    }

    /// @notice A commitment binds a tree's root to its log height and its row width, and nothing else.
    function test_aCommitmentIsHeldToItsRootLogHeightAndWidth() public {
        uint256 root = 123_456;
        uint256[] memory shape = new uint256[](2);
        (shape[0], shape[1]) = (7, 11);
        uint256 commitment = hasher.compress(root, hasher.hash(shape));
        harness.checkCommitment(hasher, commitment, root, 7, 11);
        vm.expectRevert(MerkleTcs.InconsistentCommitmentShape.selector);
        harness.checkCommitment(hasher, commitment, root + 1, 7, 11);
        vm.expectRevert(MerkleTcs.InconsistentCommitmentShape.selector);
        harness.checkCommitment(hasher, commitment, root, 8, 11);
        vm.expectRevert(MerkleTcs.InconsistentCommitmentShape.selector);
        harness.checkCommitment(hasher, commitment, root, 7, 12);
    }

    /// @notice Terms of a query with no component rounds and no FRI rounds, whose folded value is zero.
    function _bare(uint256 finalPoly) internal pure returns (BasefoldQueries.Terms memory t) {
        t.componentLogHeight = 2;
        t.logBlowup = 2;
        t.finalPoly = finalPoly;
    }

    /// @notice The query's folded value must be the final polynomial's.
    function test_aQueryFoldingToAnotherFinalPolynomialIsRefused() public {
        harness.checkQuery(hasher, _bare(0), 1, "");
        BasefoldQueries.Terms memory t = _bare(0);
        t.finalPoly = 1;
        vm.expectRevert(BasefoldQueries.QueryFinalPolyMismatch.selector);
        harness.checkQuery(hasher, t, 1, "");
    }

    /// @notice A FRI round's opened pair must hold the value folded so far, at the index's side.
    function test_aFriPairNotHoldingTheFoldedValueIsRefused() public {
        BasefoldQueries.Terms memory t = _bare(0);
        t.componentLogHeight = 3;
        t.friRoots = new uint256[](1);
        t.betas = new uint256[](1);
        // Eight elements: the pair's two extension elements, whose side at an even index is the first.
        bytes memory pair = abi.encodePacked(uint16(8), uint32(1), uint32(0), uint32(0), uint32(0));
        pair = abi.encodePacked(pair, uint32(0), uint32(0), uint32(0), uint32(0));
        vm.expectRevert(BasefoldQueries.QueryValueMismatch.selector);
        harness.checkQuery(hasher, t, 0, pair);
    }
}
