// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {OperatorRegistry} from "../src/OperatorRegistry.sol";
import {OperatorSchedule} from "../src/OperatorSchedule.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";

/// A member's move to a release gives the turns it holds a new generation, but not a turn an installation
/// has ended: that turn no longer names the operator, so a generation reserved for it is spent for nothing.
contract ReleaseMoveEndedTurnTest is LivenessTest {
    function setUp() public {
        _deployLiveness();
        _startTurn();
    }

    /// @dev The number of revisions of `at`'s latest assignment.
    function _revisions(uint64 at) internal view returns (uint256 count) {
        (, count,) = schedule.assignmentHeadOf(at, schedule.turnOf(at).position);
    }

    /// While its turn names the operator, a member's move takes a new generation for it.
    function test_AMoveWhileTheTurnNamesTheOperatorTakesAGeneration() public {
        uint256 before = _revisions(turn);
        uint64 counter = vault.generationCounter();
        vm.prank(alice);
        registry.setRelease(_digest(1), CONFIG);
        assertEq(_revisions(turn), before + 1);
        assertEq(vault.generationCounter(), counter + 1);
    }

    /// A turn that has ended without a later one drawn still names the operator until an installation, so
    /// its member's move still counts.
    function test_AMoveAfterTheTurnEndedWithNoInstallationStillTakesAGeneration() public {
        vm.warp(schedule.boundary(turn + 1));
        uint256 before = _revisions(turn);
        vm.prank(alice);
        registry.setRelease(_digest(1), CONFIG);
        assertEq(_revisions(turn), before + 1);
    }

    /// Once an installation has ended the turn, its member's move reserves no generation and pushes no
    /// revision, while a later turn drawn and yet to start still takes its member's move.
    function test_AMoveAfterAnInstallationEndedTheTurnMovesNothingButALaterDrawnTurn() public {
        vm.warp(schedule.boundary(turn + 1));
        _setRotation(false);
        _govern(
            address(registry),
            abi.encodeCall(OperatorRegistry.installOperator, (deployerKey, deployerKey, _digest(0), CONFIG))
        );
        assertEq(registry.operatorGeneration(), 0);
        _setRotation(true);
        uint64 later = _nextTurn() + 1;
        _relayPicking(later, setId, bob);
        assertEq(_draw(later), bob);
        assertGt(schedule.boundary(later), block.timestamp, "bob's turn has yet to start");

        uint256 endedBefore = _revisions(turn);
        uint64 counter = vault.generationCounter();
        vm.prank(alice);
        registry.setRelease(_digest(1), CONFIG);
        assertEq(_revisions(turn), endedBefore, "no revision on the ended turn");
        assertEq(vault.generationCounter(), counter, "no generation reserved");

        vm.prank(address(governance));
        registry.setReleaseApproval(bob, _digest(2), CONFIG, true);
        uint256 laterBefore = _revisions(later);
        vm.prank(bob);
        registry.setRelease(_digest(2), CONFIG);
        assertEq(_revisions(later), laterBefore + 1, "the drawn turn yet to start moves");
        assertEq(vault.generationCounter(), counter + 1);
    }
}
