// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Availability} from "../src/Availability.sol";
import {BondBurn} from "../src/BondBurn.sol";
import {BondEscrow} from "../src/BondEscrow.sol";
import {CheckpointHolds} from "../src/CheckpointHolds.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {LogHeads} from "../src/LogHeads.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";
import {checkpointDigestOf, nextCheckpoint} from "./helpers/CheckpointSigning.sol";
import {RangeBuilder} from "./helpers/RangeBuilder.sol";
import {BOND_BURN_BPS, OTHER_BOND_BURN_BPS} from "./helpers/BondBurnTerms.sol";

/// Availability challenges of a checkpoint whose turn assignment names a member that held office under its epoch. A
/// range left unpublished past its deadline slashes the member's whole self-bond. The availability contract burns half
/// of the bond, pays the rest to the challenger and promotes the next member at once. A strike whose slash fails with
/// no reason is refused. A member that challenges its own range wins back only half its bond. A published range pays
/// the member the forfeited bond beyond the publisher's gas.
contract AvailabilityMemberTest is LivenessTest {
    uint256 internal constant BOND = 5_000e6;
    uint64 internal constant DEADLINE = 2 hours;
    uint256 internal constant GAS_RATE = 64;

    address internal holdsDeployer = makeAddr("holds deployer");
    address internal availabilityDeployer = makeAddr("availability deployer");
    address internal otherShareDeployer = makeAddr("other share availability deployer");
    address internal challenger = makeAddr("challenger");
    address internal publisher = makeAddr("publisher");

    CheckpointStore internal store;
    CheckpointHolds internal holds;
    BondEscrow internal escrow;
    Availability internal availability;
    /// @dev A second availability contract that the vault lists as a dispute contract. It burns a quarter of each slashed self-bond,
    /// `OTHER_BOND_BURN_BPS`, instead of the launch value of half.
    Availability internal quarterBurnAvailability;

    bytes[] internal entries;
    bytes32[] internal prefixes;
    Availability.Point[] internal points;

    function setUp() public {
        _deployLiveness();
        store = vault.checkpointStore();
        vm.prank(holdsDeployer);
        holds = new CheckpointHolds(vault);
        MockUSDC usdc = MockUSDC(address(vault.usdc()));
        escrow = new BondEscrow(usdc, address(vault), BOND, 25_000e6, 25_000e6, 2_000, 8, 30 days);
        vm.prank(availabilityDeployer);
        availability = new Availability(vault, escrow, DEADLINE, GAS_RATE, BOND_BURN_BPS);
        vm.prank(otherShareDeployer);
        quarterBurnAvailability = new Availability(vault, escrow, DEADLINE, GAS_RATE, OTHER_BOND_BURN_BPS);
        usdc.mint(challenger, 10 * BOND);
        vm.startPrank(challenger);
        usdc.approve(address(availability), type(uint256).max);
        usdc.approve(address(quarterBurnAvailability), type(uint256).max);
        vm.stopPrank();
        _startTurn();
        // Alice takes the turn: her first head binds her assignment under the vault's first epoch.
        _beat();
    }

    function test_aMissedDeadlineBurnsHalfTheNamedMembersSelfBondPaysTheChallengerTheRestAndPromotes() public {
        // A liveness promotion first, so the members' standby keys rest on an epoch the strike leaves.
        _lapse();
        schedule.promote();
        _beat();
        address member = schedule.turnOf(turn).candidate;
        assertTrue(member != alice);
        _postCurrent(20);
        uint256 id = _challenge();
        uint256 bond = staking.lockedBond(member);
        assertEq(bond, MIN_BOND);
        uint256 supply = monkey.totalSupply();
        vm.warp(block.timestamp + DEADLINE);
        vm.expectEmit(address(availability));
        emit BondBurn.BondBurned(member, bond / 2);
        vm.expectEmit(address(availability));
        emit Availability.ChallengeWon(id, 2, false, member, bond);
        availability.strike(id);
        assertEq(staking.lockedBond(member), 0, "the whole bond");
        assertEq(supply - monkey.totalSupply(), bond / 2, "half burned");
        assertEq(monkey.balanceOf(challenger), bond / 2, "the rest paid to the challenger");
        assertEq(monkey.balanceOf(address(availability)), 0, "nothing kept");
        assertEq(escrow.claimable(challenger), BOND, "and its bond returned");
        assertFalse(store.hasCheckpointAt(20));
        assertEq(vault.signerEpoch(), 3, "the next member promoted in the strike");
    }

    /// @notice The strike burns the share that the contract was deployed with. Here the share is a quarter, so a
    /// contract that burned a fixed half would fail the test.
    function test_aMissedDeadlineBurnsTheShareTheContractWasDeployedWith() public {
        availability = quarterBurnAvailability;
        _postCurrent(20);
        uint256 id = _challenge();
        vm.warp(block.timestamp + DEADLINE);
        uint256 supply = monkey.totalSupply();
        vm.expectEmit(address(availability));
        emit BondBurn.BondBurned(alice, MIN_BOND / 4);
        vm.expectEmit(address(availability));
        emit Availability.ChallengeWon(id, 1, false, alice, MIN_BOND);
        availability.strike(id);
        assertEq(staking.lockedBond(alice), 0, "the whole bond");
        assertEq(supply - monkey.totalSupply(), MIN_BOND / 4, "a quarter burned");
        assertEq(monkey.balanceOf(challenger), MIN_BOND * 3 / 4, "the rest paid to the challenger");
        assertEq(monkey.balanceOf(address(availability)), 0, "nothing kept");
    }

    function test_aPublishedRangePaysTheNamedMemberBeyondThePublishersGas() public {
        _postCurrent(20);
        uint256 id = _challenge();
        availability.bound(id, RangeBuilder.bounds(points, 0));
        bytes memory pieces = RangeBuilder.pieces(entries);
        uint256 gas = abi.encodeCall(Availability.publish, (id, pieces)).length * GAS_RATE;
        vm.expectEmit(address(availability));
        emit Availability.ChallengeLost(id, publisher, true, gas, alice, BOND - gas);
        vm.prank(publisher);
        availability.publish(id, pieces);
        assertEq(escrow.claimable(publisher), gas);
        assertEq(escrow.claimable(alice), BOND - gas);
        assertEq(staking.lockedBond(alice), MIN_BOND, "no slash");
    }

    /// @notice A strike sent with too little gas for the slash of the named member's self-bond reverts and changes
    /// nothing; with enough, it slashes.
    function test_aStrikeStarvedOfGasForTheSelfBondSlashReverts() public {
        _postCurrent(20);
        uint256 id = _challenge();
        vm.warp(block.timestamp + DEADLINE);
        bytes memory strike = abi.encodeCall(Availability.strike, (id));
        // The least gas that takes the strike past its own calls reaches the slash with too little left for it.
        (uint256 low, uint256 high) = (0, 1_000_000);
        while (low < high) {
            uint256 middle = (low + high) / 2;
            (bool ok, bytes memory reason) = address(availability).call{gas: middle}(strike);
            if (!ok && reason.length == 0) low = middle + 1;
            else high = middle;
        }
        (bool landed, bytes memory refusal) = address(availability).call{gas: low}(strike);
        assertFalse(landed);
        assertEq(refusal, abi.encodeWithSelector(Availability.BondSlashFailed.selector, id, alice));
        assertTrue(store.hasCheckpointAt(20), "the refused strike struck nothing");
        assertEq(staking.lockedBond(alice), MIN_BOND);
        availability.strike(id);
        assertFalse(store.hasCheckpointAt(20));
        assertEq(staking.lockedBond(alice), 0, "the whole bond");
        assertEq(monkey.balanceOf(challenger), MIN_BOND / 2, "half paid to the challenger");
    }

    /// @notice A member can challenge its own range before it withholds one. It still loses half its self-bond,
    /// because the strike burns half and pays it only the rest.
    function test_aMemberThatChallengesItsOwnRangeWinsBackOnlyHalfItsSelfBond() public {
        _postCurrent(20);
        MockUSDC usdc = MockUSDC(address(vault.usdc()));
        usdc.mint(alice, BOND);
        vm.prank(alice);
        usdc.approve(address(availability), BOND);
        vm.prank(alice);
        uint256 id = availability.challenge(20, 0, BOND);
        uint256 before = monkey.balanceOf(alice);
        uint256 supply = monkey.totalSupply();
        vm.warp(block.timestamp + DEADLINE);
        availability.strike(id);
        assertEq(staking.lockedBond(alice), 0, "the whole bond slashed");
        assertEq(monkey.balanceOf(alice) - before, MIN_BOND / 2, "only half of it back");
        assertEq(supply - monkey.totalSupply(), MIN_BOND / 2, "the other half burned");
        assertEq(escrow.claimable(alice), BOND, "its challenge bond returned");
    }

    /// @notice A self-bond slash that fails with no reason reverts the strike, while one the staking contract refuses
    /// with a reason leaves the strike to land with nothing slashed.
    function test_aSelfBondSlashThatFailsWithNoReasonRevertsTheStrike() public {
        _postCurrent(20);
        uint256 id = _challenge();
        vm.warp(block.timestamp + DEADLINE);
        vm.mockCallRevert(address(staking), abi.encodeWithSelector(staking.slashBond.selector), "");
        vm.expectRevert(abi.encodeWithSelector(Availability.BondSlashFailed.selector, id, alice));
        availability.strike(id);
        vm.mockCallRevert(address(staking), abi.encodeWithSelector(staking.slashBond.selector), "refused");
        vm.expectEmit(address(availability));
        emit Availability.ChallengeWon(id, 1, false, alice, 0);
        availability.strike(id);
        vm.clearMockedCalls();
        assertFalse(store.hasCheckpointAt(20));
        assertEq(staking.lockedBond(alice), MIN_BOND, "nothing slashed");
        assertEq(escrow.claimable(challenger), BOND);
    }

    // ── Helpers ──

    function _moreDisputes() internal override returns (address[] memory more) {
        more = new address[](2);
        more[0] = vm.computeCreateAddress(availabilityDeployer, vm.getNonce(availabilityDeployer));
        more[1] = vm.computeCreateAddress(otherShareDeployer, vm.getNonce(otherShareDeployer));
    }

    function _vaultHolds() internal override returns (CheckpointHolds) {
        return CheckpointHolds(vm.computeCreateAddress(holdsDeployer, vm.getNonce(holdsDeployer)));
    }

    function _challenge() internal returns (uint256 id) {
        uint256 bond = escrow.bondOf(BondEscrow.Kind.Availability);
        vm.prank(challenger);
        id = availability.challenge(20, 0, bond);
    }

    /// @dev Posts the first checkpoint, at `seq`, over a log of tick commands, signed by the vault's signer under the
    /// turn's current assignment.
    function _postCurrent(uint64 seq) internal {
        for (uint64 s; s <= seq; ++s) {
            bytes memory entry = RangeBuilder.tick(s);
            entries.push(entry);
            prefixes.push(RangeBuilder.extend(s == 0 ? bytes32(0) : prefixes[s - 1], RangeBuilder.identity(entry)));
        }
        points.push(Availability.Point(0, bytes32(0)));
        points.push(Availability.Point(seq, prefixes[seq]));
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, seq, keccak256("root"));
        LogHeads.HeadV2 memory head = _nextHead();
        (c.turn, c.position, c.release, c.generation) = (head.turn, head.position, head.release, head.generation);
        (c.prefix, c.points) = (prefixes[seq], RangeBuilder.root(points));
        (uint8 v, bytes32 r, bytes32 s_) = vm.sign(_signerKey(), checkpointDigestOf(address(vault), c));
        store.postCheckpoint(c, abi.encodePacked(r, s_, v), UNCHECKED_PQ);
    }
}
