// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Test} from "forge-std/Test.sol";

import {BondEscrow} from "../src/BondEscrow.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {ReplayDispute} from "../src/ReplayDispute.sol";
import {ReplayDisputeExtension} from "../src/ReplayDisputeExtension.sol";
import {ReplayDisputeState} from "../src/ReplayDisputeState.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {ReplayDisputeTest} from "./helpers/ReplayDisputeTest.sol";

/// @notice Drives challenges and defences of checkpoints with arbitrary claims, moves, timeouts and settlements, and
/// records every USDC amount the game should hold.
contract ReplayDisputeHandler is Test {
    ReplayDispute internal game;
    ReplayDisputeExtension internal ext;
    MockUSDC internal usdc;
    ReplayDisputeInvariantTest internal suite;
    address[3] internal actors = [address(0xA11CE), address(0xB0B), address(0xCA7)];
    uint256[] internal games;
    uint256 internal challenges;

    constructor(ReplayDispute game_, MockUSDC usdc_, ReplayDisputeInvariantTest suite_) {
        (game, ext, usdc, suite) = (game_, ReplayDisputeExtension(address(game_)), usdc_, suite_);
        for (uint256 i; i < 3; ++i) {
            usdc.mint(actors[i], 1e15);
            vm.prank(actors[i]);
            usdc.approve(address(game), type(uint256).max);
        }
    }

    function challenge(uint256 who) external {
        // A strike retires the signer, after which nothing posts.
        if (!suite.signing()) return;
        uint64 seq = suite.postNext();
        CheckpointStore.Stored memory record = game.store().checkpointAt(seq);
        uint256 bond = game.escrow().bondOf(BondEscrow.Kind.Replay);
        vm.prank(actors[who % 3]);
        game.challenge(
            seq, record.epoch, record.postedAt, ReplayDisputeState.Claim(keccak256(abi.encode(seq)), 0), bond
        );
        ++challenges;
    }

    function defend(uint256 who, uint256 which) external {
        if (challenges == 0) return;
        uint256 id = which % challenges + 1;
        ReplayDisputeState.Challenge memory c = ext.challengeOf(id);
        if (c.status != ReplayDisputeState.Status.Open || block.timestamp >= c.openedAt + 30 minutes) return;
        if (c.defences & 0x0e == 0x0e) return;
        uint256 bond = game.escrow().bondOf(BondEscrow.Kind.Replay);
        vm.prank(actors[who % 3]);
        games.push(game.defend(id, c.seq, c.epoch, c.postedAt, bond));
    }

    function move(uint256 which, uint256 part) external {
        if (games.length == 0) return;
        uint256 g = games[which % games.length];
        ReplayDisputeState.Game memory state = ext.gameAt(g);
        if (state.stage != ReplayDisputeState.Stage.Commands || state.suspended || block.timestamp >= state.due) {
            return;
        }
        uint64[] memory points = ext.points(g);
        ReplayDisputeState.Claim[] memory theirs = new ReplayDisputeState.Claim[](points.length);
        ReplayDisputeState.Claim[] memory mine = new ReplayDisputeState.Claim[](points.length);
        for (uint256 i; i < points.length; ++i) {
            theirs[i] = ReplayDisputeState.Claim(keccak256(abi.encode("root", points[i])), 0);
            mine[i] = i < part % (points.length + 1) ? theirs[i] : ReplayDisputeState.Claim(bytes32(i + 1), 0);
        }
        if (!state.challengerToMove) {
            vm.prank(state.defender);
            game.post(g, theirs);
        } else {
            vm.prank(ext.challengeOf(g / 4).challenger);
            game.answer(g, theirs, mine, 0);
        }
    }

    function warp(uint256 by) external {
        vm.warp(block.timestamp + bound(by, 1, 2 hours));
    }

    function timeout(uint256 which) external {
        if (games.length == 0) return;
        uint256 g = games[which % games.length];
        ReplayDisputeState.Game memory state = ext.gameAt(g);
        if (state.stage != ReplayDisputeState.Stage.Commands && state.stage != ReplayDisputeState.Stage.Opening) {
            return;
        }
        if (state.suspended || block.timestamp < state.due) return;
        ext.timeout(g);
    }

    function settle(uint256 which) external {
        if (challenges == 0) return;
        uint256 id = which % challenges + 1;
        ReplayDisputeState.Challenge memory c = ext.challengeOf(id);
        if (c.status != ReplayDisputeState.Status.Open || c.live != 0 || block.timestamp < c.openedAt + 30 minutes) {
            return;
        }
        ext.settle(id);
    }

    function claim(uint256 who) external {
        address account = actors[who % 3];
        if (ext.claimable(account) == 0) return;
        ext.claim(account);
    }

    /// @notice Whether every game still playing has an interval of at least one, inside its challenge's commands.
    function intervalsHold() external view returns (bool) {
        for (uint256 i; i < games.length; ++i) {
            ReplayDisputeState.Game memory state = ext.gameAt(games[i]);
            if (state.stage == ReplayDisputeState.Stage.Over) continue;
            ReplayDisputeState.Challenge memory c = ext.challengeOf(games[i] / 4);
            if (state.lo >= state.hi || state.lo < c.start || state.hi > c.seq + 1) return false;
        }
        return true;
    }

    /// @notice What the game should hold: every credit not yet claimed, the bond of every defence still playing and
    /// every deposit still held.
    function owed() external view returns (uint256 total) {
        for (uint256 i; i < 3; ++i) {
            total += ext.claimable(actors[i]);
        }
        for (uint256 i; i < games.length; ++i) {
            ReplayDisputeState.Game memory state = ext.gameAt(games[i]);
            if (state.stage != ReplayDisputeState.Stage.Over) total += state.bond;
            total += state.deposit;
        }
    }
}

/// Every USDC unit the game holds is owed to someone: credited, a playing defence's bond or a held deposit; and every
/// game's interval stays nonempty inside its challenge's commands.
contract ReplayDisputeInvariantTest is ReplayDisputeTest {
    ReplayDisputeHandler internal handler;
    uint64 internal nextSeq = 20;

    function setUp() public override {
        super.setUp();
        handler = new ReplayDisputeHandler(game, usdc, this);
        targetContract(address(handler));
    }

    /// @notice Posts the next checkpoint for the handler to challenge, 40 commands after the latest.
    function postNext() external returns (uint64 seq) {
        seq = nextSeq;
        nextSeq += 40;
        _postClaim(seq, ReplayDisputeState.Claim(keccak256(abi.encode("root", seq + 1)), 0));
    }

    function signing() external view returns (bool) {
        return vault.checkpointSigner() != address(0);
    }

    function invariant_theGameHoldsWhatItOwes() public view {
        assertEq(usdc.balanceOf(address(game)), handler.owed());
    }

    function invariant_everyIntervalStaysInsideItsCommands() public view {
        assertTrue(handler.intervalsHold());
    }
}
