// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {CheckpointStore} from "../src/CheckpointStore.sol";
import {Vault} from "../src/Vault.sol";
import {WithdrawalTest} from "./helpers/WithdrawalTest.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "./mocks/MockPqVerifier.sol";
import {Vaults} from "./helpers/Vaults.sol";
import {
    CHALLENGE_WINDOW,
    MAX_INTERVAL,
    NO_HOLDS,
    STAMP_TOLERANCE,
    YOUNG_CAP_BPS,
    YOUNG_FOR,
    nextCheckpoint,
    signCheckpoint
} from "./helpers/CheckpointSigning.sol";

/// The store's interval cap: a checkpoint covers at most `maxInterval` commands after its parent's, or from seq zero
/// with none; a link of exactly that many may carry a stamp older than the tolerance, so a backlog posts as a chain,
/// and any other may not.
contract IntervalCapTest is WithdrawalTest {
    uint64 internal constant CAP = 100;
    uint64 internal constant TOLERANCE_MS = uint64(STAMP_TOLERANCE) * 1000;

    CheckpointStore internal store;

    function setUp() public override {
        super.setUp();
        vault = _deploy(CAP);
        store = vault.checkpointStore();
    }

    function test_theCapIsOneCommandToSixteenToTheFifth() public {
        assertEq(store.MAX_INTERVAL(), 1_048_576);
        assertEq(MAX_INTERVAL, store.MAX_INTERVAL());
        assertEq(_deploy(1).checkpointStore().maxInterval(), 1);
        assertEq(_deploy(MAX_INTERVAL).checkpointStore().maxInterval(), MAX_INTERVAL);
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.InvalidMaxInterval.selector, uint64(0)));
        _deploy(0);
    }

    function test_aCapPastSixteenToTheFifthIsRefused() public {
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.InvalidMaxInterval.selector, MAX_INTERVAL + 1));
        _deploy(MAX_INTERVAL + 1);
    }

    /// @notice The first checkpoint counts from seq zero, so it covers its seq plus one commands.
    function test_theFirstCheckpointCountsFromSeqZero() public {
        _expectTooLong(CAP, CAP + 1);
        _post(CAP - 1, _nowMs());
        assertEq(store.latestSeq(), CAP - 1);
    }

    function test_aCheckpointCoversAtMostTheCapAfterItsParent() public {
        _post(9, _nowMs());
        _expectTooLong(9 + CAP + 1, CAP + 1);
        _post(9 + CAP, _nowMs());
        assertEq(store.latestSeq(), 9 + CAP);
    }

    /// @notice A posting delay leaves a backlog: full-interval links with old stamps post oldest first, and the newest
    /// link, shorter, must meet the bound.
    function test_aBacklogPostsAsAChainOfFullIntervalsAndItsNewestMeetsTheBound() public {
        uint64 written = _nowMs();
        _post(9, written);
        vm.warp(block.timestamp + 6 hours);
        uint64 stale = written + 1000;
        _post(9 + CAP, stale);
        _post(9 + 2 * CAP, stale + 1000);
        // A short link with an old stamp is refused; with a fresh one it posts.
        CheckpointStore.Checkpoint memory short = nextCheckpoint(vault, 9 + 2 * CAP + 5, keccak256("root"));
        short.stamp = stale + 2000;
        bytes memory signature = signCheckpoint(address(vault), short, KEY);
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.StampOutOfBounds.selector, short.stamp, block.timestamp));
        store.postCheckpoint(short, signature, "");
        _post(9 + 2 * CAP + 5, _nowMs());
        assertEq(store.latestSeq(), 9 + 2 * CAP + 5);
    }

    /// @notice Even a full link takes no stamp from the future, nor one before its parent's.
    function test_aFullLinkStillTakesNoFutureStampNorOneBeforeItsParents() public {
        uint64 parentStamp = _nowMs() - 1000;
        _post(9, parentStamp);
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, 9 + CAP, keccak256("root"));
        c.stamp = _nowMs() + TOLERANCE_MS + 1;
        bytes memory signature = signCheckpoint(address(vault), c, KEY);
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.StampOutOfBounds.selector, c.stamp, block.timestamp));
        store.postCheckpoint(c, signature, "");
        c.stamp = parentStamp - 1;
        signature = signCheckpoint(address(vault), c, KEY);
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.StampBeforeParent.selector, c.stamp, parentStamp));
        store.postCheckpoint(c, signature, "");
    }

    function testFuzz_anIntervalPostsOnlyWithinTheCap(uint64 interval, bool fresh) public {
        interval = uint64(bound(interval, 1, 3 * CAP));
        _post(9, _nowMs());
        vm.warp(block.timestamp + 1 hours);
        uint64 stamp = fresh ? _nowMs() : _nowMs() - TOLERANCE_MS - 1;
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, 9 + interval, keccak256("root"));
        c.stamp = stamp;
        bytes memory signature = signCheckpoint(address(vault), c, KEY);
        if (interval > CAP) {
            vm.expectRevert(abi.encodeWithSelector(CheckpointStore.IntervalTooLong.selector, interval, CAP));
        } else if (!fresh && interval != CAP) {
            vm.expectRevert(abi.encodeWithSelector(CheckpointStore.StampOutOfBounds.selector, stamp, block.timestamp));
        }
        store.postCheckpoint(c, signature, "");
    }

    function _post(uint64 seq, uint64 stamp) internal {
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, seq, keccak256(abi.encode("root", seq)));
        c.stamp = stamp;
        store.postCheckpoint(c, signCheckpoint(address(vault), c, KEY), "");
    }

    function _expectTooLong(uint64 seq, uint64 interval) internal {
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, seq, keccak256("root"));
        bytes memory signature = signCheckpoint(address(vault), c, KEY);
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.IntervalTooLong.selector, interval, CAP));
        store.postCheckpoint(c, signature, "");
    }

    function _nowMs() internal view returns (uint64) {
        return uint64(block.timestamp * 1000);
    }

    function _deploy(uint64 cap) internal returns (Vault) {
        return Vaults.deploy(
            usdc,
            vm.addr(KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER,
            CheckpointStore.Terms(STAMP_TOLERANCE, CHALLENGE_WINDOW, YOUNG_CAP_BPS, YOUNG_FOR, NO_HOLDS, cap),
            new address[](0)
        );
    }
}
