// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Staking} from "../src/Staking.sol";
import {SlashingTest} from "./helpers/SlashingTest.sol";

/// Each account's stake, pending unstake and self-bond, and the totals, read at any past block: the value at the
/// end of that block, after every change in it.
contract StakeHistoryTest is SlashingTest {
    address internal staker = makeAddr("staker");
    address internal other = makeAddr("other");
    address internal candidate = makeAddr("candidate");

    function setUp() public {
        _deploySlashing();
        vm.roll(100);
    }

    function test_AReadGivesTheValueAtTheEndOfTheBlock() public {
        _stake(staker, 100e18);
        vm.roll(101);
        _stake(staker, 50e18);
        _startUnstake(staker, 30e18);
        vm.roll(102);
        _stake(other, 70e18);
        vm.roll(103);

        assertEq(staking.stakeAt(staker, 99), 0);
        assertEq(staking.stakeAt(staker, 100), 100e18);
        assertEq(staking.stakeAt(staker, 101), 120e18);
        assertEq(staking.unstakingAt(staker, 100), 0);
        assertEq(staking.unstakingAt(staker, 101), 30e18);
        assertEq(staking.weightAt(staker, 101), 150e18);
        assertEq(staking.weightAt(staker, 102), 150e18);
        assertEq(staking.totalStakedAt(101), 120e18);
        assertEq(staking.totalUnstakingAt(101), 30e18);
        assertEq(staking.totalStakedAt(102), 190e18);
        assertEq(staking.totalWeightAt(102), 220e18);
        assertEq(staking.totalWeightAt(100), 100e18);
    }

    /// Only a block before the current one can be read: the current block may still change.
    function test_TheCurrentAndLaterBlocksCannotBeRead() public {
        _stake(staker, 100e18);
        vm.expectRevert(abi.encodeWithSelector(Staking.FutureLookup.selector, 100, 100));
        staking.stakeAt(staker, 100);
        vm.expectRevert(abi.encodeWithSelector(Staking.FutureLookup.selector, 101, 100));
        staking.totalWeightAt(101);
        vm.roll(101);
        assertEq(staking.stakeAt(staker, 100), 100e18);
    }

    /// Slashes, completed unstakes and self-bonds move the history as they move the stake.
    function test_SlashesUnstakesAndSelfBondsMoveTheHistory() public {
        _candidate(candidate, MIN_BOND + 400e18, 1);
        uint256 locked = block.number;
        vm.roll(block.number + 1);
        _startUnstake(candidate, 300e18);
        votes.reserve(candidate, type(uint256).max);
        votes.slash(candidate, 500e18, recipient);
        uint256 slashed = block.number;
        vm.roll(block.number + 1);
        faults.slashBond(candidate, type(uint256).max, recipient);
        uint256 bondSlashed = block.number;
        vm.roll(block.number + 1);

        assertEq(staking.bondAt(candidate, locked - 1), 0);
        assertEq(staking.bondAt(candidate, locked), MIN_BOND);
        assertEq(staking.stakeAt(candidate, locked), MIN_BOND + 400e18);
        // 300 from the pending unstake, then 200 of the 1,100 staked: the lock shrinks to the 900 left.
        assertEq(staking.unstakingAt(candidate, slashed), 0);
        assertEq(staking.stakeAt(candidate, slashed), 900e18);
        assertEq(staking.bondAt(candidate, slashed), 900e18);
        assertEq(staking.weightAt(candidate, slashed), 900e18);
        assertEq(staking.bondAt(candidate, bondSlashed), 0);
        assertEq(staking.stakeAt(candidate, bondSlashed), 0);
        assertEq(staking.totalWeightAt(bondSlashed), 0);
        assertEq(staking.reserved(candidate), 0);
    }

    function test_ACompletedUnstakeLeavesTheHistory() public {
        _stake(staker, 100e18);
        _startUnstake(staker, 40e18);
        vm.warp(block.timestamp + COOLDOWN);
        vm.roll(block.number + 1);
        vm.prank(staker);
        staking.completeUnstake();
        vm.roll(block.number + 1);
        assertEq(staking.unstakingAt(staker, block.number - 2), 40e18);
        assertEq(staking.unstakingAt(staker, block.number - 1), 0);
        assertEq(staking.totalUnstakingAt(block.number - 1), 0);
        assertEq(staking.weightAt(staker, block.number - 1), 60e18);
    }
}
