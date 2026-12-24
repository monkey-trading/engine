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
    address internal alice = makeAddr("alice");
    address internal bob = makeAddr("bob");

    /// @dev The siblings of each leaf a registration or refund proves, in one tree.
    struct Siblings {
        bytes32[] account;
        bytes32[] approval;
        bytes32[] credit;
        bytes32[] queued;
        bytes32[] distribution;
        bytes32[] pending;
    }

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
        assertEq(vault.checkpointStore().latestSeq(), 2, "the young checkpoint stays the latest posted");

        vm.expectRevert(Vault.InvalidApprovalProof.selector);
        vault.registerExitWithdrawal(later, laterProof);
        vault.registerExitWithdrawal(frozen, frozenProof);
        assertEq(vault.exitClaims(trader), 1e6);
    }

    /// Every registration and refund proves against the frozen root alone: with a checkpoint inside its window the
    /// latest when the exit starts, each refuses a leaf's proof against that young root and takes its proof against
    /// the frozen one.
    function test_everyRegistrationAndRefundProvesAgainstTheFrozenRootAlone() public {
        _deposit(alice, alice, 100e6);
        _deposit(bob, bob, 40e6);
        ExitVerifier.ExitTerms memory terms = _addTerms(2, 0, 40e6 * UNIT, 0, 0, 140e6 * UNIT, new uint64[](0));
        ExitVerifier.AccountState memory state;
        (state.balance, state.unfinalisedDeposits) = (100e6 * UNIT, 100e6 * UNIT);
        _leaf(_accountKey(alice), _accountHash(state));
        ExitVerifier.ReceiptLeaf memory credit = _addCredit(bytes("alice's"), 0, alice, alice, 100e6 * UNIT);
        ExitVerifier.ReceiptLeaf memory pending = _addPending(bytes("bob's"), 1, bob, bob, 40e6 * UNIT);
        ExitVerifier.QueuedWithdrawal memory queued = _addQueued(trader, 5e6 * UNIT, 3);
        ExitVerifier.Approval memory approval = _addApproval(trader, 1e6, 1);
        _addDistribution(trader, 7e6);
        _post();
        Siblings memory frozen = _siblingsOf(credit, pending, queued);
        uint256 due = uint256(vault.lastCheckpointAt()) + PERIOD;
        bytes32[] memory termsProof = _siblings(keccak256(abi.encodePacked(uint8(24))));

        vm.warp(due - 1);
        _addApproval(trader, 2e6, 2);
        postNextCheckpoint(vault, ++seq, TreeBuilder.root(keys, values), KEY);
        Siblings memory young = _siblingsOf(credit, pending, queued);
        vm.warp(due);
        vault.startExit(terms, termsProof);
        assertEq(vault.exitSeq(), 1);
        assertEq(vault.checkpointStore().latestSeq(), 2, "the young checkpoint stays the latest posted");

        (ExitVerifier.PositionState[] memory positions, ExitVerifier.MarketState[] memory markets) = _none();
        state.siblings = young.account;
        vm.expectRevert(ExitVerifier.InvalidAccountProof.selector);
        vault.registerExit(alice, state, positions, markets);
        state.siblings = frozen.account;
        vault.registerExit(alice, state, positions, markets);

        credit.siblings = young.credit;
        vm.expectRevert(ExitVerifier.InvalidAccountProof.selector);
        vault.registerExitCredits(alice, _one(credit));
        credit.siblings = frozen.credit;
        vault.registerExitCredits(alice, _one(credit));
        assertEq(vault.exitClaims(alice), 100e6);

        vm.expectRevert(Vault.InvalidApprovalProof.selector);
        vault.registerExitWithdrawal(approval, young.approval);
        vault.registerExitWithdrawal(approval, frozen.approval);
        assertEq(vault.exitClaims(trader), 1e6);

        vm.expectRevert(Vault.InvalidExitProof.selector);
        vault.registerExitQueued(queued, young.queued);
        vault.registerExitQueued(queued, frozen.queued);
        assertEq(vault.exitClaims(trader), 6e6);

        vm.expectRevert(Vault.InvalidEntitlementProof.selector);
        vault.registerExitDistribution(trader, 7e6, young.distribution);
        vault.registerExitDistribution(trader, 7e6, frozen.distribution);
        assertEq(vault.exitDistributionClaims(trader), 7e6);

        pending.siblings = young.pending;
        vm.expectRevert(Vault.InvalidExitProof.selector);
        vault.refundReceipt(pending, PENDING);
        pending.siblings = frozen.pending;
        vault.refundReceipt(pending, PENDING);
        assertEq(usdc.balanceOf(bob), 40e6);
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

    /// @dev The siblings, in the tree as it stands, of alice's account and `credit`, the trader's approval at nonce 1,
    /// `queued`, the trader's distribution and `pending`.
    function _siblingsOf(
        ExitVerifier.ReceiptLeaf memory credit,
        ExitVerifier.ReceiptLeaf memory pending,
        ExitVerifier.QueuedWithdrawal memory queued
    ) internal view returns (Siblings memory) {
        return Siblings({
            account: _siblings(_accountKey(alice)),
            approval: _siblings(keccak256(abi.encodePacked(uint8(32), trader, uint64(1)))),
            credit: _siblings(keccak256(abi.encodePacked(CREDIT, credit.chainRef))),
            queued: _siblings(keccak256(abi.encodePacked(uint8(33), queued.requestedSeq))),
            distribution: _siblings(keccak256(abi.encodePacked(uint8(13), trader))),
            pending: _siblings(keccak256(abi.encodePacked(PENDING, pending.chainRef)))
        });
    }
}
