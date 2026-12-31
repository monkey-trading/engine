// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Availability} from "../src/Availability.sol";
import {BondEscrow} from "../src/BondEscrow.sol";
import {CheckpointHolds} from "../src/CheckpointHolds.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {MemberLimitTest} from "./helpers/MemberLimitTest.sol";
import {checkpointDigestOf, nextCheckpoint} from "./helpers/CheckpointSigning.sol";
import {RangeBuilder} from "./helpers/RangeBuilder.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {LogHeads} from "../src/LogHeads.sol";
import {BOND_BURN_BPS} from "./helpers/BondBurnTerms.sol";

/// A strike of an unanswered availability challenge that pauses the vault keeps gas for its promotion, as `FaultProof`'s
/// does: at the member limit, with every member read in full before the one promoted, the strike that passes the reserve
/// check completes its promotion, and one that does not reverts `PromotionGasShort` and changes nothing.
contract AvailabilityPromotionTest is MemberLimitTest {
    uint256 internal constant BOND = 5_000e6;
    uint64 internal constant DEADLINE = 2 hours;

    address internal holdsDeployer = makeAddr("holds deployer");
    address internal availabilityDeployer = makeAddr("availability deployer");
    address internal challenger = makeAddr("challenger");

    CheckpointStore internal store;
    CheckpointHolds internal holds;
    BondEscrow internal escrow;
    Availability internal availability;

    bytes[] internal entries;
    bytes32[] internal prefixes;
    Availability.Point[] internal points;

    /// @notice A promotion at the member limit completes within the reserve: given the least gas that passes the reserve
    /// check, the strike promotes the last member the scan reaches, and with one gas less it reverts.
    function test_aStrikesPromotionAtTheMemberLimitCompletesWithinItsReserve() public {
        _deployLiveness();
        store = vault.checkpointStore();
        vm.prank(holdsDeployer);
        holds = new CheckpointHolds(vault);
        MockUSDC usdc = MockUSDC(address(vault.usdc()));
        escrow = new BondEscrow(usdc, address(vault), BOND, 25_000e6, 25_000e6, 2_000, 8, 30 days);
        vm.prank(availabilityDeployer);
        availability = new Availability(vault, escrow, DEADLINE, 64, BOND_BURN_BPS);
        usdc.mint(challenger, 10 * BOND);
        vm.prank(challenger);
        usdc.approve(address(availability), type(uint256).max);

        address late = _atTheMemberLimit();
        _postCurrent(20);
        uint256 bond = escrow.bondOf(BondEscrow.Kind.Availability);
        vm.prank(challenger);
        uint256 id = availability.challenge(20, 0, bond);
        vm.warp(block.timestamp + DEADLINE);
        bytes memory strike = abi.encodeCall(Availability.strike, (id));

        uint256 snapshot = vm.snapshotState();
        (uint256 low, uint256 high) = (availability.PROMOTION_GAS(), 30_000_000);
        while (low < high) {
            uint256 mid = (low + high) / 2;
            _coolStrike();
            (bool ok, bytes memory reason) = address(availability).call{gas: mid}(strike);
            bool short = !ok && bytes4(reason) == Availability.PromotionGasShort.selector;
            assertTrue(ok || short, "the strike fails only on its reserve");
            vm.revertToState(snapshot);
            if (short) low = mid + 1;
            else high = mid;
        }
        _coolStrike();
        (bool shortOk, bytes memory shortReason) = address(availability).call{gas: low - 1}(strike);
        assertFalse(shortOk);
        assertEq(bytes4(shortReason), Availability.PromotionGasShort.selector);
        assertEq(vault.signerEpoch(), 2, "the refused strike promoted nothing");
        assertTrue(store.hasCheckpointAt(20), "and struck nothing");
        _coolStrike();
        (bool landed,) = address(availability).call{gas: low}(strike);
        assertTrue(landed);
        emit log_named_uint("the least gas a pausing availability strike lands with at the member limit", low);
        assertEq(vault.signerEpoch(), 3, "the promotion completed within the reserve");
        assertEq(schedule.turnOf(turn).candidate, late);
    }

    // ── Helpers ──

    function _moreDisputes() internal override returns (address[] memory more) {
        more = new address[](1);
        more[0] = vm.computeCreateAddress(availabilityDeployer, vm.getNonce(availabilityDeployer));
    }

    function _vaultHolds() internal override returns (CheckpointHolds) {
        return CheckpointHolds(vm.computeCreateAddress(holdsDeployer, vm.getNonce(holdsDeployer)));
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

    /// @dev Cools every contract a strike and its promotion read, as a strike's own transaction finds them.
    function _coolStrike() internal {
        _coolPromotion();
        vm.cool(address(availability));
        vm.cool(address(escrow));
        vm.cool(address(holds));
    }
}
