// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {CheckpointStore} from "../src/CheckpointStore.sol";
import {FaultProof} from "../src/FaultProof.sol";
import {GovernanceRecord} from "../src/GovernanceRecord.sol";
import {BondBurn} from "../src/BondBurn.sol";
import {BondHoldStore} from "../src/BondHolds.sol";
import {InputProof} from "../src/InputProof.sol";
import {DepositInputs} from "../src/DepositInputs.sol";
import {InputRecords} from "../src/InputRecords.sol";
import {LogHeads} from "../src/LogHeads.sol";
import {ParameterVote} from "../src/ParameterVote.sol";
import {StrikeReward} from "../src/StrikeReward.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {nextCheckpoint, signCheckpoint} from "./helpers/CheckpointSigning.sol";
import {BOND_BURN_BPS, OTHER_BOND_BURN_BPS} from "./helpers/BondBurnTerms.sol";

/// `InputProof`: a checkpoint the vault holds, whose counters contradict a source's own records, counts fewer of a
/// source's events than an earlier held checkpoint, or leaves out an event older than the allowed lag, is struck on
/// one call. A stored digest of zero commits six zero counters. The strike slashes its turn's member's self-bond. The
/// input proof holds half of the bond for the member's appeal and pays the rest to the earliest committed recipient.
/// Honest counters, an old count with its true hash, an event within the lag, counters the stored digest does not
/// commit, a struck or unposted checkpoint, and a source that does not resolve or count prove nothing. A strike that
/// pauses the vault keeps gas for its promotion and promotes.
contract InputProofTest is LivenessTest {
    using InputProofCounters for InputProof.InputCounter[6];

    /// @dev Production's interim lag.
    uint64 internal constant LAG = 12 hours;

    address internal payee = makeAddr("payee");
    address internal copier = makeAddr("copier");
    CheckpointStore internal store;
    InputProof internal proof;
    ParameterVote internal vote;

    function setUp() public {
        _deploy(true);
    }

    /// @dev The fixture, with the schedule's governance record naming the vote and the fault proof when `recorded`.
    function _deploy(bool recorded) internal {
        _deploy(recorded, BOND_BURN_BPS);
    }

    /// @dev Deploys the fixture with an input proof that holds `bondBurnBps` basis points of each slashed self-bond for
    /// the member's appeal.
    /// When `recorded` is true, the schedule's governance record lists the vote and the fault proof.
    function _deploy(bool recorded, uint16 bondBurnBps) internal {
        _deployLiveness();
        store = vault.checkpointStore();
        proof = new InputProof(vault, LAG, bondBurnBps);
        _govern(address(store), abi.encodeCall(CheckpointStore.addDisputeContract, (address(proof))));
        vote = new ParameterVote(schedule, 3 days, 1 hours);
        if (recorded) {
            _govern(
                address(schedule.governanceRecord()),
                abi.encodeCall(GovernanceRecord.setGovernanceContracts, (vote, faultProof))
            );
        }
        _startTurn();
        // Alice takes the turn: her first head binds her assignment under the vault's first epoch.
        _beat();
        // An event of every source that counts: stakes, rotation, the set and the draw happened already.
        _pass();
        _proveFault();
    }

    // ── Construction ──

    function test_theBurnShareRunsFromOneBasisPointToOneShortOfTheWhole() public {
        assertEq(proof.bondBurnBps(), BOND_BURN_BPS);
        vm.expectRevert(abi.encodeWithSelector(BondBurn.InvalidBondBurn.selector, 0));
        new InputProof(vault, LAG, 0);
        vm.expectRevert(abi.encodeWithSelector(BondBurn.InvalidBondBurn.selector, 10_000));
        new InputProof(vault, LAG, 10_000);
        assertEq(new InputProof(vault, LAG, 1).bondBurnBps(), 1);
        assertEq(new InputProof(vault, LAG, 9_999).bondBurnBps(), 9_999);
    }

    function test_theAllowedLagIsBoundedFromAnHourToAWeek() public {
        vm.expectRevert(abi.encodeWithSelector(InputProof.InvalidAllowedLag.selector, uint64(1 hours - 1)));
        new InputProof(vault, 1 hours - 1, BOND_BURN_BPS);
        vm.expectRevert(abi.encodeWithSelector(InputProof.InvalidAllowedLag.selector, uint64(7 days + 1)));
        new InputProof(vault, 7 days + 1, BOND_BURN_BPS);
        assertEq(new InputProof(vault, 1 hours, BOND_BURN_BPS).allowedLag(), 1 hours);
        assertEq(new InputProof(vault, 7 days, BOND_BURN_BPS).allowedLag(), 7 days);
    }

    /// The digest is `engine.inputs.v1`, then each source's count as 8 bytes big-endian and its hash, 256 bytes.
    function test_theInputsDigestPacksEachCountAndHashInOrder() public view {
        InputProof.InputCounter[6] memory counters = _honest();
        bytes memory packed = bytes("engine.inputs.v1");
        for (uint256 i; i < 6; ++i) {
            packed = bytes.concat(packed, bytes8(counters[i].count), counters[i].hash);
        }
        assertEq(packed.length, 256);
        assertEq(proof.inputsDigest(counters), keccak256(packed));
        // The engine's own vectors (`crates/core/tests/input_counters.rs`), so both sides hold to one digest.
        InputProof.InputCounter[6] memory engine;
        engine[0] = InputProof.InputCounter(3, bytes32(uint256(0x11) * _REPEAT));
        engine[2] = InputProof.InputCounter(1, bytes32(uint256(0x22) * _REPEAT));
        engine[4] = InputProof.InputCounter(7, bytes32(uint256(0x33) * _REPEAT));
        engine[5] = InputProof.InputCounter(type(uint64).max, bytes32(uint256(0x44) * _REPEAT));
        assertEq(proof.inputsDigest(engine), 0x1ae7363a8adcab8557f88aeeb17353be702c147d94812e7e1cd48f4498b79fb5);
        InputProof.InputCounter[6] memory none;
        assertEq(proof.inputsDigest(none), 0x6516e02865e4d4a90daa38828977a881fad9f2b69560c2443f148358746dde22);
    }

    /// One byte repeated through a word: `bytes32(uint256(b) * _REPEAT)` is the word whose every byte is `b`.
    uint256 private constant _REPEAT = type(uint256).max / type(uint8).max;

    /// Each source resolves through the vault: the vault, the registry's staking contract, the registry, its schedule
    /// and the schedule's governance record's vote and fault proof contracts.
    function test_eachSourceResolvesThroughTheVault() public {
        address[6] memory sources = [
            address(vault.depositInputs()),
            address(staking),
            address(registry),
            address(schedule),
            address(vote),
            address(faultProof)
        ];
        for (uint8 s; s < 6; ++s) {
            assertEq(proof.sourceOf(s), sources[s]);
        }
        vm.expectRevert(abi.encodeWithSelector(InputProof.InvalidSource.selector, uint8(6)));
        proof.sourceOf(6);
    }

    // ── Mismatch ──

    function test_aCountPastTheSourcesStrikesAndPaysTheTurnsMember() public {
        InputProof.InputCounter[6] memory counters = _honest();
        uint8 source = proof.STAKING();
        ++counters[source].count;
        uint64 seq = _post(40, counters);
        proof.commit(proof.mismatchCommitment(seq, 1, counters, source, payee));
        vm.roll(block.number + 1);
        uint256 supply = monkey.totalSupply();
        vm.expectEmit(address(proof));
        emit InputProof.InputsProven(1, seq, address(this), InputProof.Kind.Mismatch, source, alice, payee, MIN_BOND);
        (uint64 epoch, address member, uint256 taken) = proof.proveMismatch(seq, 1, counters, source, payee);
        assertEq(epoch, 1);
        assertEq(member, alice);
        assertEq(taken, MIN_BOND);
        assertTrue(store.epochStruck(1));
        assertFalse(store.hasCheckpointAt(seq), "the checkpoint inside its window is refused");
        assertEq(staking.lockedBond(alice), 0, "her whole bond");
        assertEq(monkey.totalSupply(), supply, "nothing burned");
        assertEq(proof.holdOf(1).amount, MIN_BOND / 2, "half held for an appeal");
        assertEq(monkey.balanceOf(address(proof)), MIN_BOND, "the held half and the rest, the epoch's reward");
        (address recipient,,, uint64 settlesAt,,) = proof.rewards(1);
        assertEq(recipient, payee);
        assertEq(settlesAt, block.timestamp + store.challengeWindow());
        vm.expectRevert(abi.encodeWithSelector(StrikeReward.RewardOpen.selector, uint64(1), uint256(settlesAt)));
        proof.settle(1);
        vm.warp(settlesAt);
        vm.expectEmit(address(proof));
        emit StrikeReward.RewardPaid(1, payee, MIN_BOND / 2);
        proof.settle(1);
        assertEq(monkey.balanceOf(payee), MIN_BOND / 2);
        vm.expectRevert(abi.encodeWithSelector(StrikeReward.AlreadyPaid.selector, uint64(1)));
        proof.settle(1);
    }

    /// @notice The strike holds the share that the input proof was deployed with. Here the share is a quarter, so a
    /// contract that held a fixed half would fail the test.
    function test_aStrikeHoldsTheShareTheInputProofWasDeployedWith() public {
        _deploy(true, OTHER_BOND_BURN_BPS);
        InputProof.InputCounter[6] memory counters = _honest();
        uint8 source = proof.STAKING();
        ++counters[source].count;
        uint64 seq = _post(40, counters);
        proof.commit(proof.mismatchCommitment(seq, 1, counters, source, payee));
        vm.roll(block.number + 1);
        uint256 supply = monkey.totalSupply();
        vm.expectEmit(address(proof));
        emit BondHoldStore.BondHeld(1, alice, 1, MIN_BOND / 4);
        (,, uint256 taken) = proof.proveMismatch(seq, 1, counters, source, payee);
        assertEq(taken, MIN_BOND, "the whole bond slashed");
        assertEq(monkey.totalSupply(), supply, "nothing burned");
        assertEq(proof.holdOf(1).amount, MIN_BOND / 4, "a quarter held for an appeal");
        assertEq(monkey.balanceOf(address(proof)), MIN_BOND, "the held quarter and the rest, the epoch's reward");
        (,,, uint64 settlesAt,,) = proof.rewards(1);
        vm.warp(settlesAt);
        proof.settle(1);
        assertEq(monkey.balanceOf(payee), MIN_BOND * 3 / 4, "the rest paid to the recipient");
    }

    function test_aHashOtherThanTheSourcesStrikesForEverySourceThatCounts() public {
        uint8[5] memory sources =
            [proof.STAKING(), proof.REGISTRY(), proof.SCHEDULE(), proof.VOTE(), proof.FAULT_PROOF()];
        for (uint256 i; i < sources.length; ++i) {
            if (i > 0) setUp();
            InputProof.InputCounter[6] memory counters = _honest();
            assertGt(counters[sources[i]].count, 0, "the source counts events");
            counters[sources[i]].hash = keccak256("another history");
            uint64 seq = _post(40, counters);
            (uint64 epoch,,) = proof.proveMismatch(seq, 1, counters, sources[i], address(0));
            assertEq(epoch, 1);
            assertTrue(store.epochStruck(1));
        }
    }

    /// The source's own count and hash, an older count with the hash the source had then, and zero with no hash
    /// prove nothing: a source moves on after the checkpoint.
    function test_countsTheSourceAgreesWithProveNoMismatch() public {
        InputProof.InputCounter[6] memory counters = _honest();
        uint8 source = proof.STAKING();
        uint64 seq = _post(40, counters);
        vm.expectRevert(abi.encodeWithSelector(InputProof.NoMismatch.selector, source));
        proof.proveMismatch(seq, 1, counters, source, address(0));
        counters[source] = InputProof.InputCounter(1, staking.inputHashAt(1));
        counters[proof.SCHEDULE()] = InputProof.InputCounter(0, 0);
        seq = _post(50, counters);
        vm.expectRevert(abi.encodeWithSelector(InputProof.NoMismatch.selector, source));
        proof.proveMismatch(seq, 1, counters, source, address(0));
        uint8 scheduleSource = proof.SCHEDULE();
        vm.expectRevert(abi.encodeWithSelector(InputProof.NoMismatch.selector, scheduleSource));
        proof.proveMismatch(seq, 1, counters, scheduleSource, address(0));
        assertFalse(store.epochStruck(1));
    }

    // ── Below ──

    function test_aCountBelowAnEarlierHeldCheckpointsStrikes() public {
        InputProof.InputCounter[6] memory earlier = _honest();
        uint8 source = proof.STAKING();
        uint64 first = _post(40, earlier);
        InputProof.InputCounter[6] memory later = _honest();
        later[source] =
            InputProof.InputCounter(earlier[source].count - 1, staking.inputHashAt(earlier[source].count - 1));
        uint64 second = _post(50, later);
        // Each counter alone agrees with the source: only the fall proves.
        vm.expectRevert(abi.encodeWithSelector(InputProof.NoMismatch.selector, source));
        proof.proveMismatch(second, 1, later, source, address(0));
        proof.commit(proof.belowCommitment(second, 1, later, first, earlier, source, payee));
        vm.roll(block.number + 1);
        (uint64 epoch, address member, uint256 taken) =
            proof.proveBelow(second, 1, later, first, earlier, source, payee);
        assertEq(epoch, 1);
        assertEq(member, alice);
        assertEq(taken, MIN_BOND);
        assertTrue(store.epochStruck(1));
    }

    /// A fall across signer epochs, or between two assignments of one epoch, shows no single member signed a false
    /// checkpoint, so it proves nothing: a proof names one epoch, under which the other epoch's checkpoint is unknown.
    function test_aFallAcrossEpochsOrAssignmentsProvesNothing() public {
        InputProof.InputCounter[6] memory earlier = _honest();
        uint8 source = proof.REGISTRY();
        InputProof.InputCounter[6] memory later = _honest();
        later[source] =
            InputProof.InputCounter(earlier[source].count - 1, registry.inputHashAt(earlier[source].count - 1));
        uint64 first = _post(40, earlier);
        // Another position, then another turn, under the same epoch.
        CheckpointStore.Checkpoint memory other = _checkpoint(50, later);
        other.position += 1;
        _postCheckpoint(other);
        vm.expectRevert(abi.encodeWithSelector(InputProof.DifferentAssignment.selector, first, uint64(50)));
        proof.proveBelow(50, 1, later, first, earlier, source, address(0));
        other = _checkpoint(60, later);
        other.turn += 1;
        _postCheckpoint(other);
        vm.expectRevert(abi.encodeWithSelector(InputProof.DifferentAssignment.selector, first, uint64(60)));
        proof.proveBelow(60, 1, later, first, earlier, source, address(0));
        // The next epoch's checkpoint, even one naming the same turn and position.
        CheckpointStore.Stored memory signed = store.checkpointAt(first);
        _lapse();
        schedule.promote();
        _beat();
        other = _checkpoint(70, later);
        (other.turn, other.position) = (signed.turn, signed.position);
        _postCheckpoint(other);
        vm.expectRevert(abi.encodeWithSelector(InputProof.UnknownCheckpoint.selector, first, uint64(2)));
        proof.proveBelow(70, 2, later, first, earlier, source, address(0));
        vm.expectRevert(abi.encodeWithSelector(InputProof.UnknownCheckpoint.selector, uint64(70), uint64(1)));
        proof.proveBelow(70, 1, later, first, earlier, source, address(0));
        assertFalse(store.epochStruck(1) || store.epochStruck(2));
    }

    function test_noFallOrNoEarlierHeldCheckpointProvesBelow() public {
        InputProof.InputCounter[6] memory counters = _honest();
        uint8 source = proof.STAKING();
        uint64 first = _post(40, counters);
        uint64 second = _post(50, counters);
        vm.expectRevert(abi.encodeWithSelector(InputProof.NotBelow.selector, source));
        proof.proveBelow(second, 1, counters, first, counters, source, address(0));
        vm.expectRevert(abi.encodeWithSelector(InputProof.NotEarlier.selector, second, first));
        proof.proveBelow(first, 1, counters, second, counters, source, address(0));
        vm.expectRevert(abi.encodeWithSelector(InputProof.NotEarlier.selector, first, first));
        proof.proveBelow(first, 1, counters, first, counters, source, address(0));
        vm.expectRevert(abi.encodeWithSelector(InputProof.UnknownCheckpoint.selector, uint64(30), uint64(1)));
        proof.proveBelow(second, 1, counters, 30, counters, source, address(0));
        InputProof.InputCounter[6] memory other = _honest();
        ++other[source].count;
        vm.expectRevert(abi.encodeWithSelector(InputProof.CountersMismatch.selector, first));
        proof.proveBelow(second, 1, counters, first, other, source, address(0));
    }

    /// A fall proves whatever the source's records hold: it reads no source.
    function test_aFallProvesWhateverTheSource() public {
        uint8 source = proof.VAULT();
        InputProof.InputCounter[6] memory earlier = _honest();
        earlier[source] = InputProof.InputCounter(3, keccak256("three deposits"));
        uint64 first = _post(40, earlier);
        InputProof.InputCounter[6] memory later = _honest();
        later[source] = InputProof.InputCounter(2, keccak256("two deposits"));
        uint64 second = _post(50, later);
        proof.proveBelow(second, 1, later, first, earlier, source, address(0));
        assertTrue(store.epochStruck(1));
    }

    // ── Stale ──

    function test_anEventOlderThanTheLagLeftOutIsStaleAndWithinItIsNot() public {
        InputProof.InputCounter[6] memory counters = _honest();
        uint8 source = proof.STAKING();
        _stake(makeAddr("late staker"), 1e18);
        uint64 index = uint64(staking.inputCount());
        uint256 emittedAt = staking.inputTimeAt(index);
        // Stamped at the lag's end, to the last millisecond: within it.
        vm.warp(emittedAt + LAG);
        uint64 seq = _postStamped(40, counters, uint64((emittedAt + LAG) * 1000 + 999));
        vm.expectRevert(abi.encodeWithSelector(InputProof.NotStale.selector, source, index));
        proof.proveStale(seq, 1, counters, source, index, address(0));
        // A second later, past it.
        vm.warp(emittedAt + LAG + 1);
        seq = _post(50, counters);
        proof.commit(proof.staleCommitment(seq, 1, counters, source, index, payee));
        vm.roll(block.number + 1);
        vm.expectEmit(address(proof));
        emit InputProof.InputsProven(1, seq, address(this), InputProof.Kind.Stale, source, alice, payee, MIN_BOND);
        proof.proveStale(seq, 1, counters, source, index, payee);
        assertTrue(store.epochStruck(1));
    }

    function test_aCountedOrUnemittedEventIsNotStale() public {
        InputProof.InputCounter[6] memory counters = _honest();
        uint8 source = proof.STAKING();
        uint64 count = counters[source].count;
        vm.warp(block.timestamp + 30 days);
        uint64 seq = _post(40, counters);
        vm.expectRevert(abi.encodeWithSelector(InputProof.NotStale.selector, source, count));
        proof.proveStale(seq, 1, counters, source, count, address(0));
        vm.expectRevert(abi.encodeWithSelector(InputProof.NotStale.selector, source, count + 1));
        proof.proveStale(seq, 1, counters, source, count + 1, address(0));
        vm.expectRevert(abi.encodeWithSelector(InputProof.NotStale.selector, source, uint64(0)));
        proof.proveStale(seq, 1, counters, source, 0, address(0));
        // Every source's earliest event, counted, a month old.
        counters[source] = InputProof.InputCounter(0, 0);
        seq = _post(50, counters);
        proof.proveStale(seq, 1, counters, source, 1, address(0));
        assertTrue(store.epochStruck(1));
    }

    // ── What proves nothing ──

    function test_countersThatAreNotTheStoredDigestsPreimageProveNothing() public {
        InputProof.InputCounter[6] memory counters = _honest();
        uint64 seq = _post(40, counters);
        InputProof.InputCounter[6] memory forged = _honest();
        uint8 source = proof.STAKING();
        ++forged[source].count;
        vm.expectRevert(abi.encodeWithSelector(InputProof.CountersMismatch.selector, seq));
        proof.proveMismatch(seq, 1, forged, source, address(0));
        vm.expectRevert(abi.encodeWithSelector(InputProof.CountersMismatch.selector, seq));
        proof.proveStale(seq, 1, forged, source, forged[source].count, address(0));
        vm.expectRevert(abi.encodeWithSelector(InputProof.CountersMismatch.selector, seq));
        proof.proveBelow(seq, 1, forged, seq - 1, counters, source, address(0));
    }

    // ── A zero digest ──

    /// A checkpoint whose stored digest is zero commits six zero counters and nothing else: those prove it stale once
    /// a source's event is older than the lag, any other counters are refused, the honest ones included, and zero
    /// counters agree with every source on a mismatch.
    function test_aZeroDigestCommitsSixZeroCountersAndIsStale() public {
        InputProof.InputCounter[6] memory zeros;
        InputProof.InputCounter[6] memory honest = _honest();
        uint8 source = proof.STAKING();
        assertGt(block.timestamp, staking.inputTimeAt(1) + LAG, "the first stake is older than the lag");
        uint64 seq = _postZero(40);
        vm.expectRevert(abi.encodeWithSelector(InputProof.CountersMismatch.selector, seq));
        proof.proveStale(seq, 1, honest, source, 1, address(0));
        InputProof.InputCounter[6] memory one;
        one[proof.VAULT()].hash = keccak256("not zero");
        vm.expectRevert(abi.encodeWithSelector(InputProof.CountersMismatch.selector, seq));
        proof.proveStale(seq, 1, one, source, 1, address(0));
        vm.expectRevert(abi.encodeWithSelector(InputProof.NoMismatch.selector, source));
        proof.proveMismatch(seq, 1, zeros, source, address(0));
        proof.commit(proof.staleCommitment(seq, 1, zeros, source, 1, payee));
        vm.roll(block.number + 1);
        (uint64 epoch, address member, uint256 taken) = proof.proveStale(seq, 1, zeros, source, 1, payee);
        assertEq(epoch, 1);
        assertEq(member, alice);
        assertEq(taken, MIN_BOND);
        assertTrue(store.epochStruck(1));
    }

    /// A zero digest's strike keeps it under zero, so a committed proof with its six zero counters still reads it once
    /// a strike landed first has refused it.
    function test_aStruckZeroDigestIsReadAsKept() public {
        InputProof.InputCounter[6] memory zeros;
        uint8 source = proof.STAKING();
        uint64 seq = _postZero(40);
        proof.commit(proof.staleCommitment(seq, 1, zeros, source, 1, payee));
        vm.roll(block.number + 1);
        vm.prank(alice);
        proof.proveStale(seq, 1, zeros, source, 1, address(0));
        assertFalse(store.hasCheckpointAt(seq));
        (,, uint256 taken) = proof.proveStale(seq, 1, zeros, source, 1, payee);
        assertEq(taken, MIN_BOND);
    }

    /// Within the lag of a source's first event, a zero digest is not stale about it.
    function test_aZeroDigestWithinTheLagIsNotStale() public {
        InputProof.InputCounter[6] memory zeros;
        uint8 source = proof.FAULT_PROOF();
        uint64 seq = _postZero(40);
        assertLe(block.timestamp, faultProof.inputTimeAt(1) + LAG);
        vm.expectRevert(abi.encodeWithSelector(InputProof.NotStale.selector, source, uint64(1)));
        proof.proveStale(seq, 1, zeros, source, 1, address(0));
    }

    function test_aZeroDigestAfterAnEarlierNonZeroCheckpointIsBelowIt() public {
        InputProof.InputCounter[6] memory zeros;
        InputProof.InputCounter[6] memory earlier = _honest();
        uint8 source = proof.REGISTRY();
        uint64 first = _post(40, earlier);
        uint64 second = _postZero(50);
        vm.expectRevert(abi.encodeWithSelector(InputProof.CountersMismatch.selector, second));
        proof.proveBelow(second, 1, earlier, first, earlier, source, address(0));
        (uint64 epoch,,) = proof.proveBelow(second, 1, zeros, first, earlier, source, address(0));
        assertEq(epoch, 1);
        assertTrue(store.epochStruck(1));
    }

    /// An unposted checkpoint proves nothing, nor does a struck one but with the counters its strike kept it under.
    function test_anUnpostedCheckpointOrOneNoStrikeKeptProvesNothing() public {
        InputProof.InputCounter[6] memory counters = _honest();
        uint8 source = proof.STAKING();
        ++counters[source].count;
        vm.expectRevert(abi.encodeWithSelector(InputProof.UnknownCheckpoint.selector, uint64(40), uint64(1)));
        proof.proveMismatch(40, 1, counters, source, address(0));
        uint64 seq = _post(40, counters);
        // Held, but not under another epoch.
        vm.expectRevert(abi.encodeWithSelector(InputProof.UnknownCheckpoint.selector, seq, uint64(2)));
        proof.proveMismatch(seq, 2, counters, source, address(0));
        proof.proveMismatch(seq, 1, counters, source, address(0));
        assertFalse(store.hasCheckpointAt(seq), "refused");
        (,, uint64 stamp) = proof.struck(seq, 1, counters.digest());
        assertGt(stamp, 0, "kept");
        InputProof.InputCounter[6] memory other = _honest();
        other[source].count += 2;
        vm.expectRevert(abi.encodeWithSelector(InputProof.UnknownCheckpoint.selector, seq, uint64(1)));
        proof.proveMismatch(seq, 1, other, source, address(0));
    }

    /// A governance record not filled names no vote or fault proof: such a source resolves to nothing and proves no
    /// mismatch and nothing stale, though each has emitted events; a source past the last is refused.
    function test_aSourceThatResolvesToNothingIsNotProvable() public {
        _deploy(false);
        (uint8 voteSource, uint8 faultSource) = (proof.VOTE(), proof.FAULT_PROOF());
        assertEq(proof.sourceOf(voteSource), address(0));
        assertEq(proof.sourceOf(faultSource), address(0));
        assertEq(vote.inputCount(), 1);
        assertEq(faultProof.inputCount(), 1);
        InputProof.InputCounter[6] memory counters = _honest();
        counters[voteSource] = InputProof.InputCounter(2, keccak256("an invented proposal"));
        vm.warp(block.timestamp + 30 days);
        uint64 seq = _post(40, counters);
        vm.expectRevert(abi.encodeWithSelector(InputProof.NotProvable.selector, voteSource));
        proof.proveMismatch(seq, 1, counters, voteSource, address(0));
        vm.expectRevert(abi.encodeWithSelector(InputProof.NotProvable.selector, faultSource));
        proof.proveStale(seq, 1, counters, faultSource, 1, address(0));
        vm.expectRevert(abi.encodeWithSelector(InputProof.InvalidSource.selector, uint8(6)));
        proof.proveMismatch(seq, 1, counters, 6, address(0));
        vm.expectRevert(abi.encodeWithSelector(InputProof.InvalidSource.selector, uint8(6)));
        proof.proveBelow(seq, 1, counters, seq - 1, counters, 6, address(0));
        assertFalse(store.epochStruck(1));
    }

    /// A source that resolves to an account with no code proves nothing.
    function test_aSourceWithNoCodeIsNotProvable() public {
        InputProof.InputCounter[6] memory counters = _honest();
        uint8 source = proof.VAULT();
        counters[source] = InputProof.InputCounter(1, keccak256("a deposit"));
        uint64 seq = _post(40, counters);
        vm.mockCall(
            address(vault), abi.encodeWithSelector(vault.depositInputs.selector), abi.encode(makeAddr("no code"))
        );
        vm.expectRevert(abi.encodeWithSelector(InputProof.NotProvable.selector, source));
        proof.proveMismatch(seq, 1, counters, source, address(0));
        assertFalse(store.epochStruck(1));
    }

    // ── The vault's deposits ──

    /// An invented deposit, counted past the vault's or under another hash, is struck; the vault's own count and hash
    /// are not.
    function test_anInventedDepositIsStruckAndHonestDepositsAreNot() public {
        uint8 source = proof.VAULT();
        for (uint256 i; i < 2; ++i) {
            if (i > 0) setUp();
            _deposit(makeAddr("trader"));
            InputProof.InputCounter[6] memory honest = _honest();
            assertEq(honest[source].count, 1);
            uint64 seq = _post(40, honest);
            vm.expectRevert(abi.encodeWithSelector(InputProof.NoMismatch.selector, source));
            proof.proveMismatch(seq, 1, honest, source, address(0));
            InputProof.InputCounter[6] memory invented = _honest();
            if (i == 0) invented[source] = InputProof.InputCounter(2, keccak256("an invented deposit"));
            else invented[source].hash = keccak256("another deposit");
            seq = _post(50, invented);
            (uint64 epoch, address member,) = proof.proveMismatch(seq, 1, invented, source, address(0));
            assertEq(epoch, 1);
            assertEq(member, alice);
            assertTrue(store.epochStruck(1));
        }
    }

    function test_aDepositOlderThanTheLagLeftOutIsStale() public {
        uint8 source = proof.VAULT();
        InputProof.InputCounter[6] memory before = _honest();
        _deposit(makeAddr("trader"));
        DepositInputs deposits = vault.depositInputs();
        vm.warp(deposits.inputTimeAt(1) + LAG + 1);
        uint64 seq = _post(40, before);
        proof.proveStale(seq, 1, before, source, 1, address(0));
        assertTrue(store.epochStruck(1));
    }

    /// A source answering anything but one word, or reverting, proves nothing, and a source's proof reads no other
    /// source: one whose resolution reverts leaves the others provable.
    function test_anOddSourceProvesNothingAndBlocksNoOther() public {
        InputProof.InputCounter[6] memory counters = _honest();
        uint8 source = proof.STAKING();
        ++counters[source].count;
        uint64 seq = _post(40, counters);
        vm.mockCall(address(staking), abi.encodeCall(InputRecords.inputCount, ()), abi.encode(uint256(0), uint256(0)));
        vm.expectRevert(abi.encodeWithSelector(InputProof.NotProvable.selector, source));
        proof.proveMismatch(seq, 1, counters, source, address(0));
        vm.mockCallRevert(address(staking), abi.encodeCall(InputRecords.inputCount, ()), "odd");
        vm.expectRevert(abi.encodeWithSelector(InputProof.NotProvable.selector, source));
        proof.proveMismatch(seq, 1, counters, source, address(0));
        vm.clearMockedCalls();
        GovernanceRecord record = schedule.governanceRecord();
        vm.mockCallRevert(address(record), abi.encodeWithSelector(record.vote.selector), "odd");
        proof.proveMismatch(seq, 1, counters, source, address(0));
        assertTrue(store.epochStruck(1));
    }

    function test_onlyAContractTheVaultNamesStrikes() public {
        InputProof unnamed = new InputProof(vault, LAG, BOND_BURN_BPS);
        InputProof.InputCounter[6] memory counters = _honest();
        uint8 source = proof.STAKING();
        ++counters[source].count;
        uint64 seq = _post(40, counters);
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.NotDisputeContract.selector, address(unnamed)));
        unnamed.proveMismatch(seq, 1, counters, source, address(0));
    }

    // ── Who is paid ──

    function test_aProofWithNoEarlierCommitmentStrikesAndClaimsNothing() public {
        InputProof.InputCounter[6] memory counters = _honest();
        uint8 source = proof.STAKING();
        ++counters[source].count;
        uint64 seq = _post(40, counters);
        uint64 other = _post(50, counters);
        proof.commit(proof.mismatchCommitment(seq, 1, counters, source, payee));
        (,, uint256 taken) = proof.proveMismatch(seq, 1, counters, source, payee);
        assertEq(taken, 0, "a commitment of the same block claims nothing");
        assertEq(staking.lockedBond(alice), MIN_BOND);
        assertTrue(store.epochStruck(1), "the strike does not wait for a commitment");
        // The second checkpoint, refused with the first and read by no proof, proves nothing.
        vm.roll(block.number + 1);
        vm.expectRevert(abi.encodeWithSelector(InputProof.UnknownCheckpoint.selector, other, uint64(1)));
        proof.proveMismatch(other, 1, counters, source, payee);
    }

    /// Inside the challenge window, the member, on seeing a commitment, lands the proof first with no recipient, which
    /// refuses the checkpoint: the committed prover's proof still reads what that strike kept, slashes and is paid.
    function test_aFrontRunStrikeLeavesTheCommittedProofItsReward() public {
        InputProof.InputCounter[6] memory counters = _honest();
        uint8 source = proof.STAKING();
        ++counters[source].count;
        uint64 seq = _post(40, counters);
        proof.commit(proof.mismatchCommitment(seq, 1, counters, source, payee));
        vm.roll(block.number + 1);
        vm.prank(alice);
        (,, uint256 taken) = proof.proveMismatch(seq, 1, counters, source, address(0));
        assertEq(taken, 0);
        assertFalse(store.hasCheckpointAt(seq), "inside its window, the strike refuses it");
        (,, taken) = proof.proveMismatch(seq, 1, counters, source, payee);
        assertEq(taken, MIN_BOND);
        assertEq(staking.lockedBond(alice), 0);
        assertEq(_settle(1), payee);
        assertEq(monkey.balanceOf(payee), MIN_BOND / 2, "the bond less its held half");
    }

    /// A front-run fall keeps both its checkpoints, the earlier one too, which the strike refuses with the later.
    function test_aFrontRunFallLeavesTheCommittedProofItsReward() public {
        InputProof.InputCounter[6] memory earlier = _honest();
        uint8 source = proof.REGISTRY();
        uint64 first = _post(40, earlier);
        InputProof.InputCounter[6] memory later = _honest();
        later[source] =
            InputProof.InputCounter(earlier[source].count - 1, registry.inputHashAt(earlier[source].count - 1));
        uint64 second = _post(50, later);
        proof.commit(proof.belowCommitment(second, 1, later, first, earlier, source, payee));
        vm.roll(block.number + 1);
        vm.prank(alice);
        proof.proveBelow(second, 1, later, first, earlier, source, address(0));
        assertFalse(store.hasCheckpointAt(first) || store.hasCheckpointAt(second), "both refused");
        (,, uint256 taken) = proof.proveBelow(second, 1, later, first, earlier, source, payee);
        assertEq(taken, MIN_BOND);
        assertEq(_settle(1), payee);
    }

    /// One assignment posts A, B and C counting 2, 2 and 1, all inside their window. A watcher keeps A and C, then
    /// commits to C below A; the member front-runs C below B with no recipient, which refuses A too: the committed
    /// proof still reads the kept A, slashes and is paid.
    function test_aKeptCheckpointOutlastsAFrontRunThroughOtherCheckpoints() public {
        uint8 source = proof.REGISTRY();
        (uint64 a, uint64 b, uint64 c, InputProof.InputCounter[6] memory high, InputProof.InputCounter[6] memory low) =
            _threeFalling(source);
        uint64[] memory seqs = new uint64[](2);
        (seqs[0], seqs[1]) = (a, c);
        proof.keep(seqs);
        proof.commit(proof.belowCommitment(c, 1, low, a, high, source, payee));
        vm.roll(block.number + 1);
        vm.prank(alice);
        (,, uint256 taken) = proof.proveBelow(c, 1, low, b, high, source, address(0));
        assertEq(taken, 0);
        assertFalse(store.hasCheckpointAt(a), "refused, though the front-run read it not");
        (,, taken) = proof.proveBelow(c, 1, low, a, high, source, payee);
        assertEq(taken, MIN_BOND);
        assertEq(_settle(1), payee);
    }

    /// Without the keep, the front-run through B and C leaves A unprovable, and a keep after the strike changes
    /// nothing: a prover keeps before it commits.
    function test_withoutAKeepAFrontRunThroughOtherCheckpointsVoidsTheCommittedProof() public {
        uint8 source = proof.REGISTRY();
        (uint64 a, uint64 b, uint64 c, InputProof.InputCounter[6] memory high, InputProof.InputCounter[6] memory low) =
            _threeFalling(source);
        proof.commit(proof.belowCommitment(c, 1, low, a, high, source, payee));
        vm.roll(block.number + 1);
        vm.prank(alice);
        proof.proveBelow(c, 1, low, b, high, source, address(0));
        uint64[] memory seqs = new uint64[](1);
        seqs[0] = a;
        proof.keep(seqs);
        (,, uint64 stamp) = proof.struck(a, 1, high.digest());
        assertEq(stamp, 0, "a struck checkpoint is not kept");
        vm.expectRevert(abi.encodeWithSelector(InputProof.UnknownCheckpoint.selector, a, uint64(1)));
        proof.proveBelow(c, 1, low, a, high, source, payee);
        assertEq(staking.lockedBond(alice), MIN_BOND);
    }

    /// `keep` passes over a seq never posted and keeps a held checkpoint under its seq, signer epoch and stored digest.
    function test_keepKeepsOnlyCheckpointsTheVaultHolds() public {
        InputProof.InputCounter[6] memory counters = _honest();
        uint64 seq = _post(40, counters);
        uint64[] memory seqs = new uint64[](2);
        (seqs[0], seqs[1]) = (99, seq);
        proof.keep(seqs);
        (,, uint64 stamp) = proof.struck(99, 1, counters.digest());
        assertEq(stamp, 0);
        CheckpointStore.Stored memory held = store.checkpointAt(seq);
        (uint64 keptTurn, uint16 keptPosition, uint64 keptStamp) = proof.struck(seq, held.epoch, held.inputs);
        assertEq(keptTurn, held.turn);
        assertEq(keptPosition, held.position);
        assertEq(keptStamp, held.stamp);
    }

    /// Once the struck checkpoint's seq is posted again by the next epoch, a proof with the struck checkpoint's
    /// counters reads what its strike kept, and one with the new checkpoint's reads the new one.
    function test_aKeptCheckpointIsReadOnceItsSeqIsPostedAgain() public {
        _lapse();
        schedule.promote();
        address struckMember = schedule.turnOf(turn).candidate;
        _beat();
        InputProof.InputCounter[6] memory forged = _honest();
        uint8 source = proof.STAKING();
        ++forged[source].count;
        uint64 seq = _post(40, forged);
        proof.commit(proof.mismatchCommitment(seq, 2, forged, source, payee));
        vm.roll(block.number + 1);
        proof.proveMismatch(seq, 2, forged, source, address(0));
        assertEq(vault.signerEpoch(), 3, "promoted in the strike");
        InputProof.InputCounter[6] memory honest = _honest();
        _post(seq, honest);
        assertEq(store.checkpointEpochAt(seq), 3);
        vm.expectRevert(abi.encodeWithSelector(InputProof.NoMismatch.selector, source));
        proof.proveMismatch(seq, 3, honest, source, address(0));
        (uint64 epoch, address member, uint256 taken) = proof.proveMismatch(seq, 2, forged, source, payee);
        assertEq(epoch, 2);
        assertEq(member, struckMember);
        assertEq(taken, MIN_BOND);
    }

    /// The next epoch posts a refused checkpoint's seq again with the same digest, as it does when no counted event
    /// moved between: each is read under its own epoch, so the committed fall still lands on the struck epoch's
    /// member, and keeping the new one leaves the old one kept beside it.
    function test_aSeqAndDigestPostedAgainByTheNextEpochStayApart() public {
        _lapse();
        schedule.promote();
        address struckMember = schedule.turnOf(turn).candidate;
        _beat();
        uint8 source = proof.REGISTRY();
        (uint64 a, uint64 b, uint64 c, InputProof.InputCounter[6] memory high, InputProof.InputCounter[6] memory low) =
            _threeFalling(source);
        _keep(a, c);
        proof.commit(proof.belowCommitment(c, 2, low, a, high, source, payee));
        vm.roll(block.number + 1);
        vm.prank(struckMember);
        proof.proveBelow(c, 2, low, b, high, source, address(0));
        assertEq(vault.signerEpoch(), 3, "promoted in the strike");
        _post(a, high);
        assertEq(store.checkpointEpochAt(a), 3, "A's seq and digest, the next epoch's");
        _expectKeptApart(a, high.digest());
        (, address member, uint256 taken) = proof.proveBelow(c, 2, low, a, high, source, payee);
        assertEq(member, struckMember);
        assertEq(taken, MIN_BOND);
    }

    /// @dev Keeps the checkpoints the vault holds at `a` and `c`.
    function _keep(uint64 a, uint64 c) internal {
        uint64[] memory seqs = new uint64[](2);
        (seqs[0], seqs[1]) = (a, c);
        proof.keep(seqs);
    }

    /// @dev Keeps the checkpoint the vault holds at `seq`, epoch 3's, and asserts epoch 2's kept one at `seq` under
    /// `digest` stays beside it, under its own assignment.
    function _expectKeptApart(uint64 seq, bytes32 digest) internal {
        uint64[] memory seqs = new uint64[](1);
        seqs[0] = seq;
        proof.keep(seqs);
        (uint64 struckTurn, uint16 struckPosition, uint64 struckStamp) = proof.struck(seq, 2, digest);
        (uint64 nextTurn, uint16 nextPosition, uint64 nextStamp) = proof.struck(seq, 3, digest);
        assertGt(struckStamp, 0);
        assertGt(nextStamp, 0);
        assertEq(struckTurn, nextTurn);
        assertTrue(struckPosition != nextPosition, "each kept under its own epoch");
    }

    /// A copier that lands the proof first under its own later commitment takes the reward only until the earlier
    /// commitment's proof lands, while the reward is not yet due.
    function test_theEarliestCommitmentTakesTheReward() public {
        InputProof.InputCounter[6] memory counters = _honest();
        uint8 source = proof.STAKING();
        ++counters[source].count;
        uint64 seq = _post(40, counters);
        // Past its window, a struck checkpoint stays held, so a later proof of it still reads it.
        vm.warp(block.timestamp + store.challengeWindow());
        proof.commit(proof.mismatchCommitment(seq, 1, counters, source, payee));
        vm.roll(block.number + 1);
        proof.commit(proof.mismatchCommitment(seq, 1, counters, source, copier));
        vm.roll(block.number + 1);
        (,, uint256 taken) = proof.proveMismatch(seq, 1, counters, source, copier);
        assertEq(taken, MIN_BOND);
        assertTrue(store.hasCheckpointAt(seq), "past its window, the strike refuses nothing");
        (,, taken) = proof.proveMismatch(seq, 1, counters, source, payee);
        assertEq(taken, 0, "slashed once");
        (address recipient,,,,,) = proof.rewards(1);
        assertEq(recipient, payee);
    }

    /// A checkpoint signed with no turn, or naming an assignment that never held office under its epoch, names no one.
    function test_aCheckpointNamingNoAssignmentInOfficePaysNothing() public {
        InputProof.InputCounter[6] memory counters = _honest();
        uint8 source = proof.STAKING();
        ++counters[source].count;
        for (uint256 i; i < 2; ++i) {
            if (i > 0) setUp();
            CheckpointStore.Checkpoint memory c = _checkpoint(40, counters);
            if (i == 0) (c.turn, c.position) = (0, 0);
            else (c.turn, c.position) = (turn + 7, 3);
            _postCheckpoint(c);
            proof.commit(proof.mismatchCommitment(40, 1, counters, source, payee));
            vm.roll(block.number + 1);
            (, address member, uint256 taken) = proof.proveMismatch(40, 1, counters, source, payee);
            assertEq(member, address(0));
            assertEq(taken, 0);
            assertEq(staking.lockedBond(alice), MIN_BOND);
        }
    }

    // ── Promotion ──

    /// A strike of the epoch in force promotes at once, past its key holder.
    function test_aStrikeOfTheEpochInForcePromotesAtOnce() public {
        _lapse();
        schedule.promote();
        _beat();
        assertEq(vault.signerEpoch(), 2);
        InputProof.InputCounter[6] memory counters = _honest();
        uint8 source = proof.SCHEDULE();
        counters[source].hash = keccak256("another history");
        uint64 seq = _post(40, counters);
        (uint64 epoch,,) = proof.proveMismatch(seq, 2, counters, source, address(0));
        assertEq(epoch, 2);
        assertEq(vault.signerEpoch(), 3, "promoted in the strike");
        assertTrue(vault.checkpointSigner() != address(0));
    }

    function test_aStrikeThatPausesKeepsGasForItsPromotion() public {
        InputProof.InputCounter[6] memory counters = _honest();
        uint8 source = proof.STAKING();
        ++counters[source].count;
        uint64 seq = _post(40, counters);
        (bool ok, bytes memory reason) = address(proof).call{gas: 1_000_000}(
            abi.encodeCall(InputProof.proveMismatch, (seq, 1, counters, source, address(0)))
        );
        assertFalse(ok);
        assertEq(bytes4(reason), StrikeReward.PromotionGasShort.selector);
        assertFalse(store.epochStruck(1), "the refused strike changed nothing");
        proof.proveMismatch{gas: 1_000_000 + proof.PROMOTION_GAS()}(seq, 1, counters, source, address(0));
        assertTrue(store.epochStruck(1));
    }

    // ── Helpers ──

    /// @dev Each source's own count and hash now, none for one that resolves to nothing.
    function _honest() internal view returns (InputProof.InputCounter[6] memory counters) {
        for (uint8 s; s < 6; ++s) {
            if (proof.sourceOf(s) == address(0)) continue;
            InputRecords records = InputRecords(proof.sourceOf(s));
            uint64 count = uint64(records.inputCount());
            counters[s] = InputProof.InputCounter(count, records.inputHashAt(count));
        }
    }

    /// @dev The next checkpoint at `seq` committing `counters`, naming the turn in effect's current assignment as
    /// the enclave holding it signs it.
    function _checkpoint(uint64 seq, InputProof.InputCounter[6] memory counters)
        internal
        view
        returns (CheckpointStore.Checkpoint memory c)
    {
        c = nextCheckpoint(vault, seq, keccak256(abi.encode("root", seq)));
        c.inputs = counters.digest();
        LogHeads.HeadV2 memory head = _nextHead();
        (c.turn, c.position, c.release, c.generation) = (head.turn, head.position, head.release, head.generation);
    }

    function _post(uint64 seq, InputProof.InputCounter[6] memory counters) internal returns (uint64) {
        _postCheckpoint(_checkpoint(seq, counters));
        return seq;
    }

    /// @dev Posts the next checkpoint at `seq` with a stored `inputs` digest of zero.
    function _postZero(uint64 seq) internal returns (uint64) {
        InputProof.InputCounter[6] memory zeros;
        CheckpointStore.Checkpoint memory c = _checkpoint(seq, zeros);
        c.inputs = 0;
        _postCheckpoint(c);
        return seq;
    }

    /// @dev Posts A, B and C under the turn in effect's assignment, all inside their window, A and B counting the
    /// source's events and C one fewer, each with the source's hash after its count.
    function _threeFalling(uint8 source)
        internal
        returns (
            uint64 a,
            uint64 b,
            uint64 c,
            InputProof.InputCounter[6] memory high,
            InputProof.InputCounter[6] memory low
        )
    {
        high = _honest();
        low = _honest();
        InputRecords records = InputRecords(proof.sourceOf(source));
        uint64 count = high[source].count;
        low[source] = InputProof.InputCounter(count - 1, records.inputHashAt(count - 1));
        (a, b, c) = (_post(40, high), _post(50, high), _post(60, low));
    }

    /// @dev Pays epoch `epoch`'s reward once its time has come, returning its recipient.
    function _settle(uint64 epoch) internal returns (address recipient) {
        (,,, uint64 settlesAt,,) = proof.rewards(epoch);
        vm.warp(settlesAt);
        (recipient,) = proof.settle(epoch);
    }

    function _postStamped(uint64 seq, InputProof.InputCounter[6] memory counters, uint64 stamp)
        internal
        returns (uint64)
    {
        CheckpointStore.Checkpoint memory c = _checkpoint(seq, counters);
        c.stamp = stamp;
        _postCheckpoint(c);
        return seq;
    }

    function _postCheckpoint(CheckpointStore.Checkpoint memory c) internal {
        store.postCheckpoint(c, signCheckpoint(address(vault), c, _signerKey()), UNCHECKED_PQ);
    }

    /// @dev `trader` deposits the vault's least deposit, the vault's checkpoints fresh first.
    function _deposit(address trader) internal {
        if (vault.checkpointsStale()) _post(store.latestSeq() + 10, _honest());
        uint256 amount = vault.MIN_DEPOSIT();
        MockUSDC(address(vault.usdc())).mint(trader, amount);
        vm.startPrank(trader);
        vault.usdc().approve(address(vault), amount);
        vault.deposit(amount);
        vm.stopPrank();
    }

    /// @dev Alice proposes a command and bob passes it.
    function _pass() internal {
        vm.prank(alice);
        uint256 id = vote.propose(bytes('{"ClearNotice":null}'), false);
        vm.prank(bob);
        vote.vote(id);
    }

    /// @dev Proves alice's assignment faulty through the vault's fault proof contract: two heads at its next seq with
    /// different links.
    function _proveFault() internal {
        LogHeads.HeadV2 memory a = _nextHead();
        LogHeads.HeadV2 memory b = _nextHead();
        b.link = keccak256(abi.encode("rolled back", a.seq));
        b.signedAt = a.signedAt + 1;
        (, uint256 count,) = schedule.assignmentHeadOf(a.turn, a.position);
        faultProof.prove(
            vault.signerEpoch(),
            FaultProof.Evidence(a, _sign(a, _signerKey()), UNCHECKED_PQ, count - 1),
            FaultProof.Evidence(b, _sign(b, _signerKey()), UNCHECKED_PQ, count - 1)
        );
    }
}

/// @dev The `inputs` digest, built apart from the contract: each count as 8 bytes big-endian and its hash, packed after
/// the domain.
library InputProofCounters {
    function digest(InputProof.InputCounter[6] memory counters) internal pure returns (bytes32) {
        bytes memory packed = bytes("engine.inputs.v1");
        for (uint256 i; i < 6; ++i) {
            packed = bytes.concat(packed, bytes8(counters[i].count), counters[i].hash);
        }
        return keccak256(packed);
    }
}
