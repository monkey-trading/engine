// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;
import {GovernanceTest} from "./helpers/GovernanceTest.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {Vault} from "../src/Vault.sol";
import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "./mocks/MockPqVerifier.sol";
import {checkpointTerms, nextCheckpoint, signCheckpoint} from "./helpers/CheckpointSigning.sol";

contract CheckpointsTest is GovernanceTest {
    Vault private vault;
    CheckpointStore private store;
    uint256 private constant KEY = 0x1234;

    function setUp() public {
        vm.warp(1_800_000_000);
        governance = _deployGovernance();
        vault = new Vault(
            IERC20(address(1)),
            vm.addr(KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER,
            checkpointTerms(),
            new address[](0)
        );
        store = vault.checkpointStore();
    }

    function testFuzzOnlyIncreasingSignedCheckpoints(uint64 seq, bytes32 root) public {
        CheckpointStore.Checkpoint memory first = checkpoint(seq, root, false, 0, 0);
        store.postCheckpoint(first, sign(vault, first, KEY), "");
        assertEq(vault.checkpointStore().latestSeq(), seq);
        assertEq(vault.checkpointStore().latestRoot(), root);
        CheckpointStore.Checkpoint memory same = checkpoint(seq, root, true, seq, root);
        bytes memory sameSignature = sign(vault, same, KEY);
        vm.expectRevert(CheckpointStore.CheckpointNotExtended.selector);
        store.postCheckpoint(same, sameSignature, "");
        if (seq > 0) {
            CheckpointStore.Checkpoint memory lower = checkpoint(seq - 1, root, true, seq, root);
            bytes memory lowerSignature = sign(vault, lower, KEY);
            vm.expectRevert(CheckpointStore.CheckpointNotExtended.selector);
            store.postCheckpoint(lower, lowerSignature, "");
        }
        if (seq < type(uint64).max) {
            CheckpointStore.Checkpoint memory next = checkpoint(seq + 1, root, true, seq, root);
            store.postCheckpoint(next, sign(vault, next, KEY), "");
            assertEq(vault.checkpointStore().latestSeq(), seq + 1);
        }
    }

    function testSameKeyDivergentPublishersCannotBothExtendOneParent() public {
        bytes32 root = bytes32(uint256(7));
        CheckpointStore.Checkpoint memory parent = checkpoint(5, root, false, 0, 0);
        store.postCheckpoint(parent, sign(vault, parent, KEY), "");
        CheckpointStore.Checkpoint memory left = checkpoint(10, bytes32(uint256(10)), true, 5, root);
        CheckpointStore.Checkpoint memory right = checkpoint(11, bytes32(uint256(11)), true, 5, root);
        bytes memory rightSignature = sign(vault, right, KEY);
        store.postCheckpoint(left, sign(vault, left, KEY), "");
        vm.expectRevert(CheckpointStore.CheckpointParentMismatch.selector);
        store.postCheckpoint(right, rightSignature, "");
        (right.parentSeq, right.parentRoot) = (10, bytes32(uint256(10)));
        vm.expectRevert(CheckpointStore.InvalidCheckpointSigner.selector);
        store.postCheckpoint(right, rightSignature, "");
        assertEq(vault.checkpointStore().latestSeq(), 10);
        assertEq(vault.checkpointStore().latestRoot(), bytes32(uint256(10)));
    }

    function testRefusesForgedSignerAndModifiedRootOrSeq() public {
        CheckpointStore.Checkpoint memory signed = checkpoint(2, bytes32(uint256(7)), false, 0, 0);
        bytes memory signature = sign(vault, signed, KEY);
        CheckpointStore.Checkpoint memory moved = checkpoint(3, bytes32(uint256(7)), false, 0, 0);
        vm.expectRevert(CheckpointStore.InvalidCheckpointSigner.selector);
        store.postCheckpoint(moved, signature, "");
        CheckpointStore.Checkpoint memory altered = checkpoint(2, bytes32(uint256(8)), false, 0, 0);
        vm.expectRevert(CheckpointStore.InvalidCheckpointSigner.selector);
        store.postCheckpoint(altered, signature, "");
        bytes memory forged = sign(vault, signed, KEY + 1);
        vm.expectRevert(CheckpointStore.InvalidCheckpointSigner.selector);
        store.postCheckpoint(signed, forged, "");
        assertFalse(vault.checkpointStore().hasCheckpoint());
    }

    function testRefusesNoncanonicalEmptyParent() public {
        CheckpointStore.Checkpoint memory orphan = checkpoint(2, bytes32(uint256(7)), false, 1, 0);
        bytes memory signature = sign(vault, orphan, KEY);
        vm.expectRevert(CheckpointStore.CheckpointParentMismatch.selector);
        store.postCheckpoint(orphan, signature, "");
    }

    function testRefusesAnotherVaultOrChain() public {
        CheckpointStore.Checkpoint memory signed = checkpoint(2, bytes32(uint256(7)), false, 0, 0);
        bytes memory signature = sign(vault, signed, KEY);
        Vault other = new Vault(
            IERC20(address(1)),
            vm.addr(KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER,
            checkpointTerms(),
            new address[](0)
        );
        CheckpointStore otherStore = other.checkpointStore();

        vm.expectRevert(CheckpointStore.InvalidCheckpointSigner.selector);
        otherStore.postCheckpoint(signed, signature, "");
        vm.chainId(block.chainid + 1);
        vm.expectRevert(CheckpointStore.InvalidCheckpointSigner.selector);
        store.postCheckpoint(signed, signature, "");
    }

    function testRefusesZeroSignerAndUnsupportedChain() public {
        vm.expectRevert(Vault.ZeroAddress.selector);
        new Vault(
            IERC20(address(1)),
            address(0),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER,
            checkpointTerms(),
            new address[](0)
        );
        vm.chainId(uint256(type(uint64).max) + 1);
        vm.expectRevert(Vault.UnsupportedChain.selector);
        new Vault(
            IERC20(address(1)),
            address(2),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER,
            checkpointTerms(),
            new address[](0)
        );
    }

    function testRejectsMissingSignature() public {
        CheckpointStore.Checkpoint memory unsigned = checkpoint(0, bytes32(0), false, 0, 0);
        vm.expectRevert();
        store.postCheckpoint(unsigned, "", "");
    }

    /// @dev The checkpoint at `seq` with `root` now, naming the parent given.
    function checkpoint(uint64 seq, bytes32 root, bool hasParent, uint64 parentSeq, bytes32 parentRoot)
        private
        view
        returns (CheckpointStore.Checkpoint memory c)
    {
        c = nextCheckpoint(vault, seq, root);
        (c.hasParent, c.parentSeq, c.parentRoot) = (hasParent, parentSeq, parentRoot);
    }

    function sign(Vault target, CheckpointStore.Checkpoint memory c, uint256 key) private view returns (bytes memory) {
        return signCheckpoint(address(target), c, key);
    }
}
