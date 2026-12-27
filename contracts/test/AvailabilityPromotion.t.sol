// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {StdStorage, stdStorage} from "forge-std/Test.sol";

import {Availability} from "../src/Availability.sol";
import {BondEscrow} from "../src/BondEscrow.sol";
import {CheckpointHolds} from "../src/CheckpointHolds.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {OperatorRegistry} from "../src/OperatorRegistry.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";
import {checkpointDigestOf, nextCheckpoint} from "./helpers/CheckpointSigning.sol";
import {RangeBuilder} from "./helpers/RangeBuilder.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {LogHeads} from "../src/LogHeads.sol";

/// A strike of an unanswered availability challenge that pauses the vault keeps gas for its promotion, as `FaultProof`'s
/// does: at the member limit, with every member read in full before the one promoted, the strike that passes the reserve
/// check completes its promotion, and one that does not reverts `PromotionGasShort` and changes nothing.
contract AvailabilityPromotionTest is LivenessTest {
    using stdStorage for StdStorage;

    uint256 internal constant BOND = 5_000e6;
    uint64 internal constant DEADLINE = 2 hours;

    StdStorage internal slots;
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
        availability = new Availability(vault, escrow, DEADLINE, 64);
        usdc.mint(challenger, 10 * BOND);
        vm.prank(challenger);
        usdc.approve(address(availability), type(uint256).max);

        OperatorRegistry.Parameters memory wide = _parameters();
        wide.maxCandidates = uint16(registry.CANDIDATE_LIMIT());
        wide.eligibilityBps = 0;
        _govern(address(registry), abi.encodeCall(OperatorRegistry.setParameters, (wide)));
        for (uint256 i = 0; i < registry.CANDIDATE_LIMIT(); ++i) {
            _longestCandidate(makeAddr(string(abi.encode("member", i))), MIN_BOND + i * 1e18, i + 1);
        }
        // The named operator takes the one place beyond the cap.
        _longestCandidate(deployerKey, MIN_BOND, 0);
        _setRotation(true);
        _closeNext();
        setId = schedule.pendingSetId();
        (, uint64 effectiveAt, address[] memory members,) = schedule.setOf(setId);
        assertEq(members.length, registry.CANDIDATE_LIMIT() + 1);
        vm.warp(effectiveAt);
        turn = _nextTurn() + 1;
        seed = keccak256("the member limit's seed");
        _relay(turn, seed);
        _draw(turn);
        vm.warp(schedule.boundary(turn));
        _beat();
        // A liveness promotion first, so the members' keys rest on an epoch the strike leaves.
        _lapse();
        schedule.promote();
        assertEq(vault.signerEpoch(), 2);
        _beat();
        // Every key but the last member's the scan reaches reads as one the vault once installed, which it refuses
        // after every other check, so the scan reads every member in full before it finds the one it promotes.
        address late = _lastReached(members.length);
        for (uint256 i = 0; i < members.length; ++i) {
            if (members[i] == late || schedule.heldTurn(turn, members[i])) continue;
            (address key,,,,) = schedule.standbyOf(members[i]);
            slots.target(address(vault)).sig("wasSigner(address)").with_key(key).checked_write(true);
            assertEq(schedule.promotable(members[i]), address(0));
        }
        _postCurrent(20);
        vm.prank(challenger);
        uint256 id = availability.challenge(20, 0);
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

    /// @dev Registers `candidate` with the longest hostname and handover endpoint the registry takes, delegating its own
    /// stake to itself.
    function _longestCandidate(address candidate, uint256 stake, uint256 seed_) internal {
        _stake(candidate, stake);
        bytes memory authorization = _authorization(candidate);
        bytes memory pqAuthorization = _pqAuthorization(candidate);
        OperatorRegistry.Registration memory registration = _registration(_key(candidate), MIN_BOND, seed_);
        registration.apiHostname = string(_filled(253, "a"));
        registration.handoverEndpoint = string(_filled(512, "h"));
        vm.prank(candidate);
        registry.register(registration, authorization, pqAuthorization);
        _govern(
            address(registry),
            abi.encodeCall(OperatorRegistry.setReleaseApproval, (candidate, _digest(seed_), CONFIG, true))
        );
        _registerStandby(candidate);
        _delegate(candidate, candidate);
    }

    function _filled(uint256 length, bytes1 fill) internal pure returns (bytes memory filled) {
        filled = new bytes(length);
        for (uint256 i = 0; i < length; ++i) {
            filled[i] = fill;
        }
    }

    /// @dev Of the members a struck promotion in `turn` may name, those that held no assignment of it, the one its scan
    /// reaches last.
    function _lastReached(uint256 count) internal view returns (address late) {
        uint16 current = schedule.turnOf(turn).position;
        uint16 weighted = schedule.MAX_DRAW_POSITIONS();
        uint256 last = (current < weighted ? weighted - 1 : current) + count;
        address[] memory reached = new address[](count);
        uint256 found;
        for (uint256 position = current + 1; position <= last; ++position) {
            address member = schedule.memberAt(setId, seed, turn, uint16(position));
            if (schedule.heldTurn(turn, member)) continue;
            bool seen;
            for (uint256 i = 0; i < found && !seen; ++i) {
                seen = reached[i] == member;
            }
            if (!seen) (reached[found++], late) = (member, member);
        }
    }

    /// @dev Cools every contract a strike and its promotion read, as a strike's own transaction finds them.
    function _coolStrike() internal {
        vm.cool(address(availability));
        vm.cool(address(vault));
        vm.cool(address(store));
        vm.cool(address(schedule));
        vm.cool(address(registry));
        vm.cool(address(logHeads));
        vm.cool(address(staking));
        vm.cool(address(vault.pqVerifier()));
        vm.cool(address(ARB));
        vm.cool(address(escrow));
        vm.cool(address(holds));
    }
}
