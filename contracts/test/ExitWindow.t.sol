// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {ExitVerifier} from "../src/ExitVerifier.sol";
import {Vault} from "../src/Vault.sol";
import {ExitTest} from "./helpers/ExitTest.sol";
import {TreeBuilder} from "./helpers/TreeBuilder.sol";
import {CHALLENGE_WINDOW, postNextCheckpoint} from "./helpers/CheckpointSigning.sol";

/// The exit takes no root nobody could challenge: it freezes the latest checkpoint whose challenge window has
/// passed, its period counts from that checkpoint's posting, and every registration and refund proves against it.
contract ExitWindowTest is ExitTest {
    address internal trader = makeAddr("trader");

    /// A checkpoint posted just before the exit falls due is still inside its window then, so it neither holds the
    /// exit off nor becomes its root: the exit freezes the one before, and proves only against it.
    function test_theExitFreezesTheLatestCheckpointPastItsWindow() public {
        ExitVerifier.ExitTerms memory terms = _addTerms(0, 0, 0);
        ExitVerifier.Approval memory frozen = _addApproval(trader, 1e6, 1);
        bytes32 frozenRoot = _post();
        uint256 due = uint256(vault.lastCheckpointAt()) + PERIOD;
        bytes32[] memory termsProof = _siblings(keccak256(abi.encodePacked(uint8(24))));
        bytes32[] memory frozenProof = _siblings(keccak256(abi.encodePacked(uint8(32), trader, uint64(1))));

        vm.warp(due - 1);
        ExitVerifier.Approval memory later = _addApproval(trader, 2e6, 2);
        postNextCheckpoint(vault, ++seq, TreeBuilder.root(keys, values), KEY);
        bytes32[] memory laterProof = _siblings(keccak256(abi.encodePacked(uint8(32), trader, uint64(2))));
        assertFalse(vault.checkpointsStale(), "the young checkpoint keeps checkpoints fresh");

        vm.warp(due);
        vm.expectEmit(address(vault));
        emit Vault.ExitStarted(1, frozenRoot, 0, 0, 0);
        vault.startExit(terms, termsProof);
        assertEq(vault.exitSeq(), 1);
        assertEq(vault.latestSeq(), 2, "the young checkpoint stays the latest posted");

        vm.expectRevert(Vault.InvalidApprovalProof.selector);
        vault.registerExitWithdrawal(later, laterProof);
        vault.registerExitWithdrawal(frozen, frozenProof);
        assertEq(vault.exitClaims(trader), 1e6);
    }

    /// Once a checkpoint's window has passed it is the exit's base: the period counts from its posting.
    function test_aCheckpointPastItsWindowRestartsThePeriodFromItsPosting() public {
        ExitVerifier.ExitTerms memory terms = _addTerms(0, 0, 0);
        _post();
        uint256 due = uint256(vault.lastCheckpointAt()) + PERIOD;
        vm.warp(due - 1);
        postNextCheckpoint(vault, ++seq, TreeBuilder.root(keys, values), KEY);
        bytes32[] memory termsProof = _siblings(keccak256(abi.encodePacked(uint8(24))));
        vm.warp(due - 1 + CHALLENGE_WINDOW - 1);
        // Still inside the second's window, the period counts from the first's posting.
        (bool found, uint64 at,,) = vault.checkpointStore().latestPastWindow();
        assertTrue(found);
        assertEq(at, 1);
        vm.warp(due - 1 + CHALLENGE_WINDOW);
        vm.expectRevert(abi.encodeWithSelector(Vault.ExitNotDue.selector, due - 1 + PERIOD));
        vault.startExit(terms, termsProof);
        vm.warp(due - 1 + PERIOD);
        vault.startExit(terms, termsProof);
        assertEq(vault.exitSeq(), 2);
    }

    /// With no checkpoint past its window, the period counts from the vault's deployment and the exit takes no
    /// root: nothing registers, and every deposit is refunded.
    function test_withNoCheckpointPastItsWindowTheExitTakesNoRoot() public {
        uint256 deployed = block.timestamp;
        uint256 id = _deposit(trader, trader, 20e6);
        ExitVerifier.Approval memory approval = _addApproval(trader, 1e6, 1);
        ExitVerifier.ExitTerms memory terms = _addTerms(1, 0, 0);
        vm.warp(deployed + PERIOD - 1);
        postNextCheckpoint(vault, ++seq, TreeBuilder.root(keys, values), KEY);
        bytes32[] memory approvalProof = _siblings(keccak256(abi.encodePacked(uint8(32), trader, uint64(1))));

        vm.warp(deployed + PERIOD);
        vm.expectEmit(address(vault));
        emit Vault.ExitStarted(0, bytes32(0), 0, 20e6, 0);
        vault.startExit(terms, new bytes32[](0));
        assertEq(vault.exitSeq(), 0);
        vm.expectRevert(Vault.NoCheckpoint.selector);
        vault.registerExitWithdrawal(approval, approvalProof);
        vault.refundDeposit(id);
        assertEq(usdc.balanceOf(trader), 20e6);
    }

    /// Deposits stop once the exit has started, even while a young checkpoint keeps checkpoints from going stale.
    function test_depositsAreRefusedOnceTheExitHasStarted() public {
        ExitVerifier.ExitTerms memory terms = _addTerms(0, 0, 0);
        _post();
        uint256 due = uint256(vault.lastCheckpointAt()) + PERIOD;
        vm.warp(due - 1);
        postNextCheckpoint(vault, ++seq, TreeBuilder.root(keys, values), KEY);
        vm.warp(due);
        vault.startExit(terms, _siblings(keccak256(abi.encodePacked(uint8(24)))));
        assertFalse(vault.checkpointsStale());
        usdc.mint(trader, 20e6);
        vm.startPrank(trader);
        usdc.approve(address(vault), 20e6);
        vm.expectRevert(Vault.ExitActive.selector);
        vault.deposit(20e6);
        vm.expectRevert(Vault.ExitActive.selector);
        vault.depositToHouse(20e6);
        vm.stopPrank();
        vm.expectRevert(Vault.ExitActive.selector);
        vault.bookSurplus();
    }
}
