// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {CheckpointHolds} from "../src/CheckpointHolds.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {ExitVerifier} from "../src/ExitVerifier.sol";
import {AvailabilityTest} from "./helpers/AvailabilityTest.sol";
import {CHALLENGE_WINDOW, nextCheckpoint, signCheckpoint} from "./helpers/CheckpointSigning.sol";

/// The vault's hold rules: only its dispute contracts hold, and only checkpoints inside their window; a hold covers the
/// checkpoint and every later one and lasts until its holder releases it; releasing one releases no other; a checkpoint
/// is settled once past its window with no hold on it or an earlier one, and only settled checkpoints pay, prove claims,
/// lift a strike's pause or become the exit's root, while a strike refuses only checkpoints that are not settled.
contract HoldsTest is AvailabilityTest {
    // ── Who holds what ──

    function test_onlyADisputeContractHoldsAndOnlyACheckpointInsideItsWindow() public {
        _post(10);
        vm.expectRevert(abi.encodeWithSelector(CheckpointHolds.NotDisputeContract.selector, address(this)));
        holds.hold(10);
        vm.startPrank(disputer);
        vm.expectRevert(abi.encodeWithSelector(CheckpointHolds.NotInWindow.selector, uint64(11)));
        holds.hold(11);
        vm.expectEmit(address(holds));
        emit CheckpointHolds.CheckpointHeld(disputer, 10, 1);
        holds.hold(10);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        vm.expectRevert(abi.encodeWithSelector(CheckpointHolds.NotInWindow.selector, uint64(10)));
        holds.hold(10);
        vm.stopPrank();
        assertEq(holds.holdsAt(10), 1, "the hold opened inside the window keeps its rights past it");
    }

    function test_onlyTheHolderReleasesItsOwnHolds() public {
        _post(10);
        vm.prank(disputer);
        holds.hold(10);
        vm.expectRevert(abi.encodeWithSelector(CheckpointHolds.NotHeld.selector, address(this), uint64(10)));
        holds.release(10);
        vm.prank(address(availability));
        vm.expectRevert(abi.encodeWithSelector(CheckpointHolds.NotHeld.selector, address(availability), uint64(10)));
        holds.release(10);
        vm.prank(disputer);
        vm.expectEmit(address(holds));
        emit CheckpointHolds.CheckpointReleased(disputer, 10, 0);
        holds.release(10);
        vm.prank(disputer);
        vm.expectRevert(abi.encodeWithSelector(CheckpointHolds.NotHeld.selector, disputer, uint64(10)));
        holds.release(10);
    }

    /// @notice The earliest held seq is the store's bound however holds open and close, each released on its own.
    function test_theEarliestHeldSeqFollowsEveryHoldAndRelease() public {
        _post(10);
        _post(20);
        _post(30);
        vm.startPrank(disputer);
        holds.hold(30);
        holds.hold(10);
        holds.hold(20);
        holds.hold(10);
        _assertFirst(true, 10);
        holds.release(10);
        _assertFirst(true, 10);
        holds.release(10);
        _assertFirst(true, 20);
        holds.release(30);
        _assertFirst(true, 20);
        holds.release(20);
        _assertFirst(false, 0);
        vm.stopPrank();
    }

    /// @notice However holds open and close, the earliest held seq is the least seq with a hold.
    function testFuzz_theEarliestHeldSeqIsTheLeastHeld(uint8[24] calldata moves) public {
        for (uint64 seq = 1; seq <= 8; ++seq) {
            _post(seq * 10);
        }
        uint256[9] memory count;
        vm.startPrank(disputer);
        for (uint256 i; i < moves.length; ++i) {
            uint64 slot = uint64(moves[i] % 8) + 1;
            if (moves[i] & 0x80 != 0 && count[slot] != 0) {
                holds.release(slot * 10);
                --count[slot];
            } else {
                holds.hold(slot * 10);
                ++count[slot];
            }
            uint64 least;
            for (uint64 s = 1; s <= 8 && least == 0; ++s) {
                if (count[s] != 0) least = s;
            }
            _assertFirst(least != 0, least * 10);
            if (least != 0) assertEq(holds.holdsAt(least * 10), count[least]);
        }
        vm.stopPrank();
    }

    // ── Settled ──

    /// @notice A held checkpoint past its window is not the exit's root, nor is any later one; the exit takes the
    /// latest settled checkpoint, and the hold alone does not bring it closer.
    function test_theExitTakesTheLatestSettledCheckpointAndAHoldDoesNotBringItCloser() public {
        _post(10);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        _post(20);
        vm.prank(disputer);
        holds.hold(20);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        _post(30);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        (bool found, uint64 seq,, uint64 since) = store.latestPastWindow();
        assertTrue(found);
        assertEq(seq, 10, "20 is held and 30 comes after it");
        uint64 thirtyAt = store.checkpointAt(30).postedAt;
        assertLt(since, thirtyAt);
        // The exit's period counts from 30's posting, the latest past its window, held or not.
        assertEq(store.exitDueAt(EXIT_PERIOD), uint256(thirtyAt) + EXIT_PERIOD, "the store names the exit's due time");
        vm.warp(thirtyAt + EXIT_PERIOD - 1);
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.ExitNotDue.selector, uint256(thirtyAt) + EXIT_PERIOD));
        store.exitCheckpoint(EXIT_PERIOD);
        vm.warp(thirtyAt + EXIT_PERIOD);
        (bool posted, uint64 exitSeq, bytes32 root) = store.exitCheckpoint(EXIT_PERIOD);
        assertTrue(posted);
        assertEq(exitSeq, 10);
        assertEq(root, store.checkpointAt(10).root);
        // Released, the latest past its window is settled again.
        vm.prank(disputer);
        holds.release(20);
        (, seq,,) = store.latestPastWindow();
        assertEq(seq, 30);
    }

    /// @notice With the only checkpoint held, none is settled, and an exit freezes no root.
    function test_aHeldFirstCheckpointLeavesNoneSettled() public {
        _post(10);
        vm.prank(disputer);
        holds.hold(10);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        (bool found,,,) = store.latestPastWindow();
        assertFalse(found);
        vm.warp(block.timestamp + EXIT_PERIOD);
        vault.startExit(ExitVerifier.ExitTerms(0, 0, 0, 0, 0, 0, new uint64[](0)), new bytes32[](0));
        assertEq(vault.exitSeq(), 0);
        assertEq(vault.exitRoot(), bytes32(0));
    }

    /// @notice A strike refuses the struck epoch's held checkpoints past their window, never a settled one.
    function test_aStrikeRefusesHeldCheckpointsPastTheirWindowButNoSettledOne() public {
        _post(10);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        _post(20);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        _post(30);
        vm.prank(disputer);
        holds.hold(30);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        _post(40);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        vm.prank(disputer);
        (uint64 refused, bool paused) = store.strike(1);
        assertEq(refused, 2, "30, held, and 40 after it");
        assertTrue(paused);
        assertTrue(store.hasCheckpointAt(20));
        assertFalse(store.hasCheckpointAt(30));
        assertEq(store.latestSeq(), 20);
    }

    /// @notice After a strike, a later epoch's checkpoint lifts the pause only once it is settled.
    function test_aHeldCheckpointOfALaterEpochDoesNotLiftAStrikesPause() public {
        _post(10);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        vm.prank(disputer);
        store.strike(1);
        vm.prank(address(governance));
        vault.setSigner(vm.addr(NEXT_KEY), keccak256("next ML-DSA-65 key"));
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, 20, keccak256("resumed 20"));
        store.postCheckpoint(c, signCheckpoint(address(vault), c, NEXT_KEY), "");
        vm.prank(disputer);
        holds.hold(20);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        assertTrue(store.strikePaused(), "the later epoch's checkpoint is past its window but held");
        vm.prank(disputer);
        holds.release(20);
        assertFalse(store.strikePaused());
    }

    function _assertFirst(bool held, uint64 seq) internal view {
        (bool isHeld, uint64 first) = holds.firstHeld();
        assertEq(isHeld, held);
        assertEq(first, seq);
    }
}
