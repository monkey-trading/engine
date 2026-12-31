// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Availability} from "../../src/Availability.sol";
import {BondEscrow} from "../../src/BondEscrow.sol";
import {CheckpointHolds} from "../../src/CheckpointHolds.sol";
import {CheckpointStore} from "../../src/CheckpointStore.sol";
import {StepStatement} from "../../src/IStepVerifier.sol";
import {ReplayDispute} from "../../src/ReplayDispute.sol";
import {ReplayDisputeExtension} from "../../src/ReplayDisputeExtension.sol";
import {ReplayDisputeState} from "../../src/ReplayDisputeState.sol";
import {ReplayDisputeTakeOver} from "../../src/ReplayDisputeTakeOver.sol";
import {ReplayProofs} from "../../src/ReplayProofs.sol";
import {Vault} from "../../src/Vault.sol";
import {MockUSDC} from "../mocks/MockUSDC.sol";
import {TEST_PQ_KEY, acceptingPqVerifier} from "../mocks/MockPqVerifier.sol";
import {ReleaseProgramsStandIn} from "../mocks/ReleaseProgramsStandIn.sol";
import {StepVerifierStandIn} from "../mocks/StepVerifierStandIn.sol";
import {AvailabilityTest} from "./AvailabilityTest.sol";
import {
    CHALLENGE_WINDOW,
    MAX_INTERVAL,
    STAMP_TOLERANCE,
    YOUNG_CAP_BPS,
    YOUNG_FOR,
    nextCheckpoint,
    signCheckpoint
} from "./CheckpointSigning.sol";
import {CommandBuilder} from "./CommandBuilder.sol";
import {RangeBuilder} from "./RangeBuilder.sol";
import {Vaults} from "./Vaults.sol";
import {BOND_BURN_BPS} from "./BondBurnTerms.sol";

