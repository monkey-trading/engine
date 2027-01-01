// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {stdError} from "forge-std/StdError.sol";

import {Availability} from "../src/Availability.sol";
import {BondEscrow} from "../src/BondEscrow.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {ExitVerifier} from "../src/ExitVerifier.sol";
import {StepStatement} from "../src/IStepVerifier.sol";
import {ReplayDispute} from "../src/ReplayDispute.sol";
import {ReplayDisputeExtension} from "../src/ReplayDisputeExtension.sol";
import {ReplayDisputeState} from "../src/ReplayDisputeState.sol";
import {ReplayDisputeTakeOver} from "../src/ReplayDisputeTakeOver.sol";
import {ReplayProofs} from "../src/ReplayProofs.sol";
import {TEST_PQ_KEY, encodingPqVerifier, pqSign} from "./mocks/MockPqVerifier.sol";
import {CHALLENGE_WINDOW, nextCheckpoint, signCheckpoint} from "./helpers/CheckpointSigning.sol";
import {MAX_RUNTIME} from "./helpers/CodeLimits.sol";
import {CommandBuilder} from "./helpers/CommandBuilder.sol";
import {RangeBuilder} from "./helpers/RangeBuilder.sol";
import {ReplayDisputeTest} from "./helpers/ReplayDisputeTest.sol";

