// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Availability} from "../src/Availability.sol";
import {BondEscrow} from "../src/BondEscrow.sol";
import {ReplayDispute} from "../src/ReplayDispute.sol";
import {ReplayDisputeExtension} from "../src/ReplayDisputeExtension.sol";
import {ReplayDisputeState} from "../src/ReplayDisputeState.sol";
import {ReplayDisputeTakeOver} from "../src/ReplayDisputeTakeOver.sol";
import {TEST_PQ_KEY} from "./mocks/MockPqVerifier.sol";
import {TakeOverProbe} from "./mocks/TakeOverProbe.sol";
import {BOND_BURN_BPS} from "./helpers/BondBurnTerms.sol";
import {CommandBuilder} from "./helpers/CommandBuilder.sol";
import {ReplayDisputeTest} from "./helpers/ReplayDisputeTest.sol";

/// A reserved defence's take-over: the member that holds the epoch's key next takes over a reserved defence whose
/// opener stopped, and wins it. Only the epoch's key, or the signer in force once the epoch ended, authorizes it, for
/// one defence and from one defender.
contract ReplayDisputeTakeOverTest is ReplayDisputeTest {
    uint64 internal constant SEQ = 300;

    address internal successor = makeAddr("successor");

    /// @notice The opener posts a round and stops. Within the defender's move, the next holder of the epoch's key
    /// takes the defence over and posts the next round. The challenger, which has no answer to an honest claim, misses
    /// its move, so the defence wins and nothing is struck.
    function test_theNextHolderOfTheKeyTakesOverAStoppedOpenersDefenceAndWins() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        uint256 g = _defendReserved(id, operator);
        uint64[] memory points = ext.points(g);
        ReplayDisputeState.Claim[] memory theirs = _claimsAt(false, points, true);
        vm.prank(operator);
        game.post(g, theirs);
        vm.prank(challenger);
        game.answer(g, theirs, _claimsAt(true, points, true), 0);

        vm.warp(block.timestamp + MOVE / 2);
        vm.expectEmit(address(game));
        emit ReplayDisputeState.TakenOver(g, operator, successor);
        _takeOver(g, successor, KEY);
        assertEq(ext.gameAt(g).defender, successor, "the successor defends");
        ReplayDisputeState.Claim[] memory next = _claimsAt(false, ext.points(g), true);
        vm.prank(operator);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotYourMove.selector, g));
        game.post(g, next);
        vm.prank(successor);
        game.post(g, next);

        vm.warp(block.timestamp + MOVE);
        ext.timeout(g);
        assertEq(uint8(ext.gameAt(g).outcome), uint8(ReplayDisputeState.Outcome.DefenderWon));
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Lost));
        assertTrue(store.hasCheckpointAt(SEQ), "nothing struck");
    }

    /// @notice A key of no epoch, and the next epoch's key while the checkpoint's epoch is in force, take nothing over.
    /// Once a promotion ends the epoch, the signer in force does.
    function test_aTakeOverNeedsTheEpochsKeyOrTheSignerInForce() public {
        _postDisputed(SEQ);
        uint256 g = _defendReserved(_challengeReplay(SEQ), operator);
        for (uint256 i; i < 2; ++i) {
            (uint8 v, bytes32 r, bytes32 s) = vm.sign([uint256(0x9999), NEXT_KEY][i], _digest(g, operator, successor));
            vm.prank(successor);
            vm.expectRevert(ReplayDisputeState.NotAuthorized.selector);
            taker.takeOver(g, successor, abi.encodePacked(r, s, v), "");
        }
        vm.prank(address(governance));
        vault.setSigner(vm.addr(NEXT_KEY), TEST_PQ_KEY);
        vm.warp(block.timestamp + MOVE / 2);
        _takeOver(g, successor, NEXT_KEY);
        assertEq(ext.gameAt(g).defender, successor, "the signer in force");
    }

    /// @notice A take-over is for one defence and from one defender: replayed for another challenge's reserved
    /// defence, or once another holder took the defence over, it moves nothing.
    function test_aTakeOverMovesOnlyTheDefenceAndTheDefenderItNames() public {
        _postDisputed(SEQ);
        uint256 first = _defendReserved(_challengeReplay(SEQ), operator);
        uint256 second = _defendReserved(_challengeReplay(SEQ), operator);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(KEY, _digest(first, operator, successor));
        bytes memory signature = abi.encodePacked(r, s, v);
        vm.prank(successor);
        vm.expectRevert(ReplayDisputeState.NotAuthorized.selector);
        taker.takeOver(second, successor, signature, "");

        address third = makeAddr("third");
        vm.warp(block.timestamp + MOVE / 2);
        _takeOver(first, third, KEY);
        vm.prank(successor);
        vm.expectRevert(ReplayDisputeState.NotAuthorized.selector);
        taker.takeOver(first, successor, signature, "");
        assertEq(ext.gameAt(first).defender, third, "the later holder keeps it");
    }

    /// @notice Each authorization moves the defence once, and each move changes hands once. A defence that returns to
    /// its first holder is not handed on again by the first authorization, and a new holder keeps the rest of its move.
    function test_eachAuthorizationAndEachMoveHandsTheDefenceOnOnce() public {
        _postDisputed(SEQ);
        uint256 g = _defendReserved(_challengeReplay(SEQ), operator);
        vm.warp(block.timestamp + MOVE / 2);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(KEY, _digest(g, operator, successor));
        bytes memory first = abi.encodePacked(r, s, v);
        taker.takeOver(g, successor, first, "");
        assertEq(ext.takenOverAt(g), ext.gameAt(g).due, "the move it changed hands in");
        (v, r, s) = vm.sign(KEY, _digest(g, successor, operator));
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotStalled.selector, g));
        taker.takeOver(g, operator, abi.encodePacked(r, s, v), "");

        // The successor posts its round; at its next move it stalls, and the defence returns to the operator.
        uint64[] memory points = ext.points(g);
        ReplayDisputeState.Claim[] memory theirs = _claimsAt(false, points, true);
        vm.prank(successor);
        game.post(g, theirs);
        vm.prank(challenger);
        game.answer(g, theirs, _claimsAt(true, points, true), 0);
        _stallAndHandTo(g, operator);
        assertEq(ext.gameAt(g).defender, operator);
        vm.expectRevert(ReplayDisputeState.NotAuthorized.selector);
        taker.takeOver(g, successor, first, "");
        assertEq(ext.gameAt(g).defender, operator, "the first authorization moved it once only");
    }

    /// @notice A stalled defender is taken over in each stage where it owes a move: the opening, the claims inside the
    /// command and its list. A defender that has listed owes nothing, and nor does one a publication holds.
    function test_aStalledDefenderIsTakenOverInEachStageItOwesAMove() public {
        _postDisputed(SEQ);
        uint256 g = _defendReserved(_challengeReplay(SEQ), operator);
        _playCommands(g);
        assertEq(uint8(ext.gameAt(g).stage), uint8(ReplayDisputeState.Stage.Opening));
        _stallAndHandTo(g, successor);
        ReplayDisputeState.Claim[] memory first = _claimsAt(false, _topPoints(), false);
        ReplayDisputeState.Opening memory opening = _opening(g);
        vm.prank(successor);
        game.open(g, opening, first);
        _answerSteps(g, _topPoints());
        assertEq(uint8(ext.gameAt(g).stage), uint8(ReplayDisputeState.Stage.Steps));
        _stallAndHandTo(g, operator);
        while (ext.gameAt(g).stage == ReplayDisputeState.Stage.Steps) {
            uint64[] memory points = ext.points(g);
            ReplayDisputeState.Claim[] memory theirs = _claimsAt(false, points, false);
            vm.prank(operator);
            game.post(g, theirs);
            _answerSteps(g, points);
        }
        assertEq(uint8(ext.gameAt(g).stage), uint8(ReplayDisputeState.Stage.Lists));
        _stallAndHandTo(g, successor);
        vm.prank(successor);
        game.list(g, "[]");
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(KEY, _digest(g, successor, operator));
        vm.warp(ext.gameAt(g).due - 1);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotStalled.selector, g));
        taker.takeOver(g, operator, abi.encodePacked(r, s, v), "");

        // A publication holds a second defence inside its command: no take-over while it does.
        uint256 held = _defendReserved(_challengeReplay(SEQ), operator);
        _playCommands(held);
        ReplayDisputeState.Claim[] memory opened = _claimsAt(false, _topPoints(), false);
        ReplayDisputeState.Opening memory heldOpening = _opening(held);
        vm.prank(operator);
        game.open(held, heldOpening, opened);
        _answerSteps(held, _topPoints());
        vm.warp(ext.gameAt(held).due - MOVE / 2);
        vm.prank(challenger);
        ext.request(held, ANY_BOND);
        (v, r, s) = vm.sign(KEY, _digest(held, operator, successor));
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotStalled.selector, held));
        taker.takeOver(held, successor, abi.encodePacked(r, s, v), "");
    }

    /// @notice A move whose defence changed hands keeps that one hand-over across a publication's pause. Once the
    /// publication resumes the game with a later due, the new defender keeps the rest of its move.
    function test_aMoveHandedOnKeepsItsOneHandOverAcrossAPublication() public {
        _postDisputed(SEQ);
        uint256 g = _defendReserved(_challengeReplay(SEQ), operator);
        _playCommands(g);
        ReplayDisputeState.Claim[] memory opened = _claimsAt(false, _topPoints(), false);
        ReplayDisputeState.Opening memory opening = _opening(g);
        vm.prank(operator);
        game.open(g, opening, opened);
        _answerSteps(g, _topPoints());
        _stallAndHandTo(g, successor);
        uint64 before = ext.gameAt(g).due;
        vm.prank(challenger);
        ext.request(g, ANY_BOND);
        ReplayDisputeState.Game memory state = ext.gameAt(g);
        // The publication takes time, so the game resumes with a later due.
        vm.warp(block.timestamp + 10 minutes);
        bytes memory entry = CommandBuilder.entry(_command(state.commandSeq), CommandBuilder.SEAL);
        vm.prank(publisher);
        availability.publishCommand(state.request, CommandBuilder.chunks(entry, 0, 1), "");
        ext.resume(g);
        state = ext.gameAt(g);
        assertFalse(state.suspended);
        assertGt(state.due, before, "a later due");
        assertEq(ext.takenOverAt(g), state.due, "the hand-over moved with the due");
        assertGe(block.timestamp + MOVE / 2, state.due, "the new defender would have stalled");
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(KEY, _digest(g, successor, operator));
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotStalled.selector, g));
        taker.takeOver(g, operator, abi.encodePacked(r, s, v), "");
        assertEq(ext.gameAt(g).defender, successor, "the new defender keeps the rest of its move");
    }

    /// @notice A defender that has listed owes nothing in a move that never changed hands, and a move past its due
    /// changes hands no more: a timeout ends it.
    function test_aListedDefenderAndAMovePastItsDueAreNotTakenOver() public {
        _postDisputed(SEQ);
        uint256 g = _defendReserved(_challengeReplay(SEQ), operator);
        _playCommands(g);
        ReplayDisputeState.Claim[] memory first = _claimsAt(false, _topPoints(), false);
        ReplayDisputeState.Opening memory opening = _opening(g);
        vm.prank(operator);
        game.open(g, opening, first);
        _answerSteps(g, _topPoints());
        while (ext.gameAt(g).stage == ReplayDisputeState.Stage.Steps) {
            uint64[] memory points = ext.points(g);
            ReplayDisputeState.Claim[] memory theirs = _claimsAt(false, points, false);
            vm.prank(operator);
            game.post(g, theirs);
            _answerSteps(g, points);
        }
        assertEq(uint8(ext.gameAt(g).stage), uint8(ReplayDisputeState.Stage.Lists));
        assertTrue(ext.takenOverAt(g) != ext.gameAt(g).due, "the move never changed hands");
        vm.prank(operator);
        game.list(g, "[]");
        vm.warp(ext.gameAt(g).due - MOVE / 2);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(KEY, _digest(g, operator, successor));
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotStalled.selector, g));
        taker.takeOver(g, successor, abi.encodePacked(r, s, v), "");

        // A second defence whose move goes unmade past its due, with no timeout yet, is not taken over.
        uint256 late = _defendReserved(_challengeReplay(SEQ), operator);
        vm.warp(ext.gameAt(late).due);
        (v, r, s) = vm.sign(KEY, _digest(late, operator, successor));
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotStalled.selector, late));
        taker.takeOver(late, successor, abi.encodePacked(r, s, v), "");
    }

    /// @notice A defender that still has half its move's time, or whose challenger is to move, keeps its defence: no
    /// take-over moves it before it stalls.
    function test_aDefenceThatHasNotStalledStays() public {
        _postDisputed(SEQ);
        uint256 g = _defendReserved(_challengeReplay(SEQ), operator);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(KEY, _digest(g, operator, successor));
        bytes memory signature = abi.encodePacked(r, s, v);
        vm.warp(block.timestamp + MOVE / 2 - 1);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotStalled.selector, g));
        taker.takeOver(g, successor, signature, "");
        ReplayDisputeState.Claim[] memory claims = _claimsAt(false, ext.points(g), true);
        vm.prank(operator);
        game.post(g, claims);
        vm.warp(block.timestamp + MOVE - 1);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotStalled.selector, g));
        taker.takeOver(g, successor, signature, "");
        assertEq(ext.gameAt(g).defender, operator);
    }

    /// @notice Only a reserved defence is taken over: an open defence is refused. An empty reserved slot opens for the
    /// new defender within the first move's time, and not past it. A game that ended is refused, and so is no defender.
    function test_aTakeOverOpensAnEmptyReservedSlotAndRefusesOtherDefencesAndEndedGames() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        uint256 open = _defend(id, defender);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotReserved.selector, open));
        taker.takeOver(open, successor, "", "");
        uint256 reserved = game.gameOf(id, 0);
        vm.expectRevert(ReplayDisputeState.NotAuthorized.selector);
        taker.takeOver(reserved, address(0), "", "");

        uint256 late = game.gameOf(_challengeReplay(SEQ), 0);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(KEY, _digest(reserved, address(0), successor));
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotStalled.selector, reserved));
        taker.takeOver(reserved, successor, abi.encodePacked(r, s, v), "");
        vm.warp(block.timestamp + MOVE / 2);
        _takeOver(reserved, successor, KEY);
        assertEq(ext.gameAt(reserved).defender, successor, "the empty slot opened for the new defender");
        assertEq(ext.challengeOf(id).live, 2, "beside the open defence");
        // The opening is the first move's hand-over, so the first move changes hands no more.
        (v, r, s) = vm.sign(KEY, _digest(reserved, successor, operator));
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotStalled.selector, reserved));
        taker.takeOver(reserved, operator, abi.encodePacked(r, s, v), "");

        vm.warp(block.timestamp + MOVE);
        (v, r, s) = vm.sign(KEY, _digest(late, address(0), successor));
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.DefencesClosed.selector, late / 4));
        taker.takeOver(late, successor, abi.encodePacked(r, s, v), "");
        ext.timeout(reserved);
        (v, r, s) = vm.sign(KEY, _digest(reserved, successor, operator));
        vm.expectRevert(
            abi.encodeWithSelector(ReplayDisputeState.WrongStage.selector, reserved, ReplayDisputeState.Stage.Over)
        );
        taker.takeOver(reserved, operator, abi.encodePacked(r, s, v), "");
    }

    /// @notice The take-over's digest is EIP-712 typed data under the game's domain, which binds the chain and the
    /// game. It covers the vault, the defence, both defenders and the defence's last hand-over.
    function test_theTakeOverDigestIsTypedDataOverTheDeploymentTheDefenceAndBothDefenders() public view {
        bytes32 domain = keccak256(
            abi.encode(
                keccak256("EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)"),
                keccak256("EngineReplayDispute"),
                keccak256("1"),
                block.chainid,
                address(game)
            )
        );
        bytes32 typed = keccak256(
            abi.encode(
                keccak256("TakeOver(address vault,uint256 game,address from,address to,uint64 lastHandOver)"),
                address(vault),
                uint256(4),
                operator,
                successor,
                uint64(0)
            )
        );
        bytes32 digest = taker.takeOverDigest(4, operator, successor);
        assertEq(digest, keccak256(abi.encodePacked("\x19\x01", domain, typed)));
        assertTrue(digest != taker.takeOverDigest(8, operator, successor), "another defence");
        assertTrue(digest != taker.takeOverDigest(4, successor, operator), "another pair of defenders");
    }

    /// @notice A take-over sent to the game reaches the take-over extension, by way of the game's extension, and runs
    /// as the game. The game's storage holds the hand-over. The take-over extension's own storage holds nothing.
    function test_aTakeOverSentToTheGameRunsInTheTakeOverExtensionOverTheGamesStorage() public {
        _postDisputed(SEQ);
        uint256 g = _defendReserved(_challengeReplay(SEQ), operator);
        uint64 due = ext.gameAt(g).due;
        vm.warp(due - MOVE / 2);
        ReplayDisputeTakeOver own = ext.takeOverExtension();
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(KEY, _digest(g, operator, successor));
        bytes memory call =
            abi.encodeCall(ReplayDisputeTakeOver.takeOver, (g, successor, abi.encodePacked(r, s, v), ""));
        vm.expectCall(address(own), call);
        vm.prank(successor);
        (bool ok,) = address(game).call(call);
        assertTrue(ok, "the game runs the take-over");
        assertEq(ext.gameAt(g).defender, successor, "the game's storage holds the new defender");
        assertEq(game.takenOverAt(g), due, "and the move in which it changed hands");
        assertEq(own.takenOverAt(g), 0, "the take-over extension's own storage holds nothing");
        assertEq(own.challengeCount(), 0, "and no challenge");
    }

    /// @notice A selector that neither the game nor either extension knows reverts. So does a call of either extension
    /// on its own address.
    function test_anUnknownCallRevertsAndNeitherExtensionRunsOnItsOwn() public {
        (bool ok, bytes memory reason) = address(game).call(abi.encodeWithSelector(bytes4(0xdeadbeef), uint256(1)));
        assertFalse(ok, "an unknown selector reverts");
        assertEq(reason.length, 0, "with no reason, as the take-over extension has no fallback");
        ReplayDisputeExtension extension = game.extension();
        vm.expectRevert(ReplayDisputeState.NotDelegated.selector);
        ReplayDisputeTakeOver(address(extension)).takeOver(4, successor, "", "");
        ReplayDisputeTakeOver own = extension.takeOverExtension();
        vm.expectRevert(ReplayDisputeState.NotDelegated.selector);
        own.takeOver(4, successor, "", "");
        vm.expectRevert(ReplayDisputeState.NotDelegated.selector);
        own.takeOverDigest(4, operator, successor);
    }

    /// @notice A call that reaches the take-over extension through the game and the extension runs at the game's
    /// address, and the game's caller is its `msg.sender`.
    function test_aCallThroughBothDelegationsKeepsTheCallerAndTheGamesAddress() public {
        uint64[3] memory times = [MOVE, PROOF_WINDOW, SESSION];
        TakeOverProbe probe = new TakeOverProbe(vault, escrow, availability, GENESIS, times, WEIGHT);
        ReplayDisputeExtension extension =
            new ReplayDisputeExtension(vault, escrow, availability, probe, GENESIS, times, WEIGHT);
        ReplayDispute probed = new ReplayDispute(vault, escrow, availability, extension, GENESIS, times, WEIGHT, LEVELS);
        vm.prank(successor);
        (address sender, address runsAt) = TakeOverProbe(address(probed)).probe();
        assertEq(sender, successor, "the game's caller");
        assertEq(runsAt, address(probed), "the game's address");
    }

    /// @notice The extension rejects a take-over extension whose terms differ from its own in any one term: the
    /// escrow, the availability contract, the genesis root, each of the three times or the list weight. An escrow is
    /// bound to its vault, so the escrow's check also covers a take-over extension over another vault.
    function test_theExtensionTakesOnlyATakeOverExtensionOfItsOwnTerms() public {
        uint64[3] memory times = [MOVE, PROOF_WINDOW, SESSION];
        BondEscrow otherEscrow =
            new BondEscrow(usdc, address(vault), BOND, 25_000e6, REPLAY_BOND, FORFEIT_BPS, 8, 30 days);
        Availability otherAvailability = new Availability(vault, escrow, DEADLINE, GAS_RATE, BOND_BURN_BPS);
        ReplayDisputeTakeOver[7] memory others = [
            new ReplayDisputeTakeOver(vault, otherEscrow, availability, GENESIS, times, WEIGHT),
            new ReplayDisputeTakeOver(vault, escrow, otherAvailability, GENESIS, times, WEIGHT),
            new ReplayDisputeTakeOver(vault, escrow, availability, keccak256("another root"), times, WEIGHT),
            new ReplayDisputeTakeOver(vault, escrow, availability, GENESIS, [MOVE + 1, PROOF_WINDOW, SESSION], WEIGHT),
            new ReplayDisputeTakeOver(vault, escrow, availability, GENESIS, [MOVE, PROOF_WINDOW + 1, SESSION], WEIGHT),
            new ReplayDisputeTakeOver(vault, escrow, availability, GENESIS, [MOVE, PROOF_WINDOW, SESSION + 1], WEIGHT),
            new ReplayDisputeTakeOver(vault, escrow, availability, GENESIS, times, WEIGHT + 1)
        ];
        for (uint256 i; i < others.length; ++i) {
            vm.expectRevert(ReplayDisputeState.WrongExtension.selector);
            new ReplayDisputeExtension(vault, escrow, availability, others[i], GENESIS, times, WEIGHT);
        }
        new ReplayDisputeExtension(
            vault,
            escrow,
            availability,
            new ReplayDisputeTakeOver(vault, escrow, availability, GENESIS, times, WEIGHT),
            GENESIS,
            times,
            WEIGHT
        );
    }

    // ── Helpers ──

    /// @dev Returns the digest that hands `g` from `from` to `to`.
    function _digest(uint256 g, address from, address to) internal view returns (bytes32) {
        return taker.takeOverDigest(g, from, to);
    }

    /// @dev Waits until `g`'s defender has had half its move's time, then hands `g` to `to` under the checkpoint's key.
    function _stallAndHandTo(uint256 g, address to) internal {
        vm.warp(ext.gameAt(g).due - MOVE / 2);
        _takeOver(g, to, KEY);
        assertEq(ext.gameAt(g).defender, to);
    }

    /// @dev Hands `g` from its defender to `to`, authorized by the signer whose private key is `key`.
    function _takeOver(uint256 g, address to, uint256 key) internal {
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(key, _digest(g, ext.gameAt(g).defender, to));
        vm.prank(to);
        taker.takeOver(g, to, abi.encodePacked(r, s, v), "");
    }

    /// @dev Opens challenge `id`'s reserved defence as `who`, authorized by the checkpoint's signer.
    function _defendReserved(uint256 id, address who) internal returns (uint256 g) {
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(KEY, game.reservedDigest(id, who));
        vm.prank(who);
        g = game.defendReserved(id, abi.encodePacked(r, s, v), "");
    }
}