/// @notice A vault naming its holds, Availability, a dispute contract the tests act as and the replay dispute game at
/// the interim values, a stand-in verifier and program record, and a log whose commands' prefixes chain from genesis.
/// Two worlds of claims play: the honest one, and a false one that parts from it at a command and, inside that
/// command, at a micro-step; each test says which side tells which.
abstract contract ReplayDisputeTest is AvailabilityTest {
    uint64 internal constant MOVE = 30 minutes;
    uint64 internal constant PROOF_WINDOW = 6 hours;
    uint64 internal constant SESSION = 1 hours;
    uint64 internal constant WEIGHT = 150;
    uint8 internal constant LEVELS = 8;
    uint64 internal constant HORIZON = uint64(1) << 32;
    uint256 internal constant REPLAY_BOND = 25_000e6;
    /// @dev A maximum bond that every bond and deposit meets, for the calls of tests that check something else.
    uint256 internal constant ANY_BOND = type(uint256).max;
    uint256 internal constant FORFEIT_BPS = 2_000;
    uint256 internal constant PROVER_KEY = 0xabcd;
    uint64 internal constant TS = 1_800_000_000_000;
    /// The state root of an empty engine (`crates/core/tests/fixtures/replay_init.json`).
    bytes32 internal constant GENESIS = 0x3015cc2d99d74b48829b4113878a737afc27da09f8f68c134672bd184b3ae31a;
    bytes32 internal constant PROGRAM = keccak256("guest program");

    ReplayDispute internal game;
    ReplayDisputeExtension internal ext;
    /// @dev The game, called as its take-over extension.
    ReplayDisputeTakeOver internal taker;
    ReplayProofs internal proofs;
    StepVerifierStandIn internal verifier;
    ReleaseProgramsStandIn internal programs;

    address internal defender = makeAddr("defender");
    address internal operator = makeAddr("operator");
    address internal sham = makeAddr("sham defender");

    /// @dev The honest command prefix at each command position, the state after that many commands.
    bytes32[] internal truePrefix;
    /// @dev The step inside the disputed command from which the false world's claims part from the honest ones.
    uint64 internal constant FALSE_STEP = 0x12345678;
    /// @dev The position from which the false world's state roots part from the honest ones.
    uint64 internal falseFrom;
    /// @dev Whether the defender tells the false world, or the challenger does.
    bool internal defenderLies;
    /// @dev The release the vault names as current from setUp on, under which the tests post their checkpoints.
    bytes32 internal postingRelease;

    function setUp() public virtual override {
        vm.warp(1_800_000_000);
        governance = _deployGovernance();
        usdc = new MockUSDC();
        uint256 nonce = vm.getNonce(address(this));
        address[] memory disputes = new address[](3);
        disputes[0] = vm.computeCreateAddress(address(this), nonce + 3);
        disputes[1] = disputer;
        disputes[2] = vm.computeCreateAddress(address(this), nonce + 7);
        vault = _vaultNaming(disputes, CheckpointHolds(vm.computeCreateAddress(address(this), nonce + 1)));
        holds = new CheckpointHolds(vault);
        escrow = new BondEscrow(usdc, address(vault), BOND, 25_000e6, REPLAY_BOND, FORFEIT_BPS, 8, 30 days);
        availability = new Availability(vault, escrow, DEADLINE, GAS_RATE, BOND_BURN_BPS);
        programs = new ReleaseProgramsStandIn();
        uint64[3] memory times = [MOVE, PROOF_WINDOW, SESSION];
        taker = new ReplayDisputeTakeOver(vault, escrow, availability, GENESIS, times, WEIGHT);
        ext = new ReplayDisputeExtension(vault, escrow, availability, taker, GENESIS, times, WEIGHT);
        game = new ReplayDispute(vault, escrow, availability, ext, GENESIS, times, WEIGHT, LEVELS);
        require(address(game) == disputes[2], "the game is named");
        (ext, taker) = (ReplayDisputeExtension(address(game)), ReplayDisputeTakeOver(address(game)));
        proofs = game.proofs();
        verifier = new StepVerifierStandIn(vm.addr(PROVER_KEY), 1);
        _govern(address(proofs), abi.encodeCall(ReplayProofs.setVerifier, (verifier)));
        _govern(address(proofs), abi.encodeCall(ReplayProofs.setPrograms, (programs)));
        store = vault.checkpointStore();
        usdc.mint(address(vault), 1_000_000e6);
        for (uint256 i; i < 4; ++i) {
            address account = [challenger, defender, operator, sham][i];
            usdc.mint(account, 100 * REPLAY_BOND);
            vm.prank(account);
            usdc.approve(address(game), type(uint256).max);
        }
        truePrefix.push(0);
        falseFrom = 157;
        vm.prank(address(governance));
        vault.setCurrentRelease(_launchDigest(1), keccak256("config"));
        postingRelease = vault.currentRelease();
    }

    /// @dev A 48-byte launch measurement, the `n`th the tests name.
    function _launchDigest(uint256 n) internal pure returns (bytes memory) {
        return abi.encodePacked(keccak256(abi.encode("launch", n)), bytes16(keccak256(abi.encode("launch tail", n))));
    }

    /// @dev A vault whose store names `holds_` and the dispute contracts `disputes`, under production's interval cap.
    function _vaultNaming(address[] memory disputes, CheckpointHolds holds_) internal returns (Vault) {
        CheckpointStore.Terms memory terms =
            CheckpointStore.Terms(STAMP_TOLERANCE, CHALLENGE_WINDOW, YOUNG_CAP_BPS, YOUNG_FOR, holds_, MAX_INTERVAL);
        return Vaults.deploy(
            usdc,
            vm.addr(KEY),
            TEST_PQ_KEY,
            acceptingPqVerifier(),
            governance,
            multisig,
            EXIT_PERIOD,
            CLAIM_WINDOW,
            STALE_AFTER,
            terms,
            disputes
        );
    }

    // ── The worlds ──

    /// @dev The command at `seq` as the honest log holds it.
    function _command(uint64 seq) internal pure returns (bytes memory) {
        return CommandBuilder.sequenced(seq, TS, 0);
    }

    /// @dev HALT's digest of the command at `seq`: its entry's identity.
    function _digest(uint64 seq) internal pure returns (bytes32) {
        return RangeBuilder.identity(CommandBuilder.entry(_command(seq), CommandBuilder.SEAL));
    }

    /// @dev The honest command prefix after `position` commands.
    function _prefix(uint64 position) internal returns (bytes32) {
        while (truePrefix.length <= position) {
            uint64 next = uint64(truePrefix.length);
            truePrefix.push(RangeBuilder.extend(truePrefix[next - 1], _digest(next - 1)));
        }
        return truePrefix[position];
    }

    /// @dev The claim after `position` commands, in the false world when `lying`.
    function _commandClaim(bool lying, uint64 position) internal returns (ReplayDisputeState.Claim memory) {
        bytes32 root = lying && position >= falseFrom
            ? keccak256(abi.encode("false root", position))
            : keccak256(abi.encode("root", position));
        if (position == 0) root = GENESIS;
        return ReplayDisputeState.Claim(root, _prefix(position));
    }

    /// @dev The claim after `step` micro-steps of the disputed command, in the false world when `lying`.
    function _stepClaim(bool lying, uint64 step) internal pure returns (ReplayDisputeState.Claim memory) {
        string memory world = lying && step >= FALSE_STEP ? "false" : "true";
        return ReplayDisputeState.Claim(
            keccak256(abi.encode(world, "step root", step)), keccak256(abi.encode(world, "step continuation", step))
        );
    }

    /// @dev Posts the checkpoint at `seq` over the vault's latest, its root and prefix the claim after it.
    function _postClaim(uint64 seq, ReplayDisputeState.Claim memory claim) internal {
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, seq, claim.root);
        c.prefix = claim.second;
        store.postCheckpoint(c, signCheckpoint(address(vault), c, KEY), "");
    }

    /// @dev Posts the honest parent at seq 9 and the checkpoint at `seq`, with the defender's world's claim.
    function _postDisputed(uint64 seq) internal {
        _postClaim(9, _commandClaim(false, 10));
        vm.warp(block.timestamp + 1);
        _postClaim(seq, _commandClaim(defenderLies, seq + 1));
    }

    // ── Playing ──

    /// @dev Opens a challenge of checkpoint `seq` with the challenger's world's claim, naming the posting the store holds.
    /// The challenge's maximum bond is the current replay bond, in the same way as a challenger that has just read it.
    function _challengeReplay(uint64 seq) internal returns (uint256 id) {
        ReplayDisputeState.Claim memory claim = _commandClaim(!defenderLies, seq + 1);
        CheckpointStore.Stored memory record = store.checkpointAt(seq);
        uint256 bond = escrow.bondOf(BondEscrow.Kind.Replay);
        vm.prank(challenger);
        id = game.challenge(seq, record.epoch, record.postedAt, claim, bond);
    }

    /// @dev Opens an open defence of challenge `id` as `who`, naming the posting the challenge holds. The defence's
    /// maximum bond is the current replay bond.
    function _defend(uint256 id, address who) internal returns (uint256 g) {
        ReplayDisputeState.Challenge memory c = ext.challengeOf(id);
        uint256 bond = escrow.bondOf(BondEscrow.Kind.Replay);
        vm.prank(who);
        g = game.defend(id, c.seq, c.epoch, c.postedAt, bond);
    }

    /// @dev The claims at `points`, in the false world when `lying`, commands' when `commands` and steps' otherwise.
    function _claimsAt(bool lying, uint64[] memory points, bool commands)
        internal
        returns (ReplayDisputeState.Claim[] memory claims)
    {
        claims = new ReplayDisputeState.Claim[](points.length);
        for (uint256 i; i < points.length; ++i) {
            claims[i] = commands ? _commandClaim(lying, points[i]) : _stepClaim(lying, points[i]);
        }
    }

    /// @dev Plays `g`'s command dissection to its end, each side telling its world.
    function _playCommands(uint256 g) internal {
        for (uint256 rounds; ext.gameAt(g).stage == ReplayDisputeState.Stage.Commands; ++rounds) {
            assertLt(rounds, 64, "the dissection narrows");
            uint64[] memory points = ext.points(g);
            ReplayDisputeState.Claim[] memory theirs = _claimsAt(defenderLies, points, true);
            vm.prank(ext.gameAt(g).defender);
            game.post(g, theirs);
            ReplayDisputeState.Claim[] memory mine = _claimsAt(!defenderLies, points, true);
            vm.prank(challenger);
            game.answer(g, theirs, mine, 0);
        }
    }

    /// @dev The interior points of the first round inside a command.
    function _topPoints() internal pure returns (uint64[] memory points) {
        points = new uint64[](15);
        for (uint256 i = 1; i < 16; ++i) {
            points[i - 1] = uint64((uint256(HORIZON) * i) / 16);
        }
    }

    /// @dev The defender's opening of `g`'s command: the honest I, stamp and seal, and its HALT digest.
    function _opening(uint256 g) internal view returns (ReplayDisputeState.Opening memory) {
        uint64 seq = ext.gameAt(g).hi - 1;
        bytes memory command = _command(seq);
        return ReplayDisputeState.Opening(
            CommandBuilder.root(command), uint64(command.length), TS, CommandBuilder.SEAL, _digest(seq)
        );
    }

    /// @dev Opens `g`'s command and plays its micro-step dissection to the lists: the rounds it took, each a posted
    /// move and its answer, failing past 32, as many as halving 2^32 micro-steps takes.
    function _playSteps(uint256 g) internal returns (uint256 rounds) {
        ReplayDisputeState.Opening memory opening = _opening(g);
        ReplayDisputeState.Claim[] memory first = _claimsAt(defenderLies, _topPoints(), false);
        vm.prank(ext.gameAt(g).defender);
        game.open(g, opening, first);
        _answerSteps(g, _topPoints());
        for (rounds = 1; ext.gameAt(g).stage == ReplayDisputeState.Stage.Steps; ++rounds) {
            assertLt(rounds, 32, "the dissection narrows");
            uint64[] memory points = ext.points(g);
            ReplayDisputeState.Claim[] memory theirs = _claimsAt(defenderLies, points, false);
            vm.prank(ext.gameAt(g).defender);
            game.post(g, theirs);
            _answerSteps(g, points);
        }
    }

    function _answerSteps(uint256 g, uint64[] memory points) internal {
        bytes32 halt = _digest(ext.gameAt(g).commandSeq);
        ReplayDisputeState.Claim[] memory theirs = _claimsAt(defenderLies, points, false);
        ReplayDisputeState.Claim[] memory mine = _claimsAt(!defenderLies, points, false);
        vm.prank(challenger);
        game.answer(g, theirs, mine, halt);
    }

    /// @dev The statement a proof of `g`'s last step makes, its claim after the step the honest one.
    function _statement(uint256 g) internal view returns (StepStatement memory s) {
        ReplayDisputeState.Game memory state = ext.gameAt(g);
        s.chainId = uint64(block.chainid);
        s.vault = address(vault);
        s.game = address(game);
        s.release = ext.challengeOf(g / 4).release;
        s.step = state.lo;
        (s.inputRoot, s.inputLength, s.inputSeal) = (state.inputRoot, state.inputLength, state.inputSeal);
        (s.preRoot, s.preContinuation) = (state.agreed.root, state.agreed.second);
        s.firstList = state.defenderListed ? state.defenderList : keccak256("");
        s.secondList = state.challengerListed ? state.challengerList : keccak256("");
        ReplayDisputeState.Claim memory post = _stepClaim(false, state.hi);
        (s.postRoot, s.postContinuation) = (post.root, post.second);
    }

    /// @dev Opens a session proving `statement` and has the stand-in verifier verify it.
    function _prove(uint256 g, StepStatement memory statement) internal returns (uint256 session) {
        programs.record(ext.challengeOf(g / 4).release, PROGRAM);
        session = proofs.openSession(g, abi.encode(statement));
        uint256 verifierSession = proofs.sessionOf(session).verifierSession;
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(PROVER_KEY, verifier.proofDigest(verifierSession));
        verifier.step(verifierSession, abi.encodePacked(r, s, v));
    }

    /// @dev Waits out `g`'s list move.
    function _closeLists(uint256 g) internal {
        vm.warp(ext.gameAt(g).due);
    }
}
