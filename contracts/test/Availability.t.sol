// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Availability} from "../src/Availability.sol";
import {BondBurn} from "../src/BondBurn.sol";
import {BondEscrow} from "../src/BondEscrow.sol";
import {CheckpointHolds} from "../src/CheckpointHolds.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {Vault} from "../src/Vault.sol";
import {AvailabilityTest} from "./helpers/AvailabilityTest.sol";
import {TEST_PQ_KEY} from "./mocks/MockPqVerifier.sol";
import {CHALLENGE_WINDOW} from "./helpers/CheckpointSigning.sol";
import {RangeBuilder} from "./helpers/RangeBuilder.sol";
import {BOND_BURN_BPS} from "./helpers/BondBurnTerms.sol";

/// Availability challenges: a bonded challenge holds a checkpoint and every later one; anyone answers it by publishing
/// the range's command entries in as many transactions as it takes, which the contract rehashes against the
/// checkpoint's points root, ending the hold and paying the publisher; a range left unpublished by the deadline, or
/// published with an entry whose framing fails, strikes the checkpoint and returns the challenger's bond.
contract AvailabilityChallengeTest is AvailabilityTest {
    // ── Opening a challenge ──

    function test_aChallengeTakesTheBondInForceAndHoldsTheCheckpoint() public {
        _post(30);
        uint256 balance = usdc.balanceOf(challenger);
        vm.expectEmit(address(availability));
        emit Availability.Challenged(1, 30, 1, challenger, 1, BOND, uint64(block.timestamp) + DEADLINE);
        uint256 id = _challenge(30, 1);
        assertEq(id, 1);
        assertEq(usdc.balanceOf(challenger), balance - BOND);
        assertEq(usdc.balanceOf(address(escrow)), BOND);
        assertEq(usdc.balanceOf(address(availability)), 0);
        assertEq(holds.holdsAt(30), 1);
        assertEq(holds.holdsOf(address(availability), 30), 1);
        Availability.Challenge memory c = availability.challengeOf(id);
        assertEq(c.challenger, challenger);
        assertEq(c.seq, 30);
        assertEq(c.index, 1);
        assertEq(uint8(c.status), uint8(Availability.Status.Open));
        assertEq(c.points, store.checkpointAt(30).points);
        assertEq(c.postedAt, block.timestamp);
        assertEq(c.epoch, 1);
        assertEq(availability.openChallenge(_subject(30, 1)), id);
    }

    function test_aChallengeNeedsACheckpointTheVaultHoldsInsideItsWindow() public {
        _post(30);
        uint256 bond = _bond();
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(Availability.NotChallengeable.selector, uint64(31)));
        availability.challenge(31, 0, bond);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(Availability.NotChallengeable.selector, uint64(30)));
        availability.challenge(30, 0, bond);
    }

    function test_oneChallengeOfARangeIsOpenAtATimeAndAPublishedRangeIsNeverChallengedAgain() public {
        _post(30);
        uint256 id = _challenge(30, 1);
        uint256 bond = _bond();
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(Availability.AlreadyChallenged.selector, id));
        availability.challenge(30, 1, bond);
        // Another range of the same checkpoint is another subject.
        uint256 other = _challenge(30, 2);
        assertEq(holds.holdsAt(30), 2);
        _answer(id, 30, 1);
        bond = _bond();
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(Availability.RangePublished.selector, uint64(30), uint32(1)));
        availability.challenge(30, 1, bond);
        assertEq(other, id + 1);
    }

    /// @notice A challenger reads the availability bond. An earlier challenge's range is then published, and that
    /// challenge is lost. The loss doubles the bond before the challenger's challenge lands. The contract rejects the
    /// challenge, though the challenger's allowance covers the doubled bond. The challenger keeps its USDC. A challenge
    /// with a maximum above the doubled bond opens, and pays the doubled bond alone.
    function test_aChallengeIsRejectedWhenTheBondRoseAboveItsChallengersMaximum() public {
        _post(30);
        uint256 lost = _challenge(30, 1);
        uint256 bond = _bond();
        assertEq(bond, BOND);
        _answer(lost, 30, 1);
        assertEq(usdc.allowance(challenger, address(availability)), type(uint256).max);
        uint256 balance = usdc.balanceOf(challenger);
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(Availability.BondAboveMax.selector, 2 * BOND, BOND));
        availability.challenge(30, 2, bond);
        assertEq(usdc.balanceOf(challenger), balance, "the challenger keeps its USDC");
        assertEq(availability.challengeCount(), 1, "nothing opened");
        assertEq(availability.openChallenge(_subject(30, 2)), 0);
        assertEq(holds.holdsAt(30), 0, "nothing held");
        vm.prank(challenger);
        availability.challenge(30, 2, 4 * BOND);
        assertEq(usdc.balanceOf(challenger), balance - 2 * BOND, "it pays the bond, not the most it named");
        assertEq(holds.holdsAt(30), 1);
    }

    // ── Holds ──

    /// @notice While a later checkpoint is held, a payment against an earlier one pays and one against the held
    /// checkpoint waits; publishing the range releases it.
    function test_aHoldRefusesTheCheckpointAndLaterOnesButNotEarlierOnes() public {
        uint256 first = _approvalLeaf(1, 100e6);
        uint256 second = _approvalLeaf(2, 200e6);
        _postTree(10);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        _postTree(20);
        uint256 id = _challenge(20, 0);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        _withdraw(1, 100e6, 10, first);
        assertEq(usdc.balanceOf(trader), 100e6, "the earlier checkpoint pays");
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.CheckpointHeld.selector, uint64(20), uint64(20)));
        _withdraw(2, 200e6, 20, second);
        vm.expectRevert(abi.encodeWithSelector(CheckpointStore.CheckpointHeld.selector, uint64(20), uint64(20)));
        vault.claimRoot(20);
        _answer(id, 20, 0);
        _withdraw(2, 200e6, 20, second);
        assertEq(usdc.balanceOf(trader), 300e6, "the hold ended with the publication");
    }

    function test_releasingOneChallengeReleasesNoOther() public {
        _post(30);
        uint256 a = _challenge(30, 0);
        uint256 b = _challenge(30, 2);
        _answer(a, 30, 0);
        assertEq(holds.holdsAt(30), 1);
        (bool held, uint64 seq) = holds.firstHeld();
        assertTrue(held);
        assertEq(seq, 30);
        _answer(b, 30, 2);
        (held,) = holds.firstHeld();
        assertFalse(held);
    }

    // ── Publishing ──

    /// @notice The range publishes in several transactions; the hold ends, the range is recorded as published, and
    /// the bond pays the publisher its calldata's gas and, with no member named, the rest.
    function test_aRangePublishedInSeveralTransactionsEndsTheHoldAndPaysThePublisher() public {
        _post(30);
        uint256 id = _challenge(30, 1);
        vm.expectEmit(address(availability));
        emit Availability.RangeBounded(id, 1, 11, prefixes[10], 20, prefixes[20]);
        availability.bound(id, RangeBuilder.bounds(pointsOf[30], 1));
        bytes[] memory range = _rangeEntries(30, 1);
        assertEq(range.length, 10);
        uint256 calldataBytes;
        for (uint256 part; part < 3; ++part) {
            uint256 from = part * 4;
            uint256 to = part == 2 ? range.length : from + 4;
            bytes[] memory some = new bytes[](to - from);
            for (uint256 i; i < some.length; ++i) {
                some[i] = range[from + i];
            }
            bytes memory pieces = RangeBuilder.pieces(some);
            calldataBytes += abi.encodeCall(Availability.publish, (id, pieces)).length;
            if (part == 2) {
                vm.expectEmit(address(availability));
                emit Availability.ChallengeLost(
                    id, publisher, true, calldataBytes * GAS_RATE, publisher, BOND - calldataBytes * GAS_RATE
                );
            } else {
                vm.expectEmit(address(availability));
                emit Availability.PiecesPublished(id, publisher, uint64(11 + from), 0);
            }
            vm.prank(publisher);
            availability.publish(id, pieces);
        }
        Availability.Challenge memory c = availability.challengeOf(id);
        assertEq(uint8(c.status), uint8(Availability.Status.Published));
        assertTrue(availability.published(_subject(30, 1)));
        assertEq(availability.openChallenge(_subject(30, 1)), 0);
        assertEq(holds.holdsAt(30), 0);
        assertEq(escrow.claimable(publisher), BOND);
        assertEq(escrow.claimable(challenger), 0);
        assertEq(escrow.bondOf(BondEscrow.Kind.Availability), 2 * BOND, "a lost challenge doubles the bond");
    }

    /// @notice An entry larger than a chunk publishes in its chunks across transactions, the publication keeping the
    /// open entry's hash between them; a chunk of the wrong length is refused.
    function test_anEntryLargerThanAChunkPublishesChunkByChunk() public {
        _logThrough(14);
        bytes memory large = RangeBuilder.sized(15, 2 * RangeBuilder.CHUNK + 777);
        _append(large);
        _postAt(20, new uint64[](0), keccak256("root 20"), KEY);
        uint256 id = _challenge(20, 0);
        availability.bound(id, RangeBuilder.bounds(pointsOf[20], 0));
        bytes[] memory before = new bytes[](15);
        for (uint256 i; i < 15; ++i) {
            before[i] = entries[i];
        }
        bytes memory firstChunk = RangeBuilder.slice(large, 0, RangeBuilder.CHUNK);
        // A chunk that is not the entry's last must be exactly 64 KiB.
        bytes memory short = RangeBuilder.piece(0x00, RangeBuilder.slice(large, 0, RangeBuilder.CHUNK - 1));
        vm.prank(publisher);
        vm.expectRevert(abi.encodeWithSelector(Availability.InvalidPieces.selector, id, uint256(0)));
        availability.publish(id, short);
        vm.prank(publisher);
        availability.publish(id, bytes.concat(RangeBuilder.pieces(before), RangeBuilder.piece(0x00, firstChunk)));
        Availability.Track memory track = availability.trackOf(id, publisher);
        assertEq(track.nextSeq, 15);
        assertEq(track.chunks, 1);
        assertEq(track.prefix, prefixes[14]);
        vm.prank(publisher);
        availability.publish(
            id, RangeBuilder.piece(0x00, RangeBuilder.slice(large, RangeBuilder.CHUNK, 2 * RangeBuilder.CHUNK))
        );
        assertEq(availability.trackOf(id, publisher).chunks, 2);
        bytes[] memory rest = new bytes[](5);
        for (uint256 i; i < 5; ++i) {
            rest[i] = entries[16 + i];
        }
        vm.prank(publisher);
        availability.publish(
            id,
            bytes.concat(
                RangeBuilder.piece(0x01, RangeBuilder.slice(large, 2 * RangeBuilder.CHUNK, large.length)),
                RangeBuilder.pieces(rest)
            )
        );
        assertEq(uint8(availability.challengeOf(id).status), uint8(Availability.Status.Published));
    }

    /// @notice A command sealed before the v2 format hashes whole, in one piece flagged so.
    function test_aWholeEntryHashesUnderTheV1Tag() public {
        _logThrough(4);
        bytes memory older = RangeBuilder.tick(5);
        _appendWith(older, RangeBuilder.identityV1(older));
        _postAt(6, new uint64[](0), keccak256("root 6"), KEY);
        uint256 id = _challenge(6, 0);
        availability.bound(id, RangeBuilder.bounds(pointsOf[6], 0));
        bytes[] memory head = new bytes[](5);
        for (uint256 i; i < 5; ++i) {
            head[i] = entries[i];
        }
        bytes[] memory tail = new bytes[](1);
        tail[0] = entries[6];
        bytes memory pieces =
            bytes.concat(RangeBuilder.pieces(head), RangeBuilder.piece(0x03, older), RangeBuilder.pieces(tail));
        vm.prank(publisher);
        availability.publish(id, pieces);
        assertEq(uint8(availability.challengeOf(id).status), uint8(Availability.Status.Published));
    }

    /// @notice The first range of a checkpoint with no parent starts before any command, at seq zero.
    function test_theFirstRangeOfTheFirstCheckpointStartsAtSeqZero() public {
        _post(30);
        uint256 id = _challenge(30, 0);
        _answer(id, 30, 0);
        Availability.Challenge memory c = availability.challengeOf(id);
        assertEq(c.firstSeq, 0);
        assertEq(c.endSeq, 10);
        assertEq(c.startPrefix, bytes32(0));
        assertEq(uint8(c.status), uint8(Availability.Status.Published));
    }

    /// @notice A publication that ends on another prefix is discarded and its publisher starts again; another
    /// publisher's pieces never touch it.
    function test_aPublicationOfOtherBytesIsDiscardedAndStopsNoOtherPublisher() public {
        _post(30);
        uint256 id = _challenge(30, 1);
        availability.bound(id, RangeBuilder.bounds(pointsOf[30], 1));
        bytes[] memory range = _rangeEntries(30, 1);
        bytes[] memory forged = _rangeEntries(30, 1);
        forged[3] = RangeBuilder.sized(14, 200);
        address other = makeAddr("other publisher");
        // The honest publisher's first half, then another's whole forged range, which is discarded.
        bytes[] memory half = new bytes[](5);
        for (uint256 i; i < 5; ++i) {
            half[i] = range[i];
        }
        vm.prank(publisher);
        availability.publish(id, RangeBuilder.pieces(half));
        vm.prank(other);
        vm.expectEmit(address(availability));
        emit Availability.PublicationDiscarded(id, other);
        availability.publish(id, RangeBuilder.pieces(forged));
        assertFalse(availability.trackOf(id, other).started);
        assertEq(availability.trackOf(id, publisher).nextSeq, 16);
        bytes[] memory rest = new bytes[](5);
        for (uint256 i; i < 5; ++i) {
            rest[i] = range[5 + i];
        }
        vm.prank(publisher);
        availability.publish(id, RangeBuilder.pieces(rest));
        assertEq(uint8(availability.challengeOf(id).status), uint8(Availability.Status.Published));
        // The discarded publisher could have started again from the range's first command.
        assertEq(escrow.claimable(other), 0);
    }

    function test_malformedPiecesAreRefused() public {
        _post(30);
        uint256 id = _challenge(30, 1);
        availability.bound(id, RangeBuilder.bounds(pointsOf[30], 1));
        bytes memory entry = entries[11];
        bytes[6] memory bad = [
            // Overruns the input.
            bytes.concat(abi.encodePacked(uint8(0x01), uint24(entry.length + 1)), entry),
            // Empty.
            abi.encodePacked(uint8(0x01), uint24(0)),
            // An unknown flag.
            RangeBuilder.piece(0x05, entry),
            // Whole but not the entry's end.
            RangeBuilder.piece(0x02, entry),
            // A v2 chunk that does not end the entry and is short.
            RangeBuilder.piece(0x00, entry),
            // A header cut short.
            bytes(hex"010000")
        ];
        for (uint256 i; i < bad.length; ++i) {
            vm.prank(publisher);
            vm.expectRevert(abi.encodeWithSelector(Availability.InvalidPieces.selector, id, uint256(0)));
            availability.publish(id, bad[i]);
        }
        // A piece after the range's last command.
        bytes memory all = RangeBuilder.pieces(_rangeEntries(30, 1));
        bytes memory trailing = RangeBuilder.piece(0x01, entries[21]);
        vm.prank(publisher);
        vm.expectRevert(abi.encodeWithSelector(Availability.InvalidPieces.selector, id, all.length));
        availability.publish(id, bytes.concat(all, trailing));
    }

    function test_publishingNeedsAnOpenBoundedChallengeBeforeItsDeadline() public {
        _post(30);
        uint256 id = _challenge(30, 1);
        bytes memory pieces = RangeBuilder.pieces(_rangeEntries(30, 1));
        vm.expectRevert(abi.encodeWithSelector(Availability.NotBounded.selector, id));
        availability.publish(id, pieces);
        availability.bound(id, RangeBuilder.bounds(pointsOf[30], 1));
        vm.expectRevert(abi.encodeWithSelector(Availability.AlreadyBounded.selector, id));
        availability.bound(id, RangeBuilder.bounds(pointsOf[30], 1));
        vm.warp(block.timestamp + DEADLINE);
        vm.expectRevert(abi.encodeWithSelector(Availability.DeadlinePassed.selector, id, uint64(block.timestamp)));
        availability.publish(id, pieces);
        vm.expectRevert(abi.encodeWithSelector(Availability.NotOpen.selector, uint256(9)));
        availability.publish(9, pieces);
    }

    // ── Bounds ──

    function test_boundRefusesAnotherPointsRootOrAPathThatDoesNotLeadToIt() public {
        _post(30);
        uint256 id = _challenge(30, 1);
        Availability.Bounds memory bounds = RangeBuilder.bounds(pointsOf[30], 1);
        bounds.count += 1;
        vm.expectRevert(abi.encodeWithSelector(Availability.PointsMismatch.selector, id));
        availability.bound(id, bounds);
        bounds = RangeBuilder.bounds(pointsOf[30], 1);
        bounds.end.prefix = keccak256("another prefix");
        vm.expectRevert(abi.encodeWithSelector(Availability.InvalidPath.selector, id));
        availability.bound(id, bounds);
        bounds = RangeBuilder.bounds(pointsOf[30], 1);
        bounds.start = pointsOf[30][0];
        vm.expectRevert(abi.encodeWithSelector(Availability.InvalidPath.selector, id));
        availability.bound(id, bounds);
        bounds = RangeBuilder.bounds(pointsOf[30], 1);
        bounds.startPath = new bytes32[](0);
        vm.expectRevert(abi.encodeWithSelector(Availability.InvalidPath.selector, id));
        availability.bound(id, bounds);
    }

    /// @notice The store names each held checkpoint's parent: the posting before it, with the prefix it committed, and
    /// none for the first.
    function test_theStoreNamesEachCheckpointsParent() public {
        _post(10);
        _post(20);
        (bool hasParent, uint64 parentSeq, bytes32 parentPrefix) = store.parentOf(10);
        assertFalse(hasParent);
        assertEq(parentSeq, 0);
        (hasParent, parentSeq, parentPrefix) = store.parentOf(20);
        assertTrue(hasParent);
        assertEq(parentSeq, 10);
        assertEq(parentPrefix, prefixes[10]);
        vm.expectRevert(CheckpointStore.UnknownCheckpoint.selector);
        store.parentOf(15);
    }

    /// @notice No tree but the checkpoint's own answers: one of fewer than two points, one whose first point is not the
    /// parent's and one whose last is not the checkpoint's own seq and prefix are refused, so a signer cannot commit a
    /// tree whose ranges leave the commands behind its prefix unpublished.
    function test_boundRefusesATreeThatIsNotTheCheckpoints() public {
        _post(10);
        _logThrough(40);
        Availability.Point[] memory one = new Availability.Point[](1);
        one[0] = _point(20);
        _postPoints(20, one);
        uint256 id = _challenge(20, 0);
        Availability.Bounds memory bounds;
        (bounds.count, bounds.tree) = (1, RangeBuilder.tree(one));
        vm.expectRevert(abi.encodeWithSelector(Availability.PointsMismatch.selector, id));
        availability.bound(id, bounds);
        // Over parent 20, a tree that starts at 25.
        Availability.Point[] memory detached = new Availability.Point[](2);
        (detached[0], detached[1]) = (_point(25), _point(30));
        _postPoints(30, detached);
        id = _challenge(30, 0);
        vm.expectRevert(abi.encodeWithSelector(Availability.InvalidPath.selector, id));
        availability.bound(id, RangeBuilder.bounds(detached, 0));
        // Over parent 30, a tree that ends at 35, short of the checkpoint at 40.
        Availability.Point[] memory short = new Availability.Point[](2);
        (short[0], short[1]) = (_point(30), _point(35));
        _postPoints(40, short);
        id = _challenge(40, 0);
        vm.expectRevert(abi.encodeWithSelector(Availability.InvalidPath.selector, id));
        availability.bound(id, RangeBuilder.bounds(short, 0));
    }

    /// @notice An index past the last range names the last range: the challenge moves to it, and a publication of that
    /// range ends it as any other.
    function test_anIndexPastTheLastRangeNamesTheLastRange() public {
        _post(30);
        bytes32 points = store.checkpointAt(30).points;
        // Points 0, 10, 20 and 30: three ranges, the last from index 2.
        uint256 id = _challenge(30, 7);
        vm.expectEmit(address(availability));
        emit Availability.RangeBounded(id, 2, 21, prefixes[20], 30, prefixes[30]);
        availability.bound(id, RangeBuilder.bounds(pointsOf[30], 7));
        assertEq(availability.challengeOf(id).index, 2);
        assertEq(availability.openChallenge(_subject(30, 7)), 0);
        assertEq(availability.openChallenge(_subject(30, 2)), id);
        vm.prank(publisher);
        availability.publish(id, RangeBuilder.pieces(_rangeEntries(30, 2)));
        assertEq(uint8(availability.challengeOf(id).status), uint8(Availability.Status.Published));
        assertTrue(availability.published(_subject(30, 2)));
        assertEq(holds.holdsAt(30), 0);
    }

    /// @notice An index past the last range is lost at once while another open challenge names the last range, or once
    /// it is published, the bounding call paid as a publication of its encoding.
    function test_anIndexPastTheLastRangeIsLostAtOnceWhenThatRangeIsOpenOrPublished() public {
        _post(30);
        bytes32 points = store.checkpointAt(30).points;
        uint256 open = _challenge(30, 2);
        uint256 id = _challenge(30, 5);
        // Four points: two siblings on each of the four paths.
        uint256 gas = (516 + 32 * 8) * GAS_RATE;
        vm.expectEmit(address(availability));
        emit Availability.ChallengeLost(id, publisher, false, gas, publisher, BOND - gas);
        vm.prank(publisher);
        availability.bound(id, RangeBuilder.bounds(pointsOf[30], 5));
        assertEq(uint8(availability.challengeOf(id).status), uint8(Availability.Status.Answered));
        assertEq(availability.openChallenge(_subject(30, 2)), open);
        assertEq(holds.holdsAt(30), 1, "the open challenge still holds the checkpoint");
        _answer(open, 30, 2);
        uint256 late = _challenge(30, 9);
        vm.prank(publisher);
        availability.bound(late, RangeBuilder.bounds(pointsOf[30], 9));
        assertEq(uint8(availability.challengeOf(late).status), uint8(Availability.Status.Answered));
        assertEq(holds.holdsAt(30), 0);
    }

    /// @notice An answer that completes after another dispute struck the checkpoint closes the challenge with its bond
    /// returned and pays the publisher nothing, and so does a bound of it.
    function test_anAnswerAfterAnotherDisputeStruckTheCheckpointClosesTheChallenge() public {
        _post(30);
        uint256 id = _challenge(30, 1);
        uint256 unbounded = _challenge(30, 2);
        availability.bound(id, RangeBuilder.bounds(pointsOf[30], 1));
        vm.prank(disputer);
        store.strike(1);
        vm.expectEmit(address(availability));
        emit Availability.ChallengeClosed(id);
        vm.prank(publisher);
        availability.publish(id, RangeBuilder.pieces(_rangeEntries(30, 1)));
        vm.expectEmit(address(availability));
        emit Availability.ChallengeClosed(unbounded);
        availability.bound(unbounded, RangeBuilder.bounds(pointsOf[30], 2));
        assertEq(uint8(availability.challengeOf(id).status), uint8(Availability.Status.Closed));
        assertEq(escrow.claimable(challenger), 2 * BOND);
        assertEq(escrow.claimable(publisher), 0);
    }

    /// @notice The publisher is paid for each call's canonical encoding alone: bytes appended past it count for
    /// nothing, and a call with no pieces is refused.
    function test_thePublishersPayCountsEachCallsCanonicalEncodingAlone() public {
        _post(30);
        uint256 id = _challenge(30, 1);
        availability.bound(id, RangeBuilder.bounds(pointsOf[30], 1));
        vm.expectRevert(abi.encodeWithSelector(Availability.InvalidPieces.selector, id, uint256(0)));
        availability.publish(id, "");
        bytes[] memory first = new bytes[](1);
        first[0] = _rangeEntries(30, 1)[0];
        bytes memory pieces = RangeBuilder.pieces(first);
        bytes memory padded = bytes.concat(abi.encodeCall(Availability.publish, (id, pieces)), new bytes(10_000));
        vm.prank(publisher);
        (bool ok,) = address(availability).call(padded);
        assertTrue(ok, "the padded call publishes");
        assertEq(availability.trackOf(id, publisher).calldataBytes, 100 + (pieces.length + 31) / 32 * 32);
    }

    // ── Strikes ──

    /// @notice Left unpublished past its deadline, the challenge strikes: the held checkpoint goes, past its window or
    /// not, with every later one, the latest moves back to the last settled one, the signer retires, and the bond
    /// returns to the challenger.
    function test_anUnpublishedRangeStrikesTheHeldCheckpointAndEveryLaterOneAtTheDeadline() public {
        _post(10);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        _post(20);
        uint256 id = _challenge(20, 0);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        _post(30);
        uint64 dueAt = availability.challengeOf(id).dueAt;
        vm.expectRevert(abi.encodeWithSelector(Availability.DeadlineNotPassed.selector, id, dueAt));
        availability.strike(id);
        vm.warp(block.timestamp + DEADLINE - CHALLENGE_WINDOW);
        vm.expectEmit(address(store));
        emit CheckpointStore.CheckpointsStruck(1, address(availability), vm.addr(KEY), 20, 2, true, 10, vm.addr(KEY));
        vm.expectEmit(address(availability));
        emit Availability.ChallengeWon(id, 1, false, address(0), 0);
        availability.strike(id);
        assertFalse(store.hasCheckpointAt(20));
        assertFalse(store.hasCheckpointAt(30));
        assertTrue(store.hasCheckpointAt(10));
        assertEq(store.latestSeq(), 10);
        assertEq(vault.checkpointSigner(), address(0));
        assertTrue(store.epochStruck(1));
        assertTrue(store.strikePaused());
        assertEq(holds.holdsAt(20), 0);
        assertEq(escrow.claimable(challenger), BOND);
        assertEq(uint8(availability.challengeOf(id).status), uint8(Availability.Status.Struck));
        assertEq(escrow.bondOf(BondEscrow.Kind.Availability), BOND, "a won challenge raises nothing");
        vm.expectRevert(abi.encodeWithSelector(Availability.NotOpen.selector, id));
        availability.strike(id);
    }

    /// @notice A range whose commitment covers an entry that does not open as the command at its seq strikes as soon
    /// as it is published.
    function test_aStandingPublicationWithABadlyFramedEntryStrikesAtOnce() public {
        _logThrough(14);
        _append(RangeBuilder.tick(99));
        _postAt(20, new uint64[](0), keccak256("root 20"), KEY);
        uint256 id = _challenge(20, 0);
        availability.bound(id, RangeBuilder.bounds(pointsOf[20], 0));
        bytes memory pieces = RangeBuilder.pieces(_rangeEntries(20, 0));
        vm.expectEmit(address(availability));
        emit Availability.ChallengeWon(id, 1, true, address(0), 0);
        vm.prank(publisher);
        availability.publish(id, pieces);
        assertFalse(store.hasCheckpointAt(20));
        assertEq(escrow.claimable(challenger), BOND);
        assertEq(escrow.claimable(publisher), 0);
    }

    function test_anEntryThatDoesNotCloseItsObjectStrikes() public {
        _logThrough(14);
        bytes memory open = RangeBuilder.tick(15);
        open[open.length - 1] = "]";
        _append(open);
        _postAt(20, new uint64[](0), keccak256("root 20"), KEY);
        uint256 id = _challenge(20, 0);
        _answer(id, 20, 0);
        assertEq(uint8(availability.challengeOf(id).status), uint8(Availability.Status.Struck));
    }

    /// @notice A challenge whose checkpoint another dispute struck closes with its bond returned, and holds no later
    /// checkpoint posted at its seq.
    function test_aChallengeOfACheckpointAnotherDisputeStruckCloses() public {
        _post(10);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        _post(20);
        uint256 id = _challenge(20, 0);
        vm.expectRevert(abi.encodeWithSelector(Availability.StillHeld.selector, id));
        availability.close(id);
        vm.prank(disputer);
        store.strike(1);
        assertFalse(store.hasCheckpointAt(20));
        vm.expectEmit(address(availability));
        emit Availability.ChallengeClosed(id);
        availability.close(id);
        assertEq(holds.holdsAt(20), 0);
        assertEq(escrow.claimable(challenger), BOND);
        assertEq(uint8(availability.challengeOf(id).status), uint8(Availability.Status.Closed));
    }

    /// @notice A checkpoint posted again at the challenged seq under the next signer epoch, at the same time and with the
    /// same points, is another checkpoint: the challenge of the struck one closes.
    function test_aCheckpointPostedAgainUnderAnotherEpochIsAnother() public {
        _post(10);
        uint256 id = _challenge(10, 0);
        Availability.Challenge memory c = availability.challengeOf(id);
        vm.prank(disputer);
        store.strike(1);
        vm.prank(address(governance));
        vault.setSigner(vm.addr(NEXT_KEY), TEST_PQ_KEY);
        _postAt(10, new uint64[](0), keccak256(abi.encode("root", uint64(10))), NEXT_KEY);
        CheckpointStore.Stored memory again = store.checkpointAt(10);
        assertEq(again.epoch, 2);
        assertEq(again.postedAt, c.postedAt, "posted in the same second");
        assertEq(again.points, c.points, "over the same points");
        vm.expectEmit(address(availability));
        emit Availability.ChallengeClosed(id);
        availability.close(id);
        assertEq(uint8(availability.challengeOf(id).status), uint8(Availability.Status.Closed));
        assertEq(escrow.claimable(challenger), BOND);
    }

    /// @notice An open challenge of a struck posting does not stand in the way of a challenge of the posting made again
    /// at its seq with the same points: the new challenge's index past the last range moves it to that range, and it is
    /// judged on its own. The stale challenge still holds the seq until anyone closes it.
    function test_aStaleChallengeOfAStruckPostingDoesNotLoseAChallengeOfTheNewPosting() public {
        _post(10);
        uint256 stale = _challenge(10, 0);
        vm.prank(disputer);
        store.strike(1);
        vm.prank(address(governance));
        vault.setSigner(vm.addr(NEXT_KEY), TEST_PQ_KEY);
        _postAt(10, new uint64[](0), keccak256(abi.encode("root", uint64(10))), NEXT_KEY);
        assertEq(store.checkpointAt(10).points, availability.challengeOf(stale).points, "the same points");
        assertEq(availability.openChallenge(_subject(10, 0)), 0, "the stale challenge names another posting");
        uint256 id = _challenge(10, 5);
        availability.bound(id, RangeBuilder.bounds(pointsOf[10], 5));
        Availability.Challenge memory c = availability.challengeOf(id);
        assertEq(uint8(c.status), uint8(Availability.Status.Open), "not lost to the stale challenge");
        assertEq(c.index, 0);
        assertEq(availability.openChallenge(_subject(10, 0)), id);
        assertEq(uint8(availability.challengeOf(stale).status), uint8(Availability.Status.Open));
        availability.close(stale);
        assertEq(escrow.claimable(challenger), BOND, "the stale bond returns");
        assertEq(holds.holdsAt(10), 1, "the new challenge still holds the seq");
    }

    /// @notice The deadline passing on a challenge whose checkpoint is gone closes it rather than striking again.
    function test_aStrikeOfACheckpointNoLongerHeldClosesInstead() public {
        _post(20);
        uint256 id = _challenge(20, 0);
        vm.prank(disputer);
        store.strike(1);
        vm.warp(block.timestamp + DEADLINE);
        availability.strike(id);
        assertEq(uint8(availability.challengeOf(id).status), uint8(Availability.Status.Closed));
        assertEq(escrow.claimable(challenger), BOND);
    }

    // ── Deployment ──

    // Each refused deployment ends its test: a test's contract creations run through `vm.deployCode`, whose revert
    // ends the test, so nothing after an expected refusal of one would run.

    function test_theConstructorRefusesAnotherVaultsEscrow() public {
        BondEscrow foreign = new BondEscrow(usdc, makeAddr("another vault"), BOND, BOND, BOND, 2_000, 8, 30 days);
        vm.expectRevert(Availability.WrongVault.selector);
        new Availability(vault, foreign, DEADLINE, GAS_RATE, BOND_BURN_BPS);
    }

    function test_theConstructorRefusesADeadlineUnderAMinute() public {
        vm.expectRevert(abi.encodeWithSelector(Availability.InvalidDeadline.selector, uint64(59)));
        new Availability(vault, escrow, 59, GAS_RATE, BOND_BURN_BPS);
    }

    function test_theConstructorRefusesADeadlineOverSevenDays() public {
        vm.expectRevert(abi.encodeWithSelector(Availability.InvalidDeadline.selector, uint64(7 days + 1)));
        new Availability(vault, escrow, 7 days + 1, GAS_RATE, BOND_BURN_BPS);
    }

    function test_theConstructorTakesABurnShareFromOneToOneShortOfTheWhole() public {
        assertEq(availability.bondBurnBps(), BOND_BURN_BPS);
        assertEq(new Availability(vault, escrow, DEADLINE, GAS_RATE, 1).bondBurnBps(), 1);
        assertEq(new Availability(vault, escrow, DEADLINE, GAS_RATE, 9_999).bondBurnBps(), 9_999);
    }

    function test_theConstructorRefusesABurnShareOfZero() public {
        vm.expectRevert(abi.encodeWithSelector(BondBurn.InvalidBondBurn.selector, 0));
        new Availability(vault, escrow, DEADLINE, GAS_RATE, 0);
    }

    function test_theConstructorRefusesABurnShareOfTheWholeBond() public {
        vm.expectRevert(abi.encodeWithSelector(BondBurn.InvalidBondBurn.selector, 10_000));
        new Availability(vault, escrow, DEADLINE, GAS_RATE, 10_000);
    }

    function test_theConstructorRefusesAVaultWithNoHolds() public {
        Vault bare = _vaultWithNoHolds();
        BondEscrow bareEscrow = new BondEscrow(usdc, address(bare), BOND, BOND, BOND, 2_000, 8, 30 days);
        vm.expectRevert(Availability.NoHolds.selector);
        new Availability(bare, bareEscrow, DEADLINE, GAS_RATE, BOND_BURN_BPS);
    }

    function test_theHoldsRefuseAVaultWhoseStoreNamesOtherHolds() public {
        vm.expectRevert(abi.encodeWithSelector(CheckpointHolds.WrongStore.selector, address(holds)));
        new CheckpointHolds(vault);
    }
}