/// The replay dispute game: a bonded challenge holds a checkpoint; defences play 16-way dissections over the commands
/// and then the micro-steps of the disputed command; a verified proof of the last step decides; the challenger strikes
/// the checkpoint only by winning every defence, and the first defence to win ends the challenge.
contract ReplayDisputeGameTest is ReplayDisputeTest {
    uint64 internal constant SEQ = 300;

    // ── Challenges ──

    function test_aChallengeTakesTheReplayBondAndHoldsTheCheckpoint() public {
        _postDisputed(SEQ);
        uint256 before = usdc.balanceOf(challenger);
        uint256 id = _challengeReplay(SEQ);
        assertEq(usdc.balanceOf(challenger), before - REPLAY_BOND);
        assertEq(usdc.balanceOf(address(escrow)), REPLAY_BOND);
        assertEq(holds.holdsOf(address(game), SEQ), 1);
        ReplayDisputeState.Challenge memory c = ext.challengeOf(id);
        assertEq(c.challenger, challenger);
        assertEq(c.start, 10, "the parent's seq plus one");
        assertEq(c.origin.root, _commandClaim(false, 10).root);
        assertEq(c.origin.second, _prefix(10));
        assertEq(c.release, postingRelease, "the release current at the checkpoint's posting");
        assertEq(uint8(c.status), uint8(ReplayDisputeState.Status.Open));
    }

    /// @notice A challenge needs a checkpoint the vault holds inside its window, which it refuses first, whatever posting
    /// the call names, and a claim other than the checkpoint's own.
    function test_aChallengeNeedsACheckpointInItsWindowAndAnotherClaim() public {
        _postDisputed(SEQ);
        CheckpointStore.Stored memory record = store.checkpointAt(SEQ);
        ReplayDisputeState.Claim memory own = _commandClaim(false, SEQ + 1);
        vm.prank(challenger);
        vm.expectRevert(ReplayDisputeState.SameClaim.selector);
        game.challenge(SEQ, record.epoch, record.postedAt, own, ANY_BOND);
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotChallengeable.selector, uint64(SEQ + 1)));
        game.challenge(SEQ + 1, record.epoch, record.postedAt, own, ANY_BOND);
        ReplayDisputeState.Claim memory other = _commandClaim(true, SEQ + 1);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotChallengeable.selector, uint64(SEQ)));
        game.challenge(SEQ, record.epoch + 1, record.postedAt, other, ANY_BOND);
    }

    /// @notice A challenge names the posting its caller judged, and is refused, taking no bond, once the vault holds
    /// another at the seq: one under another signer epoch or posted at another time, as a reorganisation or a strike and
    /// posting again leaves.
    function test_aChallengeNamingAnotherPostingIsRefused() public {
        _postDisputed(SEQ);
        CheckpointStore.Stored memory judged = store.checkpointAt(SEQ);
        ReplayDisputeState.Claim memory claim = _commandClaim(true, SEQ + 1);
        uint64[2][2] memory others = [[judged.epoch + 1, judged.postedAt], [judged.epoch, judged.postedAt - 1]];
        for (uint256 i; i < others.length; ++i) {
            vm.prank(challenger);
            vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.PostingChanged.selector, SEQ));
            game.challenge(SEQ, others[i][0], others[i][1], claim, ANY_BOND);
        }
        // The posting is refused before the claim is compared with it.
        ReplayDisputeState.Claim memory own = ReplayDisputeState.Claim(judged.root, judged.prefix);
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.PostingChanged.selector, SEQ));
        game.challenge(SEQ, judged.epoch + 1, judged.postedAt, own, ANY_BOND);
        _postAgain();
        uint256 before = usdc.balanceOf(challenger);
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.PostingChanged.selector, SEQ));
        game.challenge(SEQ, judged.epoch, judged.postedAt, claim, ANY_BOND);
        assertEq(usdc.balanceOf(challenger), before, "no bond taken");
        assertEq(game.challengeCount(), 0);
        CheckpointStore.Stored memory again = store.checkpointAt(SEQ);
        vm.prank(challenger);
        uint256 id = game.challenge(SEQ, again.epoch, again.postedAt, claim, ANY_BOND);
        assertEq(ext.challengeOf(id).epoch, again.epoch);
    }

    /// @notice Unnamed by the vault, the game can neither bond nor hold.
    function test_anUnnamedGameIsDisabled() public {
        uint64[3] memory times = [MOVE, PROOF_WINDOW, SESSION];
        ReplayDisputeTakeOver takeOverExtension = game.extension().takeOverExtension();
        ReplayDisputeExtension other =
            new ReplayDisputeExtension(vault, escrow, availability, takeOverExtension, GENESIS, times, WEIGHT);
        ReplayDispute unnamed = new ReplayDispute(vault, escrow, availability, other, GENESIS, times, WEIGHT, LEVELS);
        _postDisputed(SEQ);
        vm.prank(challenger);
        usdc.approve(address(unnamed), type(uint256).max);
        ReplayDisputeState.Claim memory claim = _commandClaim(true, SEQ + 1);
        CheckpointStore.Stored memory record = store.checkpointAt(SEQ);
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(BondEscrow.NotDisputeContract.selector, address(unnamed)));
        unnamed.challenge(SEQ, record.epoch, record.postedAt, claim, ANY_BOND);
    }

    /// @notice A challenger reads the replay bond, then the bond doubles before the challenger's challenge lands. The
    /// contract rejects the challenge, though the challenger's allowance covers the doubled bond, and nothing changes. A
    /// challenge that specifies the bond in force opens.
    function test_aChallengeIsRejectedWhenTheReplayBondRoseAboveItsMaximum() public {
        _postDisputed(SEQ);
        CheckpointStore.Stored memory record = store.checkpointAt(SEQ);
        ReplayDisputeState.Claim memory claim = _commandClaim(true, SEQ + 1);
        uint256 bond = escrow.bondOf(BondEscrow.Kind.Replay);
        assertEq(bond, REPLAY_BOND);
        vm.mockCall(
            address(escrow), abi.encodeCall(BondEscrow.bondOf, (BondEscrow.Kind.Replay)), abi.encode(2 * REPLAY_BOND)
        );
        uint256 balance = usdc.balanceOf(challenger);
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.BondAboveMax.selector, 2 * REPLAY_BOND, bond));
        game.challenge(SEQ, record.epoch, record.postedAt, claim, bond);
        assertEq(usdc.balanceOf(challenger), balance, "the challenger keeps its USDC");
        assertEq(ext.challengeCount(), 0, "nothing opened");
        assertEq(holds.holdsAt(SEQ), 0, "nothing held");
        vm.clearMockedCalls();
        vm.prank(challenger);
        game.challenge(SEQ, record.epoch, record.postedAt, claim, bond);
        assertEq(usdc.balanceOf(challenger), balance - REPLAY_BOND);
    }

    // ── Defences ──

    function test_threeOpenDefencesAndTheReservedOneOpenWithinTheFirstMove() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        for (uint256 i; i < 3; ++i) {
            assertEq(_defend(id, sham), game.gameOf(id, i + 1));
        }
        ReplayDisputeState.Challenge memory c = ext.challengeOf(id);
        vm.prank(sham);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.SlotTaken.selector, id, uint256(4)));
        game.defend(id, c.seq, c.epoch, c.postedAt, ANY_BOND);
        assertEq(usdc.balanceOf(address(game)), 3 * REPLAY_BOND);
        // The reserved slot is still open to the signer's authorization.
        assertEq(_defendReserved(id, operator), game.gameOf(id, 0));
        assertEq(ext.challengeOf(id).live, 4);
        vm.prank(sham);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotOpen.selector, uint256(99)));
        game.defend(99, c.seq, c.epoch, c.postedAt, ANY_BOND);
    }

    function test_theReservedDefenceNeedsTheCheckpointSignersAuthorization() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(NEXT_KEY, game.reservedDigest(id, operator));
        vm.prank(operator);
        vm.expectRevert(ReplayDisputeState.NotAuthorized.selector);
        game.defendReserved(id, abi.encodePacked(r, s, v), "");
        // Authorized for the operator, the signature does not carry another caller.
        (v, r, s) = vm.sign(KEY, game.reservedDigest(id, operator));
        vm.prank(sham);
        vm.expectRevert(ReplayDisputeState.NotAuthorized.selector);
        game.defendReserved(id, abi.encodePacked(r, s, v), "");
        _defendReserved(id, operator);
        vm.prank(operator);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.SlotTaken.selector, id, uint256(0)));
        game.defendReserved(id, abi.encodePacked(r, s, v), "");
    }

    /// @notice A defender reads the replay bond, then the bond doubles before the defence lands. The contract rejects
    /// the defence, and the slot stays open. A defence that specifies the bond in force opens.
    function test_aDefenceIsRejectedWhenTheReplayBondRoseAboveItsMaximum() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        ReplayDisputeState.Challenge memory c = ext.challengeOf(id);
        uint256 bond = escrow.bondOf(BondEscrow.Kind.Replay);
        vm.mockCall(
            address(escrow), abi.encodeCall(BondEscrow.bondOf, (BondEscrow.Kind.Replay)), abi.encode(2 * REPLAY_BOND)
        );
        uint256 balance = usdc.balanceOf(sham);
        vm.prank(sham);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.BondAboveMax.selector, 2 * REPLAY_BOND, bond));
        game.defend(id, c.seq, c.epoch, c.postedAt, bond);
        assertEq(usdc.balanceOf(sham), balance, "the defender keeps its USDC");
        assertEq(ext.challengeOf(id).defences, 0, "the slot stays open");
        vm.clearMockedCalls();
        vm.prank(sham);
        assertEq(game.defend(id, c.seq, c.epoch, c.postedAt, bond), game.gameOf(id, 1));
        assertEq(usdc.balanceOf(sham), balance - REPLAY_BOND);
    }

    function test_noDefenceOpensAfterTheFirstMove() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        vm.warp(block.timestamp + MOVE);
        ReplayDisputeState.Challenge memory c = ext.challengeOf(id);
        vm.prank(sham);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.DefencesClosed.selector, id));
        game.defend(id, c.seq, c.epoch, c.postedAt, ANY_BOND);
    }

    /// @notice A defence names the posting its caller judged, and is refused, taking no bond, unless the challenge holds
    /// it: an id that names another challenge, as one a reorganisation put in its place, or another seq, epoch or
    /// posting time.
    function test_aDefenceNamingAnotherPostingIsRefused() public {
        _postDisputed(SEQ);
        uint256 first = _challengeReplay(SEQ);
        ReplayDisputeState.Challenge memory judged = ext.challengeOf(first);
        uint64[3][3] memory others = [
            [judged.seq + 1, judged.epoch, judged.postedAt],
            [judged.seq, judged.epoch + 1, judged.postedAt],
            [judged.seq, judged.epoch, judged.postedAt - 1]
        ];
        for (uint256 i; i < others.length; ++i) {
            vm.prank(sham);
            vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotTheChallenge.selector, first));
            game.defend(first, others[i][0], others[i][1], others[i][2], ANY_BOND);
        }
        // The posting the defender judged is now the second challenge's; the first id holds the struck one.
        _postAgain();
        uint256 second = _challengeReplay(SEQ);
        ReplayDisputeState.Challenge memory current = ext.challengeOf(second);
        uint256 before = usdc.balanceOf(sham);
        vm.prank(sham);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotTheChallenge.selector, first));
        game.defend(first, current.seq, current.epoch, current.postedAt, ANY_BOND);
        assertEq(usdc.balanceOf(sham), before, "no bond taken");
        assertEq(ext.challengeOf(first).defences, 0);
        uint256 expected = game.gameOf(second, 1);
        vm.prank(sham);
        uint256 g = game.defend(second, current.seq, current.epoch, current.postedAt, ANY_BOND);
        assertEq(g, expected);
    }

    /// @notice With no defence, the challenger wins every game there was: the checkpoint is struck and the bond returns.
    function test_aChallengeNoOneDefendsStrikesOnceTheDefencesTimePasses() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        vm.expectRevert(
            abi.encodeWithSelector(ReplayDisputeState.MoveNotDue.selector, id, uint64(block.timestamp + MOVE))
        );
        ext.settle(id);
        vm.warp(block.timestamp + MOVE);
        ext.settle(id);
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Struck));
        assertFalse(store.hasCheckpointAt(SEQ));
        assertEq(escrow.claimable(challenger), REPLAY_BOND);
        assertEq(holds.holdsOf(address(game), SEQ), 0);
    }

    // ── The command dissection ──

    function test_theCommandDissectionNarrowsToTheFirstCommandTheWorldsPartAt() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        uint256 g = _defend(id, defender);
        ReplayDisputeState.Game memory state = ext.gameAt(g);
        assertEq(state.lo, 10);
        assertEq(state.hi, SEQ + 1);
        uint256 rounds;
        while (ext.gameAt(g).stage == ReplayDisputeState.Stage.Commands) {
            uint64[] memory points = ext.points(g);
            ReplayDisputeState.Claim[] memory theirs = _claimsAt(false, points, true);
            vm.prank(defender);
            game.post(g, theirs);
            ReplayDisputeState.Claim[] memory mine = _claimsAt(true, points, true);
            vm.prank(challenger);
            game.answer(g, theirs, mine, 0);
            ++rounds;
        }
        state = ext.gameAt(g);
        assertEq(uint8(state.stage), uint8(ReplayDisputeState.Stage.Opening));
        assertEq(state.hi, falseFrom, "the first position whose roots part");
        assertEq(state.lo, falseFrom - 1);
        assertEq(state.agreed.second, _prefix(falseFrom - 1));
        assertLe(rounds, 3, "291 commands take at most three rounds of 16");
    }

    function test_anAnswerMustGiveTheDefendersClaimsAgain() public {
        _postDisputed(SEQ);
        uint256 g = _defend(_challengeReplay(SEQ), defender);
        uint64[] memory points = ext.points(g);
        ReplayDisputeState.Claim[] memory theirs = _claimsAt(false, points, true);
        vm.prank(defender);
        game.post(g, theirs);
        ReplayDisputeState.Claim[] memory altered = _claimsAt(false, points, true);
        altered[3].root = keccak256("altered");
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.PostedMismatch.selector, g));
        game.answer(g, altered, _claimsAt(true, points, true), 0);
        vm.prank(defender);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotYourMove.selector, g));
        game.answer(g, theirs, theirs, 0);
    }

    function test_aMissedMoveLosesForTheSideWhoseMoveItWas() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        uint256 lazy = _defend(id, defender);
        uint256 played = _defend(id, sham);
        ReplayDisputeState.Claim[] memory claims = _claimsAt(false, ext.points(played), true);
        vm.prank(sham);
        game.post(played, claims);
        vm.warp(block.timestamp + MOVE);
        ext.timeout(lazy);
        assertEq(uint8(ext.gameAt(lazy).outcome), uint8(ReplayDisputeState.Outcome.ChallengerWon));
        assertEq(ext.claimable(challenger), REPLAY_BOND, "a lost defence's bond goes to the challenger");
        // The challenger missed its answer in the other game, which the defence wins, ending the challenge as lost.
        ext.timeout(played);
        assertEq(uint8(ext.gameAt(played).outcome), uint8(ReplayDisputeState.Outcome.DefenderWon));
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Lost));
        assertEq(escrow.claimable(sham), REPLAY_BOND - _share(REPLAY_BOND), "the forfeited bond less the house's share");
        assertEq(ext.claimable(sham), REPLAY_BOND, "the defence's own bond back");
        assertTrue(store.hasCheckpointAt(SEQ));
        assertEq(holds.holdsOf(address(game), SEQ), 0);
    }

    // ── Inside the command ──

    function test_theDefendersOpeningMustExtendItsPrefixAndNamesInit() public {
        _postDisputed(SEQ);
        uint256 g = _defend(_challengeReplay(SEQ), defender);
        _playCommands(g);
        ReplayDisputeState.Opening memory opening = _opening(g);
        opening.halt = keccak256("another digest");
        ReplayDisputeState.Claim[] memory claims = _claimsAt(false, _topPoints(), false);
        vm.prank(defender);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.HaltMismatch.selector, g));
        game.open(g, opening, claims);
        opening = _opening(g);
        vm.prank(defender);
        game.open(g, opening, claims);
        ReplayDisputeState.Game memory state = ext.gameAt(g);
        uint64 seq = falseFrom - 1;
        assertEq(state.commandSeq, seq);
        assertEq(
            state.agreed.second,
            game.init().hash(seq, TS, opening.inputRoot, opening.inputLength, keccak256(CommandBuilder.SEAL))
        );
        assertEq(state.agreed.root, _commandClaim(false, seq).root);
        assertEq(state.defenderClaim.second, _digest(seq));
        assertEq(state.hi, HORIZON);
        assertTrue(state.atTop);
    }

    /// @notice An opening whose command or seal is longer than Availability publishes loses for the defender, while a
    /// seal of the longest length a request names is taken, and its command can be asked for.
    function test_anOpeningAvailabilityCouldNotPublishLosesForTheDefender() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        uint256[3] memory g = [_defend(id, defender), _defend(id, sham), _defendReserved(id, operator)];
        bytes memory longest = new bytes(availability.MAX_SEAL_BYTES());
        for (uint256 i; i < 3; ++i) {
            _playCommands(g[i]);
            ReplayDisputeState.Opening memory opening = _opening(g[i]);
            if (i == 0) opening.inputLength = availability.MAX_COMMAND_BYTES() + 1;
            else if (i == 1) opening.seal = bytes.concat(longest, "}");
            else opening.seal = longest;
            vm.prank(ext.gameAt(g[i]).defender);
            game.open(g[i], opening, _claimsAt(false, _topPoints(), false));
        }
        assertEq(uint8(ext.gameAt(g[0]).outcome), uint8(ReplayDisputeState.Outcome.ChallengerWon), "a long command");
        assertEq(uint8(ext.gameAt(g[1]).outcome), uint8(ReplayDisputeState.Outcome.ChallengerWon), "a long seal");
        assertEq(uint8(ext.gameAt(g[2]).stage), uint8(ReplayDisputeState.Stage.Steps), "the longest seal is taken");
        vm.prank(challenger);
        ext.request(g[2], ANY_BOND);
        ReplayDisputeState.Game memory asked = ext.gameAt(g[2]);
        assertTrue(asked.suspended, "and its command asked for");
        assertEq(availability.commandOf(asked.request).input.sealLength, availability.MAX_SEAL_BYTES());
    }

    function test_theStepDissectionTakesEightRoundsToTheFirstStepTheWorldsPartAt() public {
        _postDisputed(SEQ);
        uint256 g = _defend(_challengeReplay(SEQ), defender);
        _playCommands(g);
        assertEq(_playSteps(g), 8, "eight rounds of 16 over 2^32 micro-steps");
        ReplayDisputeState.Game memory state = ext.gameAt(g);
        assertEq(uint8(state.stage), uint8(ReplayDisputeState.Stage.Lists));
        assertEq(state.hi, FALSE_STEP);
        assertEq(state.lo, FALSE_STEP - 1);
        assertTrue(state.challengerHalted);
        assertFalse(state.atTop);
    }

    // ── Proofs ──

    /// @notice An honest defence proven at the last step wins: the challenge is lost and the defence is paid the
    /// challenger's bond less the escrow's inconclusive share, which is house capital.
    function test_aProofForTheDefenderEndsTheChallengeLost() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        uint256 g = _defend(id, defender);
        _playCommands(g);
        _playSteps(g);
        vm.prank(defender);
        game.list(g, bytes("[]"));
        _closeLists(g);
        StepStatement memory statement = _statement(g);
        statement.firstList = keccak256(bytes("[]"));
        uint256 session = _prove(g, statement);
        proofs.decide(session, abi.encode(statement));
        assertEq(uint8(ext.gameAt(g).outcome), uint8(ReplayDisputeState.Outcome.DefenderWon));
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Lost));
        assertEq(escrow.claimable(defender), REPLAY_BOND - _share(REPLAY_BOND));
        assertTrue(store.hasCheckpointAt(SEQ));
    }

    /// @notice A false checkpoint's defence loses at the proof; with every defence beaten the checkpoint is struck, the
    /// challenger's bond returns and the defence's bond is the challenger's.
    function test_aProofForTheChallengerStrikesTheCheckpoint() public {
        defenderLies = true;
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        uint256 g = _defend(id, defender);
        _playCommands(g);
        _playSteps(g);
        _closeLists(g);
        StepStatement memory statement = _statement(g);
        uint256 session = _prove(g, statement);
        vm.warp(block.timestamp + MOVE);
        proofs.decide(session, abi.encode(statement));
        assertEq(uint8(ext.gameAt(g).outcome), uint8(ReplayDisputeState.Outcome.ChallengerWon));
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Struck));
        assertFalse(store.hasCheckpointAt(SEQ));
        assertEq(escrow.claimable(challenger), REPLAY_BOND);
        assertEq(ext.claimable(challenger), REPLAY_BOND);
        ext.claim(challenger);
        assertEq(ext.claimable(challenger), 0);
    }

    function test_aStatementNamingAnythingElseOpensNoSession() public {
        _postDisputed(SEQ);
        uint256 g = _defend(_challengeReplay(SEQ), defender);
        _playCommands(g);
        _playSteps(g);
        _closeLists(g);
        programs.record(ext.challengeOf(g / 4).release, PROGRAM);
        StepStatement memory statement = _statement(g);
        statement.step += 1;
        vm.expectRevert(abi.encodeWithSelector(ReplayProofs.StatementMismatch.selector, g));
        proofs.openSession(g, abi.encode(statement));
        statement = _statement(g);
        statement.secondList = keccak256("a list no one posted");
        vm.expectRevert(abi.encodeWithSelector(ReplayProofs.StatementMismatch.selector, g));
        proofs.openSession(g, abi.encode(statement));
    }

    /// @notice Two sessions run at once; the first to decide does, and the second finds the game over.
    function test_theFirstSessionToDecideDecides() public {
        _postDisputed(SEQ);
        uint256 g = _defend(_challengeReplay(SEQ), defender);
        _playCommands(g);
        _playSteps(g);
        _closeLists(g);
        StepStatement memory statement = _statement(g);
        uint256 first = _prove(g, statement);
        uint256 second = _prove(g, statement);
        proofs.decide(second, abi.encode(statement));
        vm.expectRevert(
            abi.encodeWithSelector(ReplayDisputeState.WrongStage.selector, g, ReplayDisputeState.Stage.Over)
        );
        proofs.decide(first, abi.encode(statement));
    }

    function test_aSessionDecidesOnlyVerifiedAndWithinItsTime() public {
        _postDisputed(SEQ);
        uint256 g = _defend(_challengeReplay(SEQ), defender);
        _playCommands(g);
        _playSteps(g);
        _closeLists(g);
        programs.record(ext.challengeOf(g / 4).release, PROGRAM);
        StepStatement memory statement = _statement(g);
        uint256 session = proofs.openSession(g, abi.encode(statement));
        vm.expectRevert(abi.encodeWithSelector(ReplayProofs.NotVerified.selector, session));
        proofs.decide(session, abi.encode(statement));
        uint256 verifierSession = proofs.sessionOf(session).verifierSession;
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(PROVER_KEY, verifier.proofDigest(verifierSession));
        verifier.step(verifierSession, abi.encodePacked(r, s, v));
        vm.warp(block.timestamp + SESSION);
        vm.expectRevert(abi.encodeWithSelector(ReplayProofs.SessionExpired.selector, session, uint256(block.timestamp)));
        proofs.decide(session, abi.encode(statement));
    }

    /// @notice No proof by the deadlines: the game is inconclusive and the challenge with it, the checkpoint standing;
    /// the defence's and the challenger's inconclusive shares are house capital, and the rest of each bond returns.
    function test_noProofByTheDeadlinesIsInconclusive() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        uint256 g = _defend(id, defender);
        _playCommands(g);
        _playSteps(g);
        _closeLists(g);
        uint64 last = ext.gameAt(g).due + PROOF_WINDOW + SESSION;
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.MoveNotDue.selector, g, last));
        ext.timeout(g);
        vm.warp(last);
        // The USDC the tests minted straight to the vault is booked first.
        vault.bookSurplus();
        uint256 house = vault.totalDeposited();
        ext.timeout(g);
        uint256 share = REPLAY_BOND * FORFEIT_BPS / 10_000;
        assertEq(uint8(ext.gameAt(g).outcome), uint8(ReplayDisputeState.Outcome.Inconclusive));
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Inconclusive));
        assertEq(ext.claimable(defender), REPLAY_BOND - share);
        assertEq(escrow.claimable(challenger), REPLAY_BOND - share);
        assertEq(ext.claimable(challenger), 0);
        assertEq(escrow.claimable(defender), 0);
        assertEq(vault.totalDeposited(), house + 2 * share, "both shares booked as house capital");
        assertTrue(store.hasCheckpointAt(SEQ));
        assertEq(holds.holdsOf(address(game), SEQ), 0);
    }

    /// @notice A member that challenges its own checkpoint from a second address, defends it in its reserved slot and
    /// lets both go to the deadlines with no proof loses the challenger's inconclusive share to the vault; the reserved
    /// defence posted no bond and forfeits nothing, and nothing comes back to it as the named member or as a defence.
    function test_aSelfChallengeLeftInconclusiveCostsTheMemberTheChallengersShare() public {
        _postDisputed(SEQ);
        uint256 before = usdc.balanceOf(operator) + usdc.balanceOf(challenger);
        uint256 id = _challengeReplay(SEQ);
        uint256 g = _defendReserved(id, operator);
        assertEq(usdc.balanceOf(operator) + usdc.balanceOf(challenger), before - REPLAY_BOND, "no reserved bond");
        _playCommands(g);
        _playSteps(g);
        _closeLists(g);
        vm.warp(ext.gameAt(g).due + PROOF_WINDOW + SESSION);
        // The USDC the tests minted straight to the vault is booked first.
        vault.bookSurplus();
        uint256 house = vault.totalDeposited();
        ext.timeout(g);
        assertEq(uint8(ext.gameAt(g).outcome), uint8(ReplayDisputeState.Outcome.Inconclusive));
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Inconclusive), "nothing struck");
        assertEq(ext.claimable(operator), 0, "nothing to return or forfeit from the reserved side");
        escrow.claim(challenger);
        assertEq(before - (usdc.balanceOf(operator) + usdc.balanceOf(challenger)), _share(REPLAY_BOND), "the cost");
        assertEq(vault.totalDeposited(), house + _share(REPLAY_BOND), "the challenger's share is house capital");
        assertEq(escrow.claimable(operator), 0);
    }

    /// @notice A reserved defence that misses its move loses its game with no bond to pay: the challenger, winning every
    /// game, strikes the checkpoint and has its own bond back, as the strike's payout.
    function test_aReservedDefenceThatMissesItsMovePaysNoBond() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        uint256 g = _defendReserved(id, operator);
        vm.warp(block.timestamp + MOVE);
        ext.timeout(g);
        assertEq(uint8(ext.gameAt(g).outcome), uint8(ReplayDisputeState.Outcome.ChallengerWon));
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Struck));
        assertEq(ext.claimable(challenger), 0, "no defence bond");
        assertEq(escrow.claimable(challenger), REPLAY_BOND, "its own bond back");
    }

    /// @notice The reserved defence posts no bond, so one account holding no USDC answers any number of concurrent
    /// challenges of a checkpoint for gas alone: nine challenges of an honest checkpoint, the ninth with every open slot
    /// taken by defences that lose on purpose, each meet a reserved defence that wins, and nothing is struck.
    function test_concurrentChallengesOfAnHonestCheckpointEachMeetAReservedDefenceForGasAlone() public {
        _postDisputed(SEQ);
        address dry = makeAddr("relayer with no USDC");
        uint256[] memory ids = new uint256[](9);
        uint256[] memory reserved = new uint256[](9);
        for (uint256 i; i < 9; ++i) {
            ids[i] = _challengeReplay(SEQ);
        }
        for (uint256 i; i < 3; ++i) {
            _defend(ids[8], sham);
        }
        for (uint256 i; i < 9; ++i) {
            reserved[i] = _defendReserved(ids[i], dry);
            ReplayDisputeState.Claim[] memory claims = _claimsAt(false, ext.points(reserved[i]), true);
            vm.prank(dry);
            game.post(reserved[i], claims);
        }
        assertEq(usdc.balanceOf(dry), 0, "no bond taken");
        // The shams miss their first post, and the challenger cannot answer the reserved defences' honest claims.
        vm.warp(block.timestamp + MOVE);
        for (uint256 slot = 1; slot < 4; ++slot) {
            ext.timeout(game.gameOf(ids[8], slot));
        }
        for (uint256 i; i < 9; ++i) {
            ext.timeout(reserved[i]);
            assertEq(uint8(ext.challengeOf(ids[i]).status), uint8(ReplayDisputeState.Status.Lost));
        }
        assertTrue(store.hasCheckpointAt(SEQ), "nothing struck");
        assertEq(ext.claimable(dry), 0, "no bond of its own to return");
        assertEq(
            escrow.claimable(dry), 9 * (REPLAY_BOND - _share(REPLAY_BOND)), "each challenger's bond less the share"
        );
    }

    /// @notice A challenger that defends its own challenge from a second address and wins it, the challenger missing its
    /// answer, pays the escrow's inconclusive share of its bond to the vault; the loss doubles the replay bond, so the
    /// next round trip pays twice that.
    function test_aSelfDefenceRoundTripCostsTheInconclusiveShareDoublingWithTheMultiplier() public {
        _postDisputed(SEQ);
        // The USDC the tests minted straight to the vault is booked first.
        vault.bookSurplus();
        uint256 house = vault.totalDeposited();
        uint256 share = _share(REPLAY_BOND);
        assertGt(share, 0);
        assertEq(_selfDefence(), share, "the round trip's cost");
        assertEq(vault.totalDeposited(), house + share, "booked as house capital");
        assertEq(escrow.bondOf(BondEscrow.Kind.Replay), 2 * REPLAY_BOND, "the loss doubled the replay bond");
        assertEq(_selfDefence(), 2 * share, "the next round trip's cost");
        assertEq(vault.totalDeposited(), house + 3 * share);
    }

    /// @notice Once the vault's exit has started it books no surplus, so the game pays house capital to the vault's
    /// governance, which the exit pays the house's remainder to: a lost challenge's share after the exit started, and an
    /// inconclusive challenge's shares, the defence's and the challenger's, after the exit settled.
    function test_houseCapitalGoesToTheVaultsGovernanceOnceTheExitHasStarted() public {
        // The worlds part below the first checkpoint, whose challenges hold it, so the exit takes no checkpoint.
        falseFrom = 5;
        _postDisputed(SEQ);
        uint256 lost = _challengeReplay(9);
        uint256 won = _defend(lost, defender);
        ReplayDisputeState.Claim[] memory claims = _claimsAt(false, ext.points(won), true);
        vm.prank(defender);
        game.post(won, claims);
        uint256 inconclusive = _challengeReplay(9);
        uint256 g = _defend(inconclusive, sham);
        _playCommands(g);
        _playSteps(g);
        _closeLists(g);
        // Past both checkpoints' windows, the exit comes due from the later's posting.
        skip(CHALLENGE_WINDOW);
        vm.warp(store.exitDueAt(EXIT_PERIOD));
        vault.startExit(ExitVerifier.ExitTerms(0, 0, 0, 0, 0, 0, new uint64[](0)), new bytes32[](0));
        uint256 house = usdc.balanceOf(address(governance));
        uint256 held = usdc.balanceOf(address(vault));
        // The challenger missed its answer: the defence wins.
        ext.timeout(won);
        assertEq(uint8(ext.challengeOf(lost).status), uint8(ReplayDisputeState.Status.Lost));
        assertEq(usdc.balanceOf(address(governance)), house + _share(REPLAY_BOND), "the lost challenge's share");
        assertEq(escrow.claimable(defender), REPLAY_BOND - _share(REPLAY_BOND), "the rest to the defence");
        assertEq(usdc.balanceOf(address(vault)), held, "nothing to a vault that books no more");
        vm.warp(block.timestamp + CLAIM_WINDOW);
        vm.prank(address(governance));
        vault.releaseHouseRemainder(address(governance));
        assertTrue(vault.exitSettled());
        (house, held) = (usdc.balanceOf(address(governance)), usdc.balanceOf(address(vault)));
        // No proof by the deadlines: inconclusive.
        ext.timeout(g);
        assertEq(uint8(ext.challengeOf(inconclusive).status), uint8(ReplayDisputeState.Status.Inconclusive));
        assertEq(usdc.balanceOf(address(governance)), house + 2 * _share(REPLAY_BOND), "both inconclusive shares");
        assertEq(usdc.balanceOf(address(vault)), held, "nothing stranded in the settled vault");
    }

    /// @dev Challenges checkpoint `SEQ`, defends it from `sham`, lets the challenger miss its answer and returns what
    /// the round trip cost the two addresses once each has claimed everything.
    function _selfDefence() internal returns (uint256 cost) {
        uint256 before = usdc.balanceOf(challenger) + usdc.balanceOf(sham);
        uint256 id = _challengeReplay(SEQ);
        uint256 g = _defend(id, sham);
        ReplayDisputeState.Claim[] memory claims = _claimsAt(false, ext.points(g), true);
        vm.prank(sham);
        game.post(g, claims);
        vm.warp(block.timestamp + MOVE);
        ext.timeout(g);
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Lost));
        ext.claim(sham);
        escrow.claim(sham);
        cost = before - (usdc.balanceOf(challenger) + usdc.balanceOf(sham));
    }

    /// @dev The escrow's inconclusive share of `amount`, rounded up.
    function _share(uint256 amount) internal pure returns (uint256) {
        return (amount * FORFEIT_BPS + 9_999) / 10_000;
    }

    /// @notice A proof whose claim after the step is neither side's loses for both; a malformed command for the
    /// defender; a list over the weight for its side.
    function test_theProofsOtherVerdicts() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        uint256[3] memory g = [_defend(id, defender), _defend(id, sham), _defendReserved(id, operator)];
        for (uint256 i; i < 3; ++i) {
            _playCommands(g[i]);
            _playSteps(g[i]);
        }
        _closeLists(g[2]);
        StepStatement memory neither = _statement(g[0]);
        neither.postRoot = keccak256("neither");
        proofs.decide(_prove(g[0], neither), abi.encode(neither));
        assertEq(uint8(ext.gameAt(g[0]).outcome), uint8(ReplayDisputeState.Outcome.BothLost));
        StepStatement memory malformed = _statement(g[1]);
        (malformed.malformed, malformed.postRoot, malformed.postContinuation) = (true, 0, 0);
        proofs.decide(_prove(g[1], malformed), abi.encode(malformed));
        assertEq(uint8(ext.gameAt(g[1]).outcome), uint8(ReplayDisputeState.Outcome.ChallengerWon));
        StepStatement memory heavy = _statement(g[2]);
        heavy.secondWeight = WEIGHT + 1;
        proofs.decide(_prove(g[2], heavy), abi.encode(heavy));
        assertEq(uint8(ext.gameAt(g[2]).outcome), uint8(ReplayDisputeState.Outcome.DefenderWon));
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Lost));
        assertEq(escrow.claimable(operator), REPLAY_BOND - _share(REPLAY_BOND));
        assertEq(ext.claimable(challenger), REPLAY_BOND, "the malformed defence's bond");
        assertEq(
            usdc.balanceOf(address(vault)),
            1_000_000e6 + REPLAY_BOND + _share(REPLAY_BOND),
            "both claims false, and the lost challenge's share: house capital"
        );
    }

    /// @notice A list of more than `maxListWeight` entries is refused when posted. Its entries are the top-level
    /// elements of its JSON array: commas and brackets inside strings, escaped quotes included, and inside nested
    /// values count nothing, whitespace before the array counts nothing, and an empty array or no bytes list nothing.
    function test_aListOfMoreThanTheWeightIsRefused() public {
        _postDisputed(SEQ);
        uint256 g = _defend(_challengeReplay(SEQ), defender);
        _toLists(g);
        uint256 state = vm.snapshotState();
        bytes[5] memory accepted = [_list(WEIGHT, true), _list(WEIGHT, false), bytes("[]"), bytes(""), bytes(" [ ] ")];
        for (uint256 i; i < accepted.length; ++i) {
            vm.revertToState(state);
            vm.prank(defender);
            game.list(g, accepted[i]);
            assertTrue(ext.gameAt(g).defenderListed);
        }
        bytes[3] memory refused =
            [_list(WEIGHT + 1, true), _list(WEIGHT + 1, false), bytes.concat(" \n\t\r", _list(WEIGHT + 1, false))];
        for (uint256 i; i < refused.length; ++i) {
            vm.revertToState(state);
            vm.prank(challenger);
            vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.ListTooLong.selector, g, uint256(WEIGHT) + 1));
            game.list(g, refused[i]);
        }
    }

    // ── Publication of the disputed command ──

    function _toLists(uint256 g) internal {
        _playCommands(g);
        _playSteps(g);
    }

    /// @notice A request waits the game's clocks; a publication matching I pays its publisher's gas from the deposit and
    /// returns the rest, and the clocks resume from the publication with the time they had left.
    function test_aMatchingPublicationResumesTheClocksWithTheirTimeLeft() public {
        _postDisputed(SEQ);
        uint256 g = _defend(_challengeReplay(SEQ), defender);
        _toLists(g);
        uint64 due = ext.gameAt(g).due;
        vm.warp(due - 10 minutes);
        vm.prank(challenger);
        ext.request(g, ANY_BOND);
        ReplayDisputeState.Game memory state = ext.gameAt(g);
        assertTrue(state.suspended);
        assertEq(state.remaining, 10 minutes);
        assertEq(ext.claimable(challenger), 0);
        vm.prank(defender);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.Suspended.selector, g));
        game.list(g, "[]");
        vm.warp(block.timestamp + 1 hours);
        uint64 seq = state.commandSeq;
        bytes memory entry = CommandBuilder.entry(_command(seq), CommandBuilder.SEAL);
        vm.prank(publisher);
        availability.publishCommand(state.request, CommandBuilder.chunks(entry, 0, 1), "");
        Availability.Command memory published = availability.commandOf(state.request);
        vm.warp(block.timestamp + 5 minutes);
        ext.resume(g);
        state = ext.gameAt(g);
        assertFalse(state.suspended);
        assertEq(state.due, published.doneAt + 10 minutes);
        uint256 gas = published.calldataBytes * GAS_RATE;
        assertEq(ext.claimable(publisher), gas);
        assertEq(ext.claimable(challenger), BOND - gas);
    }

    /// @notice A side reads the availability bond, then the bond doubles before its request for the publication lands.
    /// The contract rejects the request, and the game is neither suspended nor marked as asked. A request that specifies
    /// the deposit in force suspends the game.
    function test_aRequestIsRejectedWhenTheDepositRoseAboveItsMaximum() public {
        _postDisputed(SEQ);
        uint256 g = _defend(_challengeReplay(SEQ), defender);
        _toLists(g);
        uint256 deposit = escrow.bondOf(BondEscrow.Kind.Availability);
        vm.mockCall(
            address(escrow), abi.encodeCall(BondEscrow.bondOf, (BondEscrow.Kind.Availability)), abi.encode(2 * deposit)
        );
        uint256 balance = usdc.balanceOf(challenger);
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.BondAboveMax.selector, 2 * deposit, deposit));
        ext.request(g, deposit);
        assertEq(usdc.balanceOf(challenger), balance, "the side keeps its USDC");
        assertFalse(ext.gameAt(g).requested, "not asked");
        assertFalse(ext.gameAt(g).suspended, "not suspended");
        vm.clearMockedCalls();
        vm.prank(challenger);
        ext.request(g, deposit);
        assertTrue(ext.gameAt(g).suspended);
        assertEq(usdc.balanceOf(challenger), balance - deposit);
    }

    function test_aPublicationContradictingILosesForTheDefender() public {
        _postDisputed(SEQ);
        uint256 g = _defend(_challengeReplay(SEQ), defender);
        _playCommands(g);
        // The defender names a stamp the log's command does not carry, so its I is another's.
        ReplayDisputeState.Opening memory opening = _opening(g);
        bytes memory other = CommandBuilder.sequenced(falseFrom - 1, TS + 1, 0);
        opening.inputRoot = CommandBuilder.root(other);
        vm.prank(defender);
        game.open(g, opening, _claimsAt(false, _topPoints(), false));
        vm.prank(challenger);
        ext.request(g, ANY_BOND);
        bytes memory entry = CommandBuilder.entry(_command(falseFrom - 1), CommandBuilder.SEAL);
        uint256 request = ext.gameAt(g).request;
        vm.prank(publisher);
        availability.publishCommand(request, CommandBuilder.chunks(entry, 0, 1), "");
        ext.resume(g);
        assertEq(uint8(ext.gameAt(g).outcome), uint8(ReplayDisputeState.Outcome.ChallengerWon));
        assertEq(ext.claimable(challenger), BOND + REPLAY_BOND, "the deposit back and the lost defence's bond");
    }

    /// @notice Unpublished by the deadline, the command loses the game for the defender, who posted the I it did not
    /// back, and the request strikes nothing; with that the challenger has won the only game, and the game's own
    /// settlement strikes the checkpoint.
    function test_anUnpublishedCommandLosesTheGameForTheDefender() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        uint256 g = _defend(id, defender);
        _toLists(g);
        vm.prank(challenger);
        ext.request(g, ANY_BOND);
        uint256 request = ext.gameAt(g).request;
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.PublicationPending.selector, g));
        ext.resume(g);
        vm.warp(block.timestamp + DEADLINE);
        ext.resume(g);
        assertEq(uint8(availability.challengeOf(request).status), uint8(Availability.Status.Closed), "closed");
        assertEq(uint8(ext.gameAt(g).outcome), uint8(ReplayDisputeState.Outcome.ChallengerWon));
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Struck));
        assertFalse(store.hasCheckpointAt(SEQ));
        assertEq(escrow.claimable(challenger), REPLAY_BOND);
        assertEq(ext.claimable(challenger), BOND + REPLAY_BOND, "the deposit back and the lost defence's bond");
        assertEq(ext.claimable(defender), 0);
    }

    /// @notice A defence that posts prefixes of its own, which no honest log holds, and a request against them that no
    /// one answers, or that a badly framed entry crafted to reach them answers, end only that defence's game: the honest
    /// checkpoint stands, and the reserved defence still has to be beaten.
    function test_aShamDefencesRequestEndsOnlyItsOwnGame() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        uint256 reserved = _defendReserved(id, operator);
        ReplayDisputeState.Claim[] memory honest = _claimsAt(false, ext.points(reserved), true);
        vm.prank(operator);
        game.post(reserved, honest);
        uint256 state = vm.snapshotState();
        for (uint256 answered; answered < 2; ++answered) {
            vm.revertToState(state);
            uint256 g = _defend(id, sham);
            _playShamCommands(g);
            bytes memory command = _shamCommand();
            ReplayDisputeState.Opening memory opening = ReplayDisputeState.Opening(
                CommandBuilder.root(command),
                uint64(command.length),
                TS,
                CommandBuilder.SEAL,
                RangeBuilder.identity(_shamEntry())
            );
            vm.prank(sham);
            game.open(g, opening, _claimsAt(false, _topPoints(), false));
            assertEq(ext.gameAt(g).commandSeq, falseFrom - 1);
            assertTrue(ext.gameAt(g).defenderPrefix != _prefix(falseFrom), "a prefix no honest log holds");
            vm.prank(challenger);
            ext.request(g, ANY_BOND);
            if (answered == 1) {
                vm.prank(challenger);
                availability.publishCommand(ext.gameAt(g).request, CommandBuilder.chunks(_shamEntry(), 0, 1), "");
                assertTrue(store.hasCheckpointAt(SEQ), "a request's publication strikes nothing");
            } else {
                vm.warp(block.timestamp + DEADLINE);
            }
            ext.resume(g);
            assertEq(uint8(ext.gameAt(g).outcome), uint8(ReplayDisputeState.Outcome.ChallengerWon), "its own game");
            ReplayDisputeState.Challenge memory c = ext.challengeOf(id);
            assertEq(uint8(c.status), uint8(ReplayDisputeState.Status.Open));
            assertEq(c.live, 1, "the reserved defence plays on");
            assertTrue(store.hasCheckpointAt(SEQ), "the honest checkpoint stands");
            assertEq(ext.claimable(challenger), BOND + REPLAY_BOND, "the deposit back and the sham defence's bond");
            // The challenger cannot answer the reserved defence's honest claims; the defence wins.
            uint64 due = ext.gameAt(reserved).due;
            if (block.timestamp < due) vm.warp(due);
            ext.timeout(reserved);
            assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Lost));
            assertTrue(store.hasCheckpointAt(SEQ));
            assertEq(
                escrow.claimable(operator), REPLAY_BOND - _share(REPLAY_BOND), "the challenger's bond less the share"
            );
        }
    }

    /// @notice A publication that matches I, resumed once another dispute has struck the checkpoint, pays no publisher:
    /// the challenge closes with every bond and the whole deposit returned.
    function test_aPublicationResumedAfterAnotherDisputesStrikeClosesTheChallenge() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        uint256 g = _defend(id, defender);
        _toLists(g);
        vm.prank(challenger);
        ext.request(g, ANY_BOND);
        ReplayDisputeState.Game memory state = ext.gameAt(g);
        bytes memory entry = CommandBuilder.entry(_command(state.commandSeq), CommandBuilder.SEAL);
        vm.prank(publisher);
        availability.publishCommand(state.request, CommandBuilder.chunks(entry, 0, 1), "");
        assertEq(uint8(availability.commandOf(state.request).verdict), uint8(Availability.Verdict.Matched));
        vm.prank(disputer);
        store.strike(1);
        ext.resume(g);
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Closed));
        assertEq(uint8(ext.gameAt(g).outcome), uint8(ReplayDisputeState.Outcome.Closed));
        assertEq(ext.claimable(publisher), 0, "no publisher paid");
        assertEq(ext.claimable(challenger), BOND, "the whole deposit");
        assertEq(ext.claimable(defender), REPLAY_BOND);
        assertEq(escrow.claimable(challenger), REPLAY_BOND);
    }

    function test_aSideAsksForThePublicationOnce() public {
        _postDisputed(SEQ);
        uint256 g = _defend(_challengeReplay(SEQ), defender);
        _toLists(g);
        vm.prank(challenger);
        ext.request(g, ANY_BOND);
        vm.prank(defender);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.AlreadyRequested.selector, g));
        ext.request(g, ANY_BOND);
    }

    // ── Another dispute's strike ──

    /// @notice However a game ends once another dispute has struck the checkpoint, it pays nothing out: the challenge
    /// closes with every bond returned, whether the defender missed its move, the challenger missed its own, proving ran
    /// out, a proof decided, or the defender's opening named a command over the cap.
    function test_aGameEndingAfterAnotherDisputesStrikeClosesTheChallenge() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        uint256 g = _defend(id, defender);
        uint256 state = vm.snapshotState();
        for (uint256 ending; ending < 5; ++ending) {
            vm.revertToState(state);
            if (ending == 0) {
                vm.warp(block.timestamp + MOVE);
                _strikeElsewhere();
                ext.timeout(g);
            } else if (ending == 1) {
                ReplayDisputeState.Claim[] memory claims = _claimsAt(false, ext.points(g), true);
                vm.prank(defender);
                game.post(g, claims);
                vm.warp(block.timestamp + MOVE);
                _strikeElsewhere();
                ext.timeout(g);
            } else if (ending == 2) {
                _toLists(g);
                vm.warp(ext.gameAt(g).due + PROOF_WINDOW + SESSION);
                _strikeElsewhere();
                ext.timeout(g);
            } else if (ending == 3) {
                _toLists(g);
                _closeLists(g);
                StepStatement memory statement = _statement(g);
                uint256 session = _prove(g, statement);
                _strikeElsewhere();
                proofs.decide(session, abi.encode(statement));
            } else {
                _playCommands(g);
                ReplayDisputeState.Opening memory opening = _opening(g);
                opening.inputLength = availability.MAX_COMMAND_BYTES() + 1;
                ReplayDisputeState.Claim[] memory claims = _claimsAt(false, _topPoints(), false);
                _strikeElsewhere();
                vm.prank(defender);
                game.open(g, opening, claims);
            }
            assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Closed), "closed");
            assertEq(uint8(ext.gameAt(g).outcome), uint8(ReplayDisputeState.Outcome.Closed));
            assertEq(ext.claimable(defender), REPLAY_BOND, "the defence's bond back");
            assertEq(ext.claimable(challenger), 0);
            assertEq(escrow.claimable(challenger), REPLAY_BOND, "the challenger's bond back");
            assertEq(escrow.claimable(defender), 0);
            assertEq(usdc.balanceOf(address(vault)), 1_000_000e6, "nothing to the house");
        }
    }

    function test_aChallengeWhoseCheckpointAnotherDisputeStruckCloses() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        uint256 g = _defend(id, defender);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.StillHeld.selector, id));
        ext.close(id);
        vm.prank(disputer);
        store.strike(1);
        ext.close(id);
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Closed));
        assertEq(uint8(ext.gameAt(g).outcome), uint8(ReplayDisputeState.Outcome.Closed));
        assertEq(escrow.claimable(challenger), REPLAY_BOND);
        assertEq(ext.claimable(defender), REPLAY_BOND);
    }

    /// @notice A challenge whose game waits on a publication closes once another dispute strikes its checkpoint, the
    /// deposit returned with the bonds.
    function test_aChallengeWaitingOnAPublicationClosesOnceAnotherDisputeStrikes() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        uint256 g = _defend(id, defender);
        _toLists(g);
        vm.prank(challenger);
        ext.request(g, ANY_BOND);
        _strikeElsewhere();
        ext.close(id);
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Closed));
        assertEq(ext.claimable(challenger), BOND, "the deposit back");
        assertEq(ext.claimable(defender), REPLAY_BOND);
        assertEq(escrow.claimable(challenger), REPLAY_BOND);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.NotRequested.selector, g));
        ext.resume(g);
    }

    /// @notice A checkpoint posted again at the challenged seq under the next signer epoch, in the same second and with
    /// the same root, is another checkpoint: the challenge of the struck one closes with its bonds returned, and holds
    /// nothing of the next epoch's.
    function test_aCheckpointPostedAgainUnderAnotherEpochIsAnother() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        uint256 g = _defend(id, defender);
        ReplayDisputeState.Challenge memory c = ext.challengeOf(id);
        vm.prank(disputer);
        store.strike(1);
        vm.prank(address(governance));
        vault.setSigner(vm.addr(NEXT_KEY), TEST_PQ_KEY);
        CheckpointStore.Checkpoint memory again = nextCheckpoint(vault, SEQ, c.root);
        again.prefix = c.prefix;
        store.postCheckpoint(again, signCheckpoint(address(vault), again, NEXT_KEY), "");
        CheckpointStore.Stored memory record = store.checkpointAt(SEQ);
        assertEq(record.epoch, 2);
        assertEq(record.postedAt, c.postedAt, "posted in the same second");
        assertEq(record.root, c.root, "with the same root");
        ext.close(id);
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Closed));
        assertEq(uint8(ext.gameAt(g).outcome), uint8(ReplayDisputeState.Outcome.Closed));
        assertEq(escrow.claimable(challenger), REPLAY_BOND);
        assertEq(ext.claimable(defender), REPLAY_BOND);
        assertTrue(store.hasCheckpointAt(SEQ), "the next epoch's checkpoint stands");
    }

    // ── Sessions ──

    /// @notice A checkpoint posted again at a struck one's seq shares no command request with it: the new posting's game
    /// asks for the same command afresh, and closing the struck posting's request leaves the new game waiting on its own,
    /// which the honest entry answers.
    function test_aCheckpointPostedAgainSharesNoCommandRequestWithTheStruckOne() public {
        _postDisputed(SEQ);
        uint256 first = _challengeReplay(SEQ);
        uint256 g1 = _defend(first, defender);
        _toLists(g1);
        vm.prank(challenger);
        ext.request(g1, ANY_BOND);
        uint256 old = ext.gameAt(g1).request;
        _postAgain();
        uint256 second = _challengeReplay(SEQ);
        uint256 g2 = _defend(second, defender);
        _toLists(g2);
        assertEq(ext.gameAt(g2).commandSeq, ext.gameAt(g1).commandSeq, "the same command");
        vm.prank(challenger);
        ext.request(g2, ANY_BOND);
        uint256 fresh = ext.gameAt(g2).request;
        assertTrue(fresh != old, "a request of its own");
        availability.close(old);
        assertEq(uint8(availability.challengeOf(old).status), uint8(Availability.Status.Closed));
        assertEq(uint8(availability.challengeOf(fresh).status), uint8(Availability.Status.Open));
        bytes memory entry = CommandBuilder.entry(_command(ext.gameAt(g2).commandSeq), CommandBuilder.SEAL);
        vm.prank(publisher);
        availability.publishCommand(fresh, CommandBuilder.chunks(entry, 0, 1), "");
        ext.resume(g2);
        ReplayDisputeState.Game memory state = ext.gameAt(g2);
        assertFalse(state.suspended);
        assertEq(uint8(state.stage), uint8(ReplayDisputeState.Stage.Lists), "the honest defence plays on");
        assertEq(uint8(ext.challengeOf(second).status), uint8(ReplayDisputeState.Status.Open));
    }

    /// @notice A key of neither pair authorizes a reserved defence, while the signer in force, which posted the
    /// checkpoint again at the seq under the next epoch, authorizes the challenge of the earlier posting's.
    function test_aReservedDefenceRefusesAKeyOfNeitherPairAndTakesTheSignerInForce() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        _postAgain();
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(0x9999, game.reservedDigest(id, operator));
        vm.prank(operator);
        vm.expectRevert(ReplayDisputeState.NotAuthorized.selector);
        game.defendReserved(id, abi.encodePacked(r, s, v), "");
        assertEq(_defendReservedWith(id, operator, NEXT_KEY), game.gameOf(id, 0), "the signer in force");
    }

    /// @notice The signer in force authorizes an ended epoch's reserved defence on both halves of its own pair: an ML-DSA
    /// half under the challenged epoch's key is refused.
    function test_anEndedEpochsReservedDefenceTakesTheSignerInForcesPqKey() public {
        _postDisputed(SEQ);
        bytes32 nextPq = keccak256("the promoted signer's ML-DSA-65 key");
        vm.startPrank(address(governance));
        vault.setPqVerifier(encodingPqVerifier());
        vault.setSigner(vm.addr(NEXT_KEY), nextPq);
        vm.stopPrank();
        uint256 id = _challengeReplay(SEQ);
        bytes32 digest = game.reservedDigest(id, operator);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(NEXT_KEY, digest);
        vm.prank(operator);
        vm.expectRevert(ReplayDisputeState.NotAuthorized.selector);
        game.defendReserved(id, abi.encodePacked(r, s, v), pqSign(TEST_PQ_KEY, digest));
        vm.prank(operator);
        uint256 reserved = game.defendReserved(id, abi.encodePacked(r, s, v), pqSign(nextPq, digest));
        assertEq(reserved, game.gameOf(id, 0), "the signer in force's pair");
    }

    /// @notice An epoch in force that kept the challenged epoch's address with another ML-DSA key authorizes the
    /// reserved defence under its own pair, though the old key may be gone; a half under neither key authorizes nothing.
    function test_anEpochThatKeptTheAddressWithAnotherPqKeyAuthorizesUnderItsOwnPair() public {
        _postDisputed(SEQ);
        bytes32 nextPq = keccak256("the same enclave's next ML-DSA-65 key");
        vm.startPrank(address(governance));
        vault.setPqVerifier(encodingPqVerifier());
        vault.setSigner(vm.addr(KEY), nextPq);
        vm.stopPrank();
        uint256 id = _challengeReplay(SEQ);
        bytes32 digest = game.reservedDigest(id, operator);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(KEY, digest);
        vm.prank(operator);
        vm.expectRevert(ReplayDisputeState.NotAuthorized.selector);
        game.defendReserved(id, abi.encodePacked(r, s, v), pqSign(keccak256("another key"), digest));
        vm.prank(operator);
        uint256 reserved = game.defendReserved(id, abi.encodePacked(r, s, v), pqSign(nextPq, digest));
        assertEq(reserved, game.gameOf(id, 0), "the pair in force");
    }

    /// @notice A promotion leaves the ended epoch's key with no one: the signer in force opens the reserved defence of
    /// an honest checkpoint of that epoch still in its window, though every open slot holds a sham that loses, and it
    /// wins, nothing struck.
    function test_aPromotionsSignerDefendsAnEndedEpochsHonestCheckpoint() public {
        _postDisputed(SEQ);
        _promote();
        uint256 id = _challengeReplay(SEQ);
        for (uint256 i; i < 3; ++i) {
            _defend(id, sham);
        }
        uint256 reserved = _defendReservedWith(id, operator, NEXT_KEY);
        ReplayDisputeState.Claim[] memory claims = _claimsAt(false, ext.points(reserved), true);
        vm.prank(operator);
        game.post(reserved, claims);
        vm.warp(block.timestamp + MOVE);
        for (uint256 slot = 1; slot < 4; ++slot) {
            ext.timeout(game.gameOf(id, slot));
        }
        ext.timeout(reserved);
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Lost));
        assertTrue(store.hasCheckpointAt(SEQ), "nothing struck");
        assertEq(vault.checkpointSigner(), vm.addr(NEXT_KEY), "the promoted signer stands");
    }

    /// @notice A false checkpoint of an ended epoch still falls: the signer in force's reserved defence plays the
    /// checkpoint's claims, loses at the proof, and the strike stands.
    function test_aFalseEndedEpochsCheckpointFallsThoughThePromotedSignerDefends() public {
        defenderLies = true;
        _postDisputed(SEQ);
        _promote();
        uint256 id = _challengeReplay(SEQ);
        uint256 g = _defendReservedWith(id, operator, NEXT_KEY);
        _playCommands(g);
        _playSteps(g);
        _closeLists(g);
        StepStatement memory statement = _statement(g);
        uint256 session = _prove(g, statement);
        vm.warp(block.timestamp + MOVE);
        proofs.decide(session, abi.encode(statement));
        assertEq(uint8(ext.gameAt(g).outcome), uint8(ReplayDisputeState.Outcome.ChallengerWon));
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Struck));
        assertFalse(store.hasCheckpointAt(SEQ));
    }

    /// @notice Only the checkpoint's epoch's signer or the one in force opens a reserved defence: a signer of an epoch
    /// between them is refused.
    function test_aSignerOfAnEpochBetweenTheCheckpointsAndTheOneInForceOpensNothing() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        _promote();
        vm.prank(address(governance));
        vault.setSigner(vm.addr(0x7777), TEST_PQ_KEY);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(NEXT_KEY, game.reservedDigest(id, operator));
        vm.prank(operator);
        vm.expectRevert(ReplayDisputeState.NotAuthorized.selector);
        game.defendReserved(id, abi.encodePacked(r, s, v), "");
        assertEq(_defendReservedWith(id, operator, 0x7777), game.gameOf(id, 0), "the signer in force");
    }

    /// @notice A seq posted again while the registry refuses the release read with a reason has no release, not the
    /// struck checkpoint's.
    function test_aSeqPostedAgainWithItsReleaseReadRefusedHasNoRelease() public {
        _postDisputed(SEQ);
        assertEq(store.postedRelease(SEQ), postingRelease);
        RefusingRegistry registry = new RefusingRegistry();
        registry.refuse(true);
        _strikeElsewhere();
        vm.startPrank(address(governance));
        vault.setSigner(vm.addr(NEXT_KEY), TEST_PQ_KEY);
        vault.setRegistry(address(registry));
        vm.stopPrank();
        CheckpointStore.Checkpoint memory again = nextCheckpoint(vault, SEQ, keccak256("root again"));
        store.postCheckpoint(again, signCheckpoint(address(vault), again, NEXT_KEY), "");
        assertEq(store.checkpointAt(SEQ).epoch, 2);
        assertEq(store.postedRelease(SEQ), bytes32(0), "not the struck checkpoint's release");
    }

    /// @notice A checkpoint is judged under the guest program of the release that was the vault's current one when it
    /// was posted: not the release its turn assignment names, nor the one the vault names when it is challenged.
    function test_aCheckpointIsJudgedUnderTheReleaseCurrentAtItsPosting() public {
        _postDisputed(SEQ);
        bytes32 named = store.checkpointAt(SEQ).release;
        vm.prank(address(governance));
        vault.setCurrentRelease(_launchDigest(2), keccak256("config"));
        bytes32 later = vault.currentRelease();
        assertTrue(named != postingRelease && later != postingRelease && named != later, "three releases");
        uint256 id = _challengeReplay(SEQ);
        assertEq(store.postedRelease(SEQ), postingRelease);
        assertEq(ext.challengeOf(id).release, postingRelease);
        uint256 g = _defend(id, defender);
        _toLists(g);
        _closeLists(g);
        programs.record(postingRelease, PROGRAM);
        programs.record(named, keccak256("the assignment's program"));
        programs.record(later, keccak256("the later program"));
        StepStatement memory statement = _statement(g);
        bytes32[2] memory others = [named, later];
        for (uint256 i; i < others.length; ++i) {
            statement.release = others[i];
            vm.expectRevert(abi.encodeWithSelector(ReplayProofs.StatementMismatch.selector, g));
            proofs.openSession(g, abi.encode(statement));
        }
        statement.release = postingRelease;
        uint256 session = proofs.openSession(g, abi.encode(statement));
        (, bytes32 program,,,) = verifier.sessions(proofs.sessionOf(session).verifierSession);
        assertEq(program, PROGRAM, "the posting-time release's program");
    }

    /// @notice A registry that refuses the release read with a reason stops no checkpoint, which then has no release; one
    /// that fails with no reason, as a read starved of gas does, refuses the posting, so no relayer drops the release.
    function test_aRefusedReleaseReadStopsNoCheckpointAndAStarvedOneRefusesThePosting() public {
        RefusingRegistry registry = new RefusingRegistry();
        vm.prank(address(governance));
        vault.setRegistry(address(registry));
        ReplayDisputeState.Claim memory claim = _commandClaim(false, 10);
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, 9, claim.root);
        c.prefix = claim.second;
        bytes memory signature = signCheckpoint(address(vault), c, KEY);
        registry.refuse(false);
        vm.expectRevert(CheckpointStore.ReleaseUnread.selector);
        store.postCheckpoint(c, signature, "");
        registry.refuse(true);
        store.postCheckpoint(c, signature, "");
        assertTrue(store.hasCheckpointAt(9), "posted");
        assertEq(store.postedRelease(9), bytes32(0), "with no release");
    }

    /// @notice Each game's sessions are listed by the statement they bind, oldest first, so sessions opened for another
    /// game never push a prover's own out of reach.
    function test_eachGamesSessionsAreListedByStatementOldestFirst() public {
        _postDisputed(SEQ);
        uint256 id = _challengeReplay(SEQ);
        (uint256 a, uint256 b) = (_defend(id, defender), _defend(id, sham));
        _toLists(a);
        _toLists(b);
        _closeLists(b);
        programs.record(ext.challengeOf(id).release, PROGRAM);
        (bytes memory forA, bytes memory forB) = (abi.encode(_statement(a)), abi.encode(_statement(b)));
        (bytes32 boundA, bytes32 boundB) = (keccak256(forA), keccak256(forB));
        uint256 first = proofs.openSession(a, forA);
        for (uint256 i; i < 40; ++i) {
            proofs.openSession(b, forB);
        }
        uint256 last = proofs.openSession(a, forA);
        assertEq(proofs.sessionCountOf(a, boundA), 2);
        assertEq(proofs.sessionAt(a, boundA, 0), first);
        assertEq(proofs.sessionAt(a, boundA, 1), last);
        assertEq(proofs.sessionCountOf(b, boundB), 40);
        for (uint256 i; i < 40; ++i) {
            uint256 session = proofs.sessionAt(b, boundB, i);
            assertEq(session, first + 1 + i, "oldest first");
            assertEq(proofs.sessionOf(session).game, b);
        }
        assertEq(proofs.sessionCountOf(game.gameOf(id, 3), boundA), 0);
        vm.expectRevert(stdError.indexOOBError);
        proofs.sessionAt(a, boundA, 2);
    }

    /// @notice Sessions of another statement of the same game, whose claim after the step anyone may name, never stand in
    /// a statement's list: the prover reads its own statement's session first, and it decides.
    function test_sessionsOfAnotherStatementStandApart() public {
        _postDisputed(SEQ);
        uint256 g = _defend(_challengeReplay(SEQ), defender);
        _toLists(g);
        _closeLists(g);
        programs.record(ext.challengeOf(g / 4).release, PROGRAM);
        StepStatement memory honest = _statement(g);
        StepStatement memory other = _statement(g);
        other.postRoot = keccak256("a claim no side makes");
        (bytes32 bound, bytes32 otherBound) = (keccak256(abi.encode(honest)), keccak256(abi.encode(other)));
        vm.expectEmit(true, true, true, false, address(proofs));
        emit ReplayProofs.SessionOpened(1, g, otherBound, verifier, 0);
        proofs.openSession(g, abi.encode(other));
        for (uint256 i; i < 49; ++i) {
            proofs.openSession(g, abi.encode(other));
        }
        uint256 mine = _prove(g, honest);
        assertEq(proofs.sessionCountOf(g, bound), 1);
        assertEq(proofs.sessionAt(g, bound, 0), mine);
        assertEq(proofs.sessionCountOf(g, otherBound), 50);
        for (uint256 i; i < 50; ++i) {
            assertEq(proofs.sessionOf(proofs.sessionAt(g, otherBound, i)).statement, otherBound);
        }
        proofs.decide(proofs.sessionAt(g, bound, 0), abi.encode(honest));
        assertEq(uint8(ext.gameAt(g).outcome), uint8(ReplayDisputeState.Outcome.DefenderWon));
    }

    // ── Governance and the extension ──

    function test_onlyTheTimelockRaisesTheHorizonAndNamesTheVerifier() public {
        vm.expectRevert(ReplayDisputeState.NotGovernance.selector);
        ext.raiseHorizon(9);
        vm.expectRevert(ReplayProofs.NotGovernance.selector);
        proofs.setVerifier(verifier);
        _govern(address(game), abi.encodeCall(ReplayDisputeExtension.raiseHorizon, (9)));
        assertEq(game.horizonLevels(), 9);
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.InvalidHorizon.selector, uint8(9)));
        vm.prank(address(governance));
        ext.raiseHorizon(9);
    }

    function test_theExtensionRefusesACallNotDelegated() public {
        ReplayDisputeExtension direct = game.extension();
        vm.expectRevert(ReplayDisputeState.NotDelegated.selector);
        direct.settle(1);
    }

    /// @notice The game, its two extensions and the two contracts it deploys each fit EIP-170's runtime limit, which
    /// Arbitrum enforces. Forge's test EVM sets no limit on code size, so among the contract tests only this one
    /// catches a contract past EIP-170's limit.
    function test_theGameAndEveryContractItRunsFitEip170() public view {
        ReplayDisputeExtension extension = game.extension();
        address[5] memory contracts = [
            address(game),
            address(extension),
            address(extension.takeOverExtension()),
            address(game.init()),
            address(game.proofs())
        ];
        string[5] memory names = ["the game", "the extension", "the take-over extension", "INIT's hasher", "the proofs"];
        for (uint256 i; i < contracts.length; ++i) {
            assertLe(contracts[i].code.length, MAX_RUNTIME, names[i]);
        }
    }

    function test_theGameTakesOnlyAnExtensionOfItsOwnTerms() public {
        uint64[3] memory times = [MOVE, PROOF_WINDOW, SESSION];
        ReplayDisputeTakeOver takeOverExtension =
            new ReplayDisputeTakeOver(vault, escrow, availability, GENESIS, times, WEIGHT + 1);
        ReplayDisputeExtension other =
            new ReplayDisputeExtension(vault, escrow, availability, takeOverExtension, GENESIS, times, WEIGHT + 1);
        vm.expectRevert(ReplayDisputeState.WrongExtension.selector);
        new ReplayDispute(vault, escrow, availability, other, GENESIS, times, WEIGHT, LEVELS);
    }

    // ── Helpers ──

    /// @dev A list of `count` entries as the guest reads one, accounts and keys in turn; with `awkward`, each key's
    /// strings hold commas, brackets, braces, an escaped quote and an escaped backslash.
    function _list(uint256 count, bool awkward) internal pure returns (bytes memory list_) {
        bytes memory key = awkward
            ? bytes.concat('{"Key":{"collection":"orders,[x]}","key":"', hex"5c22", ",[{", hex"5c5c", '"}}')
            : bytes('{"Key":{"collection":"orders","key":"0x01"}}');
        list_ = "[";
        for (uint256 i; i < count; ++i) {
            bytes memory entry = i % 2 == 0
                ? bytes.concat('{"Account":"', bytes(vm.toString(address(uint160(i + 1)))), '"}')
                : bytes.concat(key, awkward ? bytes(" ") : bytes(""));
            list_ = bytes.concat(list_, i == 0 ? bytes("") : bytes(awkward ? ", " : ","), entry);
        }
        list_ = bytes.concat(list_, "]");
    }

    /// @dev Strikes the vault's first signer epoch and posts the checkpoint at `SEQ` again under the next, signed by
    /// `NEXT_KEY` with the struck one's root and prefix.
    function _postAgain() internal {
        CheckpointStore.Stored memory struck = store.checkpointAt(SEQ);
        _strikeElsewhere();
        vm.prank(address(governance));
        vault.setSigner(vm.addr(NEXT_KEY), TEST_PQ_KEY);
        CheckpointStore.Checkpoint memory again = nextCheckpoint(vault, SEQ, struck.root);
        again.prefix = struck.prefix;
        store.postCheckpoint(again, signCheckpoint(address(vault), again, NEXT_KEY), "");
        assertEq(store.checkpointAt(SEQ).epoch, 2);
    }

    /// @dev Strikes the vault's first signer epoch as another dispute contract does.
    function _strikeElsewhere() internal {
        vm.prank(disputer);
        store.strike(1);
    }

    /// @dev The command a sham defence says is at `falseFrom - 1`, badly framed: it opens as the next seq's.
    function _shamCommand() internal view returns (bytes memory) {
        return CommandBuilder.sequenced(falseFrom, TS, 0);
    }

    function _shamEntry() internal view returns (bytes memory) {
        return CommandBuilder.entry(_shamCommand(), CommandBuilder.SEAL);
    }

    /// @dev A sham defence's claim after `position` commands: the honest one before `falseFrom`, then roots of its own,
    /// the prefix after `falseFrom` the honest one before it extended by the sham entry's identity, which no honest log
    /// holds.
    function _shamClaim(uint64 position) internal returns (ReplayDisputeState.Claim memory) {
        if (position < falseFrom) return _commandClaim(false, position);
        bytes32 prefix = position == falseFrom
            ? RangeBuilder.extend(_prefix(falseFrom - 1), RangeBuilder.identity(_shamEntry()))
            : keccak256(abi.encode("sham prefix", position));
        return ReplayDisputeState.Claim(keccak256(abi.encode("sham root", position)), prefix);
    }

    /// @dev Plays `g`'s command dissection with its defender telling the sham claims and the challenger agreeing with
    /// them before `falseFrom` and parting from them after, so the game narrows to the command at `falseFrom - 1`.
    function _playShamCommands(uint256 g) internal {
        while (ext.gameAt(g).stage == ReplayDisputeState.Stage.Commands) {
            uint64[] memory points = ext.points(g);
            ReplayDisputeState.Claim[] memory theirs = new ReplayDisputeState.Claim[](points.length);
            ReplayDisputeState.Claim[] memory mine = new ReplayDisputeState.Claim[](points.length);
            for (uint256 i; i < points.length; ++i) {
                theirs[i] = _shamClaim(points[i]);
                mine[i] = points[i] < falseFrom
                    ? theirs[i]
                    : ReplayDisputeState.Claim(keccak256(abi.encode("mine", points[i])), bytes32(uint256(points[i])));
            }
            vm.prank(ext.gameAt(g).defender);
            game.post(g, theirs);
            vm.prank(challenger);
            game.answer(g, theirs, mine, 0);
        }
    }

    /// @dev Opens challenge `id`'s reserved defence as `who`, authorized by the checkpoint's signer.
    function _defendReserved(uint256 id, address who) internal returns (uint256 g) {
        g = _defendReservedWith(id, who, KEY);
    }

    /// @dev Opens challenge `id`'s reserved defence as `who`, authorized by the signer whose private key is `key`.
    function _defendReservedWith(uint256 id, address who, uint256 key) internal returns (uint256 g) {
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(key, game.reservedDigest(id, who));
        vm.prank(who);
        g = game.defendReserved(id, abi.encodePacked(r, s, v), "");
    }

    /// @dev Moves the vault to a second signer epoch, `NEXT_KEY`'s, as a promotion past the first's key does.
    function _promote() internal {
        vm.prank(address(governance));
        vault.setSigner(vm.addr(NEXT_KEY), TEST_PQ_KEY);
    }
}

/// A registry whose rotation read reverts, with a reason or with none.
contract RefusingRegistry {
    bool internal withReason;

    function refuse(bool withReason_) external {
        withReason = withReason_;
    }

    function rotationState() external view returns (bool, bytes32, uint64, uint64) {
        if (withReason) revert("refused");
        assembly {
            revert(0, 0)
        }
    }
}
