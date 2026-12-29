// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Availability} from "../src/Availability.sol";
import {BondEscrow} from "../src/BondEscrow.sol";
import {CheckpointHolds} from "../src/CheckpointHolds.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {LogHeads} from "../src/LogHeads.sol";
import {ReplayDispute} from "../src/ReplayDispute.sol";
import {ReplayDisputeExtension} from "../src/ReplayDisputeExtension.sol";
import {ReplayDisputeState} from "../src/ReplayDisputeState.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";
import {checkpointDigestOf, nextCheckpoint} from "./helpers/CheckpointSigning.sol";

/// A replay challenge of a checkpoint whose turn assignment names a member that held office under its epoch: a
/// challenge no one defends strikes the checkpoint once the defences' time passes, slashing the member's whole self-bond
/// to the challenger, and a strike whose slash fails with no reason is refused.
contract ReplayDisputeMemberTest is LivenessTest {
    uint256 internal constant REPLAY_BOND = 25_000e6;
    uint64 internal constant SEQ = 20;
    uint64 internal constant MOVE = 30 minutes;
    bytes32 internal constant EMPTY_ROOT = keccak256("empty engine root");

    address internal holdsDeployer = makeAddr("holds deployer");
    address internal gameDeployer = makeAddr("game deployer");
    address internal challenger = makeAddr("challenger");

    CheckpointStore internal store;
    BondEscrow internal escrow;
    ReplayDispute internal game;
    ReplayDisputeExtension internal ext;

    function setUp() public {
        _deployLiveness();
        store = vault.checkpointStore();
        vm.prank(holdsDeployer);
        new CheckpointHolds(vault);
        MockUSDC usdc = MockUSDC(address(vault.usdc()));
        escrow = new BondEscrow(usdc, address(vault), 5_000e6, 25_000e6, REPLAY_BOND, 2_000, 8, 30 days);
        Availability availability = new Availability(vault, escrow, 2 hours, 64);
        uint64[3] memory times = [MOVE, 1 hours, 1 hours];
        vm.startPrank(gameDeployer);
        ReplayDisputeExtension extension =
            new ReplayDisputeExtension(vault, escrow, availability, EMPTY_ROOT, times, 150);
        game = new ReplayDispute(vault, escrow, availability, extension, EMPTY_ROOT, times, 150, 8);
        vm.stopPrank();
        ext = ReplayDisputeExtension(address(game));
        usdc.mint(challenger, 10 * REPLAY_BOND);
        vm.prank(challenger);
        usdc.approve(address(game), type(uint256).max);
        _startTurn();
        // Alice takes the turn: her first head binds her assignment under the vault's first epoch.
        _beat();
    }

    function test_anUndefendedChallengeSlashesTheNamedMembersSelfBondToTheChallenger() public {
        uint256 id = _challenge();
        vm.warp(block.timestamp + MOVE);
        vm.expectEmit(address(game));
        emit ReplayDisputeState.ChallengeEnded(id, ReplayDisputeState.Status.Struck, alice, MIN_BOND);
        ext.settle(id);
        assertEq(staking.lockedBond(alice), 0, "the whole bond");
        assertEq(monkey.balanceOf(challenger), MIN_BOND, "slashed to the challenger");
        assertEq(escrow.claimable(challenger), REPLAY_BOND, "and its bond returned");
        assertFalse(store.hasCheckpointAt(SEQ));
    }

    /// @notice A strike sent with too little gas for the slash of the named member's self-bond reverts and changes
    /// nothing; with enough, it slashes.
    function test_aStrikeStarvedOfGasForTheSelfBondSlashReverts() public {
        uint256 id = _challenge();
        vm.warp(block.timestamp + MOVE);
        bytes memory settle = abi.encodeCall(ReplayDisputeExtension.settle, (id));
        // The least gas that takes the strike past its own calls reaches the slash with too little left for it.
        (uint256 low, uint256 high) = (0, 1_000_000);
        while (low < high) {
            uint256 middle = (low + high) / 2;
            (bool ok, bytes memory reason) = address(game).call{gas: middle}(settle);
            if (!ok && reason.length == 0) low = middle + 1;
            else high = middle;
        }
        (bool landed, bytes memory refusal) = address(game).call{gas: low}(settle);
        assertFalse(landed);
        assertEq(refusal, abi.encodeWithSelector(ReplayDisputeState.BondSlashFailed.selector, id, alice));
        assertTrue(store.hasCheckpointAt(SEQ), "the refused strike struck nothing");
        assertEq(staking.lockedBond(alice), MIN_BOND);
        ext.settle(id);
        assertFalse(store.hasCheckpointAt(SEQ));
        assertEq(staking.lockedBond(alice), 0, "the whole bond");
    }

    /// @notice A self-bond slash that fails with no reason reverts the strike, while one the staking contract refuses
    /// with a reason leaves the strike to land with nothing slashed.
    function test_aSelfBondSlashThatFailsWithNoReasonRevertsTheStrike() public {
        uint256 id = _challenge();
        vm.warp(block.timestamp + MOVE);
        vm.mockCallRevert(address(staking), abi.encodeWithSelector(staking.slashBond.selector), "");
        vm.expectRevert(abi.encodeWithSelector(ReplayDisputeState.BondSlashFailed.selector, id, alice));
        ext.settle(id);
        vm.mockCallRevert(address(staking), abi.encodeWithSelector(staking.slashBond.selector), "refused");
        vm.expectEmit(address(game));
        emit ReplayDisputeState.ChallengeEnded(id, ReplayDisputeState.Status.Struck, alice, 0);
        ext.settle(id);
        vm.clearMockedCalls();
        assertFalse(store.hasCheckpointAt(SEQ));
        assertEq(staking.lockedBond(alice), MIN_BOND, "nothing slashed");
        assertEq(escrow.claimable(challenger), REPLAY_BOND);
    }

    // ── Helpers ──

    function _moreDisputes() internal override returns (address[] memory more) {
        more = new address[](1);
        // The game, which its deployer deploys after the extension.
        more[0] = vm.computeCreateAddress(gameDeployer, vm.getNonce(gameDeployer) + 1);
    }

    function _vaultHolds() internal override returns (CheckpointHolds) {
        return CheckpointHolds(vm.computeCreateAddress(holdsDeployer, vm.getNonce(holdsDeployer)));
    }

    /// @dev Posts the first checkpoint, at `SEQ`, signed by the vault's signer under the turn's current assignment, and
    /// challenges it with another root.
    function _challenge() internal returns (uint256 id) {
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, SEQ, keccak256("root"));
        LogHeads.HeadV2 memory head = _nextHead();
        (c.turn, c.position, c.release, c.generation) = (head.turn, head.position, head.release, head.generation);
        (uint8 v, bytes32 r, bytes32 s_) = vm.sign(_signerKey(), checkpointDigestOf(address(vault), c));
        store.postCheckpoint(c, abi.encodePacked(r, s_, v), UNCHECKED_PQ);
        CheckpointStore.Stored memory record = store.checkpointAt(SEQ);
        vm.prank(challenger);
        id = game.challenge(
            SEQ, record.epoch, record.postedAt, ReplayDisputeState.Claim(keccak256("another root"), c.prefix)
        );
    }
}
