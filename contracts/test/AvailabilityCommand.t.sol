// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Availability} from "../src/Availability.sol";
import {AvailabilityTest} from "./helpers/AvailabilityTest.sol";
import {CommandBuilder} from "./helpers/CommandBuilder.sol";
import {RangeBuilder} from "./helpers/RangeBuilder.sol";

/// A replay dispute game's request of one command: only a dispute contract holding the checkpoint asks; the command is
/// published as a range is, in 64 KiB chunks against the prefixes the game names; a standing publication records how
/// the entry compares with the game's input commitment I, which a later request reads at once, a failed framing
/// contradicting it; none by the deadline closes the request. A request never strikes.
contract AvailabilityCommandTest is AvailabilityTest {
    uint64 internal constant SEQ = 10;
    uint64 internal constant TS = 1_800_000_000_000;

    bytes internal command;
    bytes internal entry;

    /// @dev Logs ticks through seq 9, the command at seq 10 with a reference of `padding` bytes, and posts the
    /// checkpoint at seq 10, which the dispute contract the tests act as holds.
    function _setUpCommand(uint256 padding) internal {
        _logThrough(SEQ - 1);
        command = CommandBuilder.sequenced(SEQ, TS, padding);
        entry = CommandBuilder.entry(command, CommandBuilder.SEAL);
        _append(entry);
        _postAt(SEQ, new uint64[](0), keccak256("root"), KEY);
        vm.prank(disputer);
        holds.hold(SEQ);
    }

    function _input() internal view returns (Availability.Input memory) {
        return CommandBuilder.input(command, CommandBuilder.SEAL);
    }

    function _request(Availability.Input memory input) internal returns (uint256 id, Availability.Verdict verdict) {
        vm.prank(disputer);
        (id, verdict) = availability.requestCommand(SEQ, SEQ, prefixes[SEQ - 1], prefixes[SEQ], input);
    }

    function _publish(uint256 id, bytes memory pieces) internal {
        vm.prank(publisher);
        availability.publishCommand(id, pieces, "");
    }

    // ── Asking ──

    function test_onlyADisputeContractHoldingTheCheckpointAsks() public {
        _setUpCommand(0);
        Availability.Input memory input = _input();
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(Availability.NotHolder.selector, challenger, SEQ));
        availability.requestCommand(SEQ, SEQ, prefixes[SEQ - 1], prefixes[SEQ], input);
        vm.prank(disputer);
        holds.release(SEQ);
        vm.prank(disputer);
        vm.expectRevert(abi.encodeWithSelector(Availability.NotHolder.selector, disputer, SEQ));
        availability.requestCommand(SEQ, SEQ, prefixes[SEQ - 1], prefixes[SEQ], input);
    }

    function test_aRequestOfNoBytesOrOverTheCapOrWithNoSealIsRefused() public {
        _setUpCommand(0);
        Availability.Input memory input = _input();
        input.length = 0;
        vm.prank(disputer);
        vm.expectRevert(Availability.InvalidInput.selector);
        availability.requestCommand(SEQ, SEQ, prefixes[SEQ - 1], prefixes[SEQ], input);
        input.length = availability.MAX_COMMAND_BYTES() + 1;
        vm.prank(disputer);
        vm.expectRevert(Availability.InvalidInput.selector);
        availability.requestCommand(SEQ, SEQ, prefixes[SEQ - 1], prefixes[SEQ], input);
        input = _input();
        input.sealLength = 0;
        vm.prank(disputer);
        vm.expectRevert(Availability.InvalidInput.selector);
        availability.requestCommand(SEQ, SEQ, prefixes[SEQ - 1], prefixes[SEQ], input);
        input.sealLength = uint32(availability.MAX_SEAL_BYTES() + 1);
        vm.prank(disputer);
        vm.expectRevert(Availability.InvalidInput.selector);
        availability.requestCommand(SEQ, SEQ, prefixes[SEQ - 1], prefixes[SEQ], input);
        // The longest seal a request names is the longest the call ending its entry can read.
        input.sealLength = uint32(availability.MAX_SEAL_BYTES());
        (uint256 id,) = _request(input);
        assertEq(availability.commandOf(id).input.sealLength, availability.TAIL() - 9);
    }

    /// @notice A request posts no bond and holds nothing, and the same request while it is open is shared.
    function test_aRequestTakesNoBondOrHoldAndTheSameRequestIsShared() public {
        _setUpCommand(0);
        uint256 holdsBefore = holds.holdsAt(SEQ);
        (uint256 id, Availability.Verdict verdict) = _request(_input());
        assertEq(uint8(verdict), uint8(Availability.Verdict.None));
        assertEq(holds.holdsAt(SEQ), holdsBefore);
        assertEq(usdc.balanceOf(address(escrow)), 0);
        Availability.Challenge memory c = availability.challengeOf(id);
        assertTrue(c.command && c.bounded);
        assertEq(c.firstSeq, SEQ);
        assertEq(c.endSeq, SEQ);
        assertEq(c.dueAt, block.timestamp + DEADLINE);
        (uint256 again,) = _request(_input());
        assertEq(again, id);
    }

    /// @notice A request past its deadline is shared with no later game: asked again, it closes unanswered and a new
    /// request opens with a deadline of its own, which a publication then answers.
    function test_aRequestPastItsDeadlineIsNotSharedAndANewOneOpens() public {
        _setUpCommand(0);
        (uint256 stale,) = _request(_input());
        vm.warp(block.timestamp + DEADLINE);
        vm.expectEmit(address(availability));
        emit Availability.ChallengeClosed(stale);
        (uint256 fresh,) = _request(_input());
        assertEq(fresh, stale + 1, "a request of its own");
        assertEq(uint8(availability.challengeOf(stale).status), uint8(Availability.Status.Closed));
        assertEq(availability.challengeOf(fresh).dueAt, block.timestamp + DEADLINE, "with a deadline of its own");
        _publish(fresh, CommandBuilder.chunks(entry, 0, 1));
        assertEq(uint8(availability.challengeOf(fresh).status), uint8(Availability.Status.Published));
        assertEq(uint8(availability.commandOf(fresh).verdict), uint8(Availability.Verdict.Matched));
    }

    // ── Publishing ──

    /// @notice A one-chunk command that matches I answers the request, records the verdict, and a later request of the
    /// same command and I reads it at once.
    function test_aMatchingPublicationIsRecordedAndReadAtOnceAfter() public {
        _setUpCommand(0);
        (uint256 id,) = _request(_input());
        bytes memory pieces = CommandBuilder.chunks(entry, 0, 1);
        vm.expectEmit(address(availability));
        emit Availability.CommandPublished(
            id,
            publisher,
            Availability.Verdict.Matched,
            abi.encodeCall(Availability.publishCommand, (id, pieces, bytes(""))).length
        );
        _publish(id, pieces);
        Availability.Command memory answered = availability.commandOf(id);
        assertEq(uint8(answered.verdict), uint8(Availability.Verdict.Matched));
        assertEq(answered.publisher, publisher);
        assertEq(answered.doneAt, block.timestamp);
        assertEq(uint8(availability.challengeOf(id).status), uint8(Availability.Status.Published));
        (uint256 later, Availability.Verdict verdict) = _request(_input());
        assertEq(later, 0);
        assertEq(uint8(verdict), uint8(Availability.Verdict.Matched));
    }

    function test_aPublicationContradictsAnIWhoseLengthRootOrSealIsNotTheEntrys() public {
        _setUpCommand(0);
        Availability.Input[] memory wrong = new Availability.Input[](5);
        for (uint256 i; i < wrong.length; ++i) {
            wrong[i] = _input();
        }
        wrong[0].length -= 1;
        wrong[1].length += 1;
        wrong[2].root = keccak256("another root");
        wrong[3].seal = keccak256("another seal");
        wrong[4].sealLength -= 1;
        for (uint256 i; i < wrong.length; ++i) {
            (uint256 id,) = _request(wrong[i]);
            _publish(id, CommandBuilder.chunks(entry, 0, 1));
            assertEq(
                uint8(availability.commandOf(id).verdict), uint8(Availability.Verdict.Contradicted), "contradicted"
            );
        }
    }

    /// @notice A command of three chunks publishes across two calls, the last two chunks in the last, and matches.
    function test_aCommandOfSeveralChunksPublishesAcrossCallsAndMatches() public {
        _setUpCommand(2 * CommandBuilder.CHUNK + 100);
        assertEq(CommandBuilder.count(entry), 3);
        (uint256 id,) = _request(_input());
        _publish(id, CommandBuilder.chunks(entry, 0, 1));
        assertEq(uint8(availability.commandOf(id).verdict), uint8(Availability.Verdict.None));
        _publish(id, CommandBuilder.chunks(entry, 1, 3));
        assertEq(uint8(availability.commandOf(id).verdict), uint8(Availability.Verdict.Matched));
    }

    /// @notice An entry whose last chunk is too short for its seal's ending ends with the previous chunk's tail, which
    /// must be the one the publication kept the hash of.
    function test_aSealAcrossTwoChunksEndsWithThePreviousChunksTail() public {
        // The entry's last chunk holds 20 bytes, fewer than the seal's key, the seal and the brace.
        uint256 shortBy = CommandBuilder.entry(CommandBuilder.sequenced(SEQ, TS, 1), CommandBuilder.SEAL).length - 1;
        _setUpCommand(CommandBuilder.CHUNK - shortBy + 20);
        assertEq(entry.length % CommandBuilder.CHUNK, 20);
        (uint256 id,) = _request(_input());
        _publish(id, CommandBuilder.chunks(entry, 0, 1));
        bytes memory last = CommandBuilder.chunks(entry, 1, 2);
        uint256 tail = availability.TAIL();
        bytes memory previousTail = RangeBuilder.slice(entry, CommandBuilder.CHUNK - tail, CommandBuilder.CHUNK);
        vm.prank(publisher);
        vm.expectRevert(abi.encodeWithSelector(Availability.InvalidPieces.selector, id, uint256(0)));
        availability.publishCommand(id, last, "");
        bytes memory forged = bytes.concat(previousTail);
        forged[0] = 0x00;
        vm.prank(publisher);
        vm.expectRevert(abi.encodeWithSelector(Availability.InvalidPieces.selector, id, uint256(0)));
        availability.publishCommand(id, last, forged);
        vm.prank(publisher);
        availability.publishCommand(id, last, previousTail);
        assertEq(uint8(availability.commandOf(id).verdict), uint8(Availability.Verdict.Matched));
    }

    /// @notice A call gives a previous chunk's tail only where the request reads one, so no publisher is paid for bytes
    /// the request does not read: a call that does not end the entry gives none, and nor does one whose last chunk holds
    /// the seal's ending, whether its entry is of one chunk or of several.
    function test_aCallGivesAPreviousTailOnlyWhereTheRequestReadsOne() public {
        uint256 tail = availability.TAIL();
        // One chunk: no chunk before it to give the tail of.
        _setUpCommand(0);
        (uint256 one,) = _request(_input());
        vm.prank(publisher);
        vm.expectRevert(abi.encodeWithSelector(Availability.InvalidPieces.selector, one, uint256(0)));
        availability.publishCommand(one, CommandBuilder.chunks(entry, 0, 1), new bytes(32));
        // Three chunks, the last holding the seal's ending, at seq 11.
        command = CommandBuilder.sequenced(SEQ + 1, TS, 2 * CommandBuilder.CHUNK + 100);
        entry = CommandBuilder.entry(command, CommandBuilder.SEAL);
        _append(entry);
        _postAt(SEQ + 1, new uint64[](0), keccak256("root 11"), KEY);
        vm.prank(disputer);
        holds.hold(SEQ + 1);
        vm.prank(disputer);
        (uint256 id,) = availability.requestCommand(SEQ + 1, SEQ + 1, prefixes[SEQ], prefixes[SEQ + 1], _input());
        bytes memory firstTail = RangeBuilder.slice(entry, CommandBuilder.CHUNK - tail, CommandBuilder.CHUNK);
        vm.prank(publisher);
        vm.expectRevert(abi.encodeWithSelector(Availability.InvalidPieces.selector, id, CommandBuilder.CHUNK + 4));
        availability.publishCommand(id, CommandBuilder.chunks(entry, 0, 2), firstTail);
        _publish(id, CommandBuilder.chunks(entry, 0, 2));
        // The second chunk's own tail, which a short last chunk would need, pads the ending call.
        bytes memory last = CommandBuilder.chunks(entry, 2, 3);
        bytes memory padding = RangeBuilder.slice(entry, 2 * CommandBuilder.CHUNK - tail, 2 * CommandBuilder.CHUNK);
        vm.prank(publisher);
        vm.expectRevert(abi.encodeWithSelector(Availability.InvalidPieces.selector, id, uint256(0)));
        availability.publishCommand(id, last, padding);
        _publish(id, last);
        Availability.Command memory answered = availability.commandOf(id);
        assertEq(uint8(answered.verdict), uint8(Availability.Verdict.Matched));
        uint256 encodings = abi.encodeCall(
                Availability.publishCommand, (id, CommandBuilder.chunks(entry, 0, 2), bytes(""))
            )
            .length + abi.encodeCall(Availability.publishCommand, (id, last, bytes(""))).length;
        assertEq(answered.calldataBytes, encodings, "the publisher's gas counts its calls' encodings and no tail");
    }

    function test_aPublicationThatDoesNotReachThePrefixIsDiscarded() public {
        _setUpCommand(0);
        (uint256 id,) = _request(_input());
        bytes memory other = CommandBuilder.entry(command, '{"other":1}');
        vm.expectEmit(address(availability));
        emit Availability.PublicationDiscarded(id, publisher);
        _publish(id, CommandBuilder.chunks(other, 0, 1));
        assertEq(uint8(availability.challengeOf(id).status), uint8(Availability.Status.Open));
        _publish(id, CommandBuilder.chunks(entry, 0, 1));
        assertEq(uint8(availability.commandOf(id).verdict), uint8(Availability.Verdict.Matched));
    }

    /// @notice A publication that counts as many chunks as the entry, a chunk having landed twice, is ended by one call of
    /// a whole zero chunk, as the node sends, which the contract discards, and is then published again from the start.
    function test_aPublicationOverrunByARepeatedChunkIsEndedDiscardedAndPublishedAgain() public {
        _setUpCommand(CommandBuilder.CHUNK + 100);
        assertEq(CommandBuilder.count(entry), 2);
        (uint256 id,) = _request(_input());
        _publish(id, CommandBuilder.chunks(entry, 0, 1));
        _publish(id, CommandBuilder.chunks(entry, 0, 1));
        assertEq(availability.trackOf(id, publisher).chunks, 2, "as many chunks as the entry");
        vm.expectEmit(address(availability));
        emit Availability.PublicationDiscarded(id, publisher);
        _publish(id, abi.encodePacked(uint8(1), uint24(CommandBuilder.CHUNK), new bytes(CommandBuilder.CHUNK)));
        assertFalse(availability.trackOf(id, publisher).started, "discarded");
        _publish(id, CommandBuilder.chunks(entry, 0, 2));
        assertEq(uint8(availability.commandOf(id).verdict), uint8(Availability.Verdict.Matched));
    }

    /// @notice Unpublished by the deadline, a request is closed and strikes nothing: its prefixes are only what a
    /// defence in the game posted.
    function test_aRequestUnpublishedByItsDeadlineClosesStrikingNothing() public {
        _setUpCommand(0);
        (uint256 id,) = _request(_input());
        vm.expectRevert(
            abi.encodeWithSelector(Availability.DeadlineNotPassed.selector, id, uint64(block.timestamp + DEADLINE))
        );
        availability.strike(id);
        vm.warp(block.timestamp + DEADLINE);
        vm.expectEmit(address(availability));
        emit Availability.ChallengeClosed(id);
        availability.strike(id);
        assertEq(uint8(availability.challengeOf(id).status), uint8(Availability.Status.Closed));
        assertTrue(store.hasCheckpointAt(SEQ), "the checkpoint stands");
        assertEq(vault.checkpointSigner(), vm.addr(KEY), "its signer is not retired");
        assertEq(availability.openChallenge(availability.commandOf(id).subject), 0);
        assertEq(holds.holdsAt(SEQ), 1, "the game's hold stays the game's to release");
        // Asked again, the same command is a new request.
        (uint256 again,) = _request(_input());
        assertEq(again, id + 1);
    }

    /// @notice A standing publication whose entry is badly framed, opening as another seq's command, whose bytes the I
    /// names, or not closing with a brace, answers that it contradicts I and strikes nothing.
    function test_aStandingPublicationWithAFailedFramingContradictsI() public {
        bytes[2] memory commands = [CommandBuilder.sequenced(SEQ + 1, TS, 0), CommandBuilder.sequenced(SEQ, TS, 0)];
        bytes[2] memory badly = [
            CommandBuilder.entry(commands[0], CommandBuilder.SEAL),
            bytes.concat(CommandBuilder.entry(commands[1], CommandBuilder.SEAL), " ")
        ];
        uint256 state = vm.snapshotState();
        for (uint256 i; i < badly.length; ++i) {
            vm.revertToState(state);
            _logThrough(SEQ - 1);
            command = commands[i];
            entry = badly[i];
            _append(entry);
            _postAt(SEQ, new uint64[](0), keccak256("root"), KEY);
            vm.prank(disputer);
            holds.hold(SEQ);
            (uint256 id,) = _request(_input());
            _publish(id, CommandBuilder.chunks(entry, 0, 1));
            assertEq(uint8(availability.challengeOf(id).status), uint8(Availability.Status.Published));
            assertEq(uint8(availability.commandOf(id).verdict), uint8(Availability.Verdict.Contradicted));
            assertTrue(store.hasCheckpointAt(SEQ), "the checkpoint stands");
            assertEq(vault.checkpointSigner(), vm.addr(KEY), "its signer is not retired");
        }
    }

    function test_aRangeChallengeAndACommandRequestTakeOnlyTheirOwnPublication() public {
        _setUpCommand(0);
        (uint256 id,) = _request(_input());
        vm.prank(publisher);
        vm.expectRevert(abi.encodeWithSelector(Availability.NotRange.selector, id));
        availability.publish(id, CommandBuilder.chunks(entry, 0, 1));
        uint256 range = _challenge(SEQ, 0);
        vm.prank(publisher);
        vm.expectRevert(abi.encodeWithSelector(Availability.NotCommand.selector, range));
        availability.publishCommand(range, CommandBuilder.chunks(entry, 0, 1), "");
    }

    /// @notice A request whose checkpoint another dispute struck is closed, as a range challenge is.
    function test_aRequestOfAStruckCheckpointCloses() public {
        _setUpCommand(0);
        (uint256 id,) = _request(_input());
        vm.prank(disputer);
        store.strike(1);
        availability.close(id);
        assertEq(uint8(availability.challengeOf(id).status), uint8(Availability.Status.Closed));
        // Nothing of the game's hold moved.
        assertEq(holds.holdsOf(disputer, SEQ), 1);
    }
}
