// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {console} from "forge-std/console.sol";

import {OperatorRegistry} from "../src/OperatorRegistry.sol";
import {OperatorSchedule} from "../src/OperatorSchedule.sol";
import {RegistryLens} from "../src/RegistryLens.sol";
import {IDisputeContracts, Staking} from "../src/Staking.sol";
import {DisputeVaultStandIn} from "./mocks/DisputeVaultStandIn.sol";
import {TestDispute} from "./mocks/TestDispute.sol";
import {SlashingTest} from "./helpers/SlashingTest.sol";

/// Who may reserve and slash stake, what each slash takes, and how reservations hold an unstake back.
contract StakeSlashingTest is SlashingTest {
    address internal staker = makeAddr("staker");
    address internal candidateA = makeAddr("candidate a");
    address internal candidateB = makeAddr("candidate b");
    /// Arbitrum One's block gas limit.
    uint256 internal constant ARBITRUM_BLOCK_GAS = 32_000_000;

    function setUp() public {
        _deploySlashing();
    }

    function test_OnlyTheFollowedVaultsDisputeContractsReserveAndSlash() public {
        _stake(staker, 1_000e18);
        vm.expectRevert(abi.encodeWithSelector(Staking.NotDisputeContract.selector, address(this)));
        staking.reserve(staker, 1);
        TestDispute unnamed = new TestDispute(staking);
        vm.expectRevert(abi.encodeWithSelector(Staking.NotDisputeContract.selector, address(unnamed)));
        unnamed.reserve(staker, 1);
        vm.expectRevert(abi.encodeWithSelector(Staking.NotDisputeContract.selector, address(unnamed)));
        unnamed.slashBond(staker, type(uint256).max, recipient);

        assertEq(votes.reserve(staker, 1), 1);
        standIn.name(address(votes), false);
        vm.expectRevert(abi.encodeWithSelector(Staking.NotDisputeContract.selector, address(votes)));
        votes.slash(staker, 1, recipient);
    }

    /// The alpha's vault has no `isDisputeContract`, so nothing slashes under it; a vault that reverts or answers
    /// anything but true refuses as well.
    function test_AVaultThatDoesNotNameTheCallerRefusesEverySlash() public {
        _stake(staker, 1_000e18);
        vm.mockCallRevert(
            address(standIn), abi.encodeCall(IDisputeContracts.isDisputeContract, (address(votes))), "down"
        );
        vm.expectRevert(abi.encodeWithSelector(Staking.NotDisputeContract.selector, address(votes)));
        votes.reserve(staker, 1);
        vm.clearMockedCalls();
        vm.mockCall(
            address(standIn),
            abi.encodeCall(IDisputeContracts.isDisputeContract, (address(votes))),
            abi.encode(uint256(2))
        );
        vm.expectRevert(abi.encodeWithSelector(Staking.NotDisputeContract.selector, address(votes)));
        votes.reserve(staker, 1);
        vm.clearMockedCalls();

        standIn.retire();
        _govern(
            address(registry),
            abi.encodeCall(OperatorRegistry.setCustody, (address(vault), OperatorSchedule(address(0))))
        );
        vm.expectRevert(abi.encodeWithSelector(Staking.NotDisputeContract.selector, address(faults)));
        faults.slashBond(staker, type(uint256).max, recipient);
    }

    function test_AReservationTakesOnlyStakeNoOtherHolds() public {
        _stake(staker, 1_000e18);
        _startUnstake(staker, 300e18);
        assertEq(votes.reserve(staker, 600e18), 600e18);
        assertEq(faults.reserve(staker, 600e18), 400e18);
        assertEq(faults.reserve(staker, 1), 0);
        assertEq(staking.reservations(address(votes), staker), 600e18);
        assertEq(staking.reservations(address(faults), staker), 400e18);
        assertEq(staking.reserved(staker), 1_000e18);
        assertEq(votes.reserve(makeAddr("nobody"), 1), 0);
    }

    /// A vote's slash takes the pending unstake first, then undelegated stake, then the delegations in
    /// proportion, and only from its own reservation.
    function test_AVoteSlashTakesThePendingUnstakeThenUndelegatedStakeThenDelegations() public {
        _stake(staker, 1_000e18);
        vm.startPrank(staker);
        staking.delegate(candidateA, 300e18);
        staking.delegate(candidateB, 300e18);
        staking.startUnstake(200e18);
        vm.stopPrank();
        assertEq(votes.reserve(staker, 700e18), 700e18);

        vm.expectRevert(abi.encodeWithSelector(Staking.InsufficientReservation.selector, 0, 1));
        faults.slash(staker, 1, recipient);
        vm.expectRevert(abi.encodeWithSelector(Staking.InsufficientReservation.selector, 700e18, 700e18 + 1));
        votes.slash(staker, 700e18 + 1, recipient);
        vm.expectRevert(abi.encodeWithSelector(Staking.InvalidRecipient.selector, address(staking)));
        votes.slash(staker, 1, address(staking));

        uint256 count = staking.inputCount();
        vm.expectEmit(address(staking));
        emit Staking.Undelegated(staker, candidateB, 50e18);
        vm.expectEmit(address(staking));
        emit Staking.Undelegated(staker, candidateA, 50e18);
        vm.expectEmit(address(staking));
        emit Staking.Slashed(staker, address(votes), recipient, 500e18, 200e18, 0);
        votes.slash(staker, 500e18, recipient);

        (uint256 pending, uint256 claimableAt) = staking.unstakes(staker);
        assertEq(pending, 0);
        assertEq(claimableAt, 0);
        assertEq(staking.stakes(staker), 500e18);
        assertEq(staking.delegatedStake(staker), 500e18);
        assertEq(staking.votes(candidateA), 250e18);
        assertEq(staking.votes(candidateB), 250e18);
        assertEq(staking.totalStaked(), 500e18);
        assertEq(staking.totalUnstaking(), 0);
        assertEq(staking.reservations(address(votes), staker), 200e18);
        assertEq(staking.reserved(staker), 200e18);
        assertEq(monkey.balanceOf(recipient), 500e18);
        assertEq(monkey.balanceOf(address(staking)), 500e18);
        assertEq(staking.inputCount(), count + 1);
    }

    /// The self-bond's lock shrinks under a vote's slash only to the stake left, and a candidate whose lock falls
    /// below the minimum stops qualifying, in the registry and in the lens.
    function test_AVoteSlashShrinksTheSelfBondOnlyToTheStakeLeft() public {
        _candidate(candidateA, MIN_BOND + 500e18, 1);
        assertEq(votes.reserve(candidateA, type(uint256).max), MIN_BOND + 500e18);
        votes.slash(candidateA, 500e18, recipient);
        assertEq(staking.lockedBond(candidateA), MIN_BOND);
        _delegate(candidateA, candidateA);
        assertTrue(registry.isEligible(candidateA));

        vm.expectEmit(address(staking));
        emit Staking.Slashed(candidateA, address(votes), recipient, 1, 0, 1);
        votes.slash(candidateA, 1, recipient);
        assertEq(staking.lockedBond(candidateA), MIN_BOND - 1);
        assertEq(staking.stakes(candidateA), MIN_BOND - 1);
        assertFalse(registry.isEligible(candidateA));
        RegistryLens lens = new RegistryLens(registry);
        RegistryLens.Row[] memory rows = lens.candidates(0, 1);
        assertEq(rows[0].bond, MIN_BOND - 1);
        assertFalse(rows[0].eligible);
        assertEq(registry.candidateOf(candidateA).bond, MIN_BOND);
    }

    /// A fault slashes the member's whole self-bond from its bonded stake, whatever any vote reserved, and the
    /// reservations shrink in proportion to the stake and pending unstake left.
    function test_AFaultSlashesTheWholeSelfBondWhateverIsReserved() public {
        _candidate(candidateA, 5_000e18, 1);
        vm.startPrank(candidateA);
        staking.delegate(candidateA, 3_000e18);
        staking.startUnstake(1_000e18);
        vm.stopPrank();
        _stake(staker, 1e18);
        _delegate(staker, candidateA);
        assertTrue(registry.isEligible(candidateA));
        assertEq(votes.reserve(candidateA, 3_000e18), 3_000e18);
        assertEq(faults.reserve(candidateA, type(uint256).max), 2_000e18);

        vm.expectEmit(address(staking));
        emit Staking.StakeReleased(candidateA, address(faults), 400e18);
        vm.expectEmit(address(staking));
        emit Staking.StakeReleased(candidateA, address(votes), 600e18);
        vm.expectEmit(address(staking));
        emit Staking.Slashed(candidateA, address(faults), recipient, MIN_BOND, 0, MIN_BOND);
        assertEq(faults.slashBond(candidateA, type(uint256).max, recipient), MIN_BOND);

        assertEq(staking.lockedBond(candidateA), 0);
        assertEq(staking.stakes(candidateA), 3_000e18);
        assertEq(staking.delegatedStake(candidateA), 3_000e18);
        assertEq(staking.votes(candidateA), 3_000e18 + 1e18);
        assertEq(staking.reservations(address(votes), candidateA), 2_400e18);
        assertEq(staking.reservations(address(faults), candidateA), 1_600e18);
        assertEq(staking.reserved(candidateA), _slashable(candidateA));
        assertEq(monkey.balanceOf(recipient), MIN_BOND);
        assertFalse(registry.isEligible(candidateA));

        assertEq(faults.slashBond(candidateA, type(uint256).max, recipient), 0);
        assertEq(monkey.balanceOf(recipient), MIN_BOND);
    }

    /// A fault's slash may take less than the whole lock; the lock shrinks by what it takes.
    function test_AFaultSlashTakesAtMostTheLock() public {
        _candidate(candidateA, MIN_BOND + 10e18, 1);
        assertEq(faults.slashBond(candidateA, 100e18, recipient), 100e18);
        assertEq(staking.lockedBond(candidateA), MIN_BOND - 100e18);
        assertEq(staking.stakes(candidateA), MIN_BOND - 90e18);
        assertEq(faults.slashBond(candidateA, type(uint256).max, recipient), MIN_BOND - 100e18);
        assertEq(staking.stakes(candidateA), 10e18);
        assertEq(monkey.balanceOf(recipient), MIN_BOND);
    }

    function test_AFaultSlashWithNoLockedSelfBondTakesNothing() public {
        _stake(staker, 1_000e18);
        uint256 count = staking.inputCount();
        vm.recordLogs();
        assertEq(faults.slashBond(staker, type(uint256).max, recipient), 0);
        assertEq(vm.getRecordedLogs().length, 0);
        assertEq(staking.inputCount(), count);
        assertEq(staking.stakes(staker), 1_000e18);
    }

    /// An unstake completes past its reservations: it pays what they do not need and keeps the rest pending.
    function test_AnUnstakeCompletesOnlyPastItsReservations() public {
        _stake(staker, 1_000e18);
        _startUnstake(staker, 600e18);
        assertEq(votes.reserve(staker, 700e18), 700e18);
        vm.warp(block.timestamp + COOLDOWN);

        vm.expectEmit(address(staking));
        emit Staking.UnstakeCompleted(staker, 300e18);
        vm.prank(staker);
        staking.completeUnstake();
        (uint256 pending,) = staking.unstakes(staker);
        assertEq(pending, 300e18);
        assertEq(monkey.balanceOf(staker), 300e18);
        assertEq(staking.totalUnstaking(), 300e18);

        vm.expectRevert(abi.encodeWithSelector(Staking.UnstakeReserved.selector, 700e18));
        vm.prank(staker);
        staking.completeUnstake();

        votes.release(staker, 300e18);
        vm.prank(staker);
        staking.completeUnstake();
        (uint256 left, uint256 claimableAt) = staking.unstakes(staker);
        assertEq(left + claimableAt, 0);
        assertEq(monkey.balanceOf(staker), 600e18);
    }

    /// After a move to another vault the old vault's dispute contracts neither reserve nor slash, and anyone may
    /// release what they still hold.
    function test_AMoveEndsTheOldDisputesPowerAndAnyoneReleasesTheirReservations() public {
        _stake(staker, 1_000e18);
        votes.reserve(staker, 400e18);
        vm.expectRevert(abi.encodeWithSelector(Staking.StillDisputeContract.selector, address(votes)));
        staking.releaseLapsed(address(votes), staker);

        DisputeVaultStandIn next = new DisputeVaultStandIn(makeAddr("next signer"), vault.pqVerifier());
        standIn.retire();
        _govern(
            address(registry),
            abi.encodeCall(OperatorRegistry.setCustody, (address(next), OperatorSchedule(address(0))))
        );
        vm.expectRevert(abi.encodeWithSelector(Staking.NotDisputeContract.selector, address(votes)));
        votes.slash(staker, 1, recipient);
        vm.expectRevert(abi.encodeWithSelector(Staking.NotDisputeContract.selector, address(votes)));
        votes.reserve(staker, 1);

        votes.release(staker, 100e18);
        vm.expectEmit(address(staking));
        emit Staking.StakeReleased(staker, address(votes), 300e18);
        vm.prank(makeAddr("anyone"));
        staking.releaseLapsed(address(votes), staker);
        assertEq(staking.reserved(staker), 0);
        vm.expectRevert(abi.encodeWithSelector(Staking.InsufficientReservation.selector, 0, 0));
        staking.releaseLapsed(address(votes), staker);
    }

    function test_AReleaseTakesOnlyTheCallersOwnReservation() public {
        _stake(staker, 1_000e18);
        votes.reserve(staker, 400e18);
        vm.expectRevert(abi.encodeWithSelector(Staking.InsufficientReservation.selector, 0, 1));
        faults.release(staker, 1);
        vm.expectRevert(abi.encodeWithSelector(Staking.InsufficientReservation.selector, 400e18, 0));
        votes.release(staker, 0);
        votes.release(staker, 400e18);
        assertEq(staking.reserved(staker), 0);
    }

    /// An account delegates to at most `MAX_DELEGATIONS` candidates; a move that empties a delegation frees its place.
    function test_AnAccountDelegatesToAtMostMaxDelegations() public {
        uint256 max = staking.MAX_DELEGATIONS();
        _stake(staker, (max + 1) * 2e18);
        vm.startPrank(staker);
        for (uint256 i = 0; i < max; ++i) {
            staking.delegate(_candidateAt(i), 2e18);
        }
        staking.delegate(_candidateAt(0), 1e18);
        vm.expectRevert(abi.encodeWithSelector(Staking.TooManyDelegations.selector, max));
        staking.delegate(_candidateAt(max), 1e18);
        vm.expectRevert(abi.encodeWithSelector(Staking.TooManyDelegations.selector, max));
        staking.redelegate(_candidateAt(1), _candidateAt(max), 1e18);
        staking.redelegate(_candidateAt(1), _candidateAt(max), 2e18);
        vm.stopPrank();
        assertEq(staking.delegationsOf(staker).length, max);
        assertEq(staking.delegatedTo(staker, _candidateAt(max)), 2e18);
    }

    /// A slash, and an unstake, of an account that holds the most delegations it may reduces every one of them well
    /// within Arbitrum's block gas limit, so no account can make its stake or its self-bond too costly to slash. Each
    /// call that empties every delegation, its costliest case, stays under a fifth of the limit.
    function test_ASlashOfTheMostDelegationsFitsInABlock() public {
        uint256 max = staking.MAX_DELEGATIONS();
        address emptied = makeAddr("emptied");
        // Every unit delegated, so each call reduces every delegation.
        _candidate(candidateA, max * 10e18, 1);
        _delegateEvenly(candidateA, max, 10e18);
        _delegateEvenly(staker, max, 2e18);
        _delegateEvenly(emptied, max, 2e18);
        assertEq(votes.reserve(candidateA, type(uint256).max), max * 10e18);
        assertEq(votes.reserve(emptied, type(uint256).max), max * 2e18);

        // Calls that reduce every delegation and empty none.
        uint256 bondGas =
            _gas(address(faults), abi.encodeCall(faults.slashBond, (candidateA, type(uint256).max, recipient)));
        uint256 reservation = staking.reservations(address(votes), candidateA);
        uint256 voteGas = _gas(address(votes), abi.encodeCall(votes.slash, (candidateA, reservation / 2, recipient)));
        vm.prank(staker);
        uint256 unstakeGas = _gas(address(staking), abi.encodeCall(staking.startUnstake, (max * 1e18)));
        assertEq(staking.delegationsOf(candidateA).length, max);
        assertEq(staking.delegationsOf(staker).length, max);
        // Calls that empty every delegation.
        uint256 emptyingVoteGas = _gas(address(votes), abi.encodeCall(votes.slash, (emptied, max * 2e18, recipient)));
        vm.prank(staker);
        uint256 emptyingUnstakeGas = _gas(address(staking), abi.encodeCall(staking.startUnstake, (max * 1e18)));
        assertEq(staking.delegationsOf(emptied).length, 0);
        assertEq(staking.delegationsOf(staker).length, 0);

        console.log("slashBond gas over the most delegations:", bondGas);
        console.log("slash gas over the most delegations:", voteGas);
        console.log("startUnstake gas over the most delegations:", unstakeGas);
        console.log("slash gas emptying the most delegations:", emptyingVoteGas);
        console.log("startUnstake gas emptying the most delegations:", emptyingUnstakeGas);
        uint256[5] memory costs = [bondGas, voteGas, unstakeGas, emptyingVoteGas, emptyingUnstakeGas];
        for (uint256 i = 0; i < costs.length; ++i) {
            assertLt(costs[i], ARBITRUM_BLOCK_GAS / 5);
        }
    }

    /// @dev Stakes `max` times `each` for `account` and delegates `each` to each of `max` candidates.
    function _delegateEvenly(address account, uint256 max, uint256 each) private {
        if (staking.stakes(account) == 0) _stake(account, max * each);
        vm.startPrank(account);
        for (uint256 i = 0; i < max; ++i) {
            staking.delegate(_candidateAt(i), each);
        }
        vm.stopPrank();
    }

    /// @dev The gas, before refunds, of calling `target` with `data` from storage cooled as a new transaction finds it,
    /// under any prank already set.
    function _gas(address target, bytes memory data) private returns (uint256) {
        vm.cool(address(staking));
        (bool ok,) = target.call(data);
        assertTrue(ok, "the call succeeds");
        return vm.lastCallGas().gasTotalUsed;
    }

    function _candidateAt(uint256 i) private pure returns (address) {
        return address(uint160(uint256(keccak256(abi.encode("delegated candidate", i)))));
    }

    /// A vote's slash takes only from the caller's own reservation: with none, it takes nothing.
    function test_AVoteSlashNeedsTheCallersOwnReservation() public {
        _stake(staker, 1_000e18);
        vm.expectRevert(abi.encodeWithSelector(Staking.InsufficientReservation.selector, 0, 1));
        votes.slash(staker, 1, recipient);
        assertEq(staking.stakes(staker), 1_000e18);
    }
}
