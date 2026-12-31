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
import {ReplayDisputeTakeOver} from "../src/ReplayDisputeTakeOver.sol";
import {MemberLimitTest} from "./helpers/MemberLimitTest.sol";
import {checkpointDigestOf, nextCheckpoint} from "./helpers/CheckpointSigning.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {BOND_BURN_BPS} from "./helpers/BondBurnTerms.sol";

/// A strike of an undefended replay challenge that pauses the vault keeps gas for its promotion, as `Availability`'s
/// does: at the member limit, with every member read in full before the one promoted, the strike that passes the reserve
/// check completes its promotion, and one that does not reverts `PromotionGasShort` and changes nothing.
contract ReplayDisputePromotionTest is MemberLimitTest {
    uint256 internal constant REPLAY_BOND = 25_000e6;
    uint64 internal constant SEQ = 20;
    uint64 internal constant MOVE = 30 minutes;
    bytes32 internal constant EMPTY_ROOT = keccak256("empty engine root");

    address internal holdsDeployer = makeAddr("holds deployer");
    address internal gameDeployer = makeAddr("game deployer");
    address internal challenger = makeAddr("challenger");

    CheckpointStore internal store;
    CheckpointHolds internal holds;
    BondEscrow internal escrow;
    MockUSDC internal usdc;
    ReplayDispute internal game;
    ReplayDisputeExtension internal ext;

    /// @notice A promotion at the member limit completes within the reserve: given the least gas that passes the reserve
    /// check, the settlement that strikes the checkpoint promotes the last member the scan reaches, and with one gas less
    /// it reverts, striking and promoting nothing.
    function test_aStrikesPromotionAtTheMemberLimitCompletesWithinItsReserve() public {
        _deployLiveness();
        _deployGame();
        address late = _atTheMemberLimit();
        bytes32 prefix = _postCurrent(SEQ);
        CheckpointStore.Stored memory record = store.checkpointAt(SEQ);
        uint256 bond = escrow.bondOf(BondEscrow.Kind.Replay);
        vm.prank(challenger);
        uint256 id = game.challenge(
            SEQ, record.epoch, record.postedAt, ReplayDisputeState.Claim(keccak256("another root"), prefix), bond
        );
        // No one defends: once the defences' time has passed, the settlement strikes.
        vm.warp(block.timestamp + MOVE);
        bytes memory settle = abi.encodeCall(ReplayDisputeExtension.settle, (id));

        uint256 snapshot = vm.snapshotState();
        (uint256 low, uint256 high) = (game.PROMOTION_GAS(), 30_000_000);
        while (low < high) {
            uint256 mid = (low + high) / 2;
            _coolStrike();
            (bool ok, bytes memory reason) = address(game).call{gas: mid}(settle);
            bool short = !ok && bytes4(reason) == ReplayDisputeState.PromotionGasShort.selector;
            assertTrue(ok || short, "the strike fails only on its reserve");
            vm.revertToState(snapshot);
            if (short) low = mid + 1;
            else high = mid;
        }
        _coolStrike();
        (bool shortOk, bytes memory shortReason) = address(game).call{gas: low - 1}(settle);
        assertFalse(shortOk);
        assertEq(bytes4(shortReason), ReplayDisputeState.PromotionGasShort.selector);
        assertEq(vault.signerEpoch(), 2, "the refused strike promoted nothing");
        assertTrue(store.hasCheckpointAt(SEQ), "and struck nothing");
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Open));
        _coolStrike();
        (bool landed,) = address(game).call{gas: low}(settle);
        assertTrue(landed);
        emit log_named_uint("the least gas a pausing replay strike lands with at the member limit", low);
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Struck));
        assertFalse(store.hasCheckpointAt(SEQ));
        assertEq(vault.signerEpoch(), 3, "the promotion completed within the reserve");
        assertEq(schedule.turnOf(turn).candidate, late);
    }

    // ── Helpers ──

    function _moreDisputes() internal override returns (address[] memory more) {
        more = new address[](1);
        // The game, which its deployer deploys after the take-over extension and the extension.
        more[0] = vm.computeCreateAddress(gameDeployer, vm.getNonce(gameDeployer) + 2);
    }

    function _vaultHolds() internal override returns (CheckpointHolds) {
        return CheckpointHolds(vm.computeCreateAddress(holdsDeployer, vm.getNonce(holdsDeployer)));
    }

    /// @dev Deploys the vault's holds, the bond escrow, Availability and the game the vault names, at the interim values,
    /// and funds the challenger.
    function _deployGame() internal {
        store = vault.checkpointStore();
        vm.prank(holdsDeployer);
        holds = new CheckpointHolds(vault);
        usdc = MockUSDC(address(vault.usdc()));
        escrow = new BondEscrow(usdc, address(vault), 5_000e6, 25_000e6, REPLAY_BOND, 2_000, 8, 30 days);
        Availability availability = new Availability(vault, escrow, 2 hours, 64, BOND_BURN_BPS);
        uint64[3] memory times = [MOVE, 1 hours, 1 hours];
        vm.startPrank(gameDeployer);
        ReplayDisputeTakeOver takeOverExtension =
            new ReplayDisputeTakeOver(vault, escrow, availability, EMPTY_ROOT, times, 150);
        ReplayDisputeExtension extension =
            new ReplayDisputeExtension(vault, escrow, availability, takeOverExtension, EMPTY_ROOT, times, 150);
        game = new ReplayDispute(vault, escrow, availability, extension, EMPTY_ROOT, times, 150, 8);
        vm.stopPrank();
        ext = ReplayDisputeExtension(address(game));
        usdc.mint(challenger, 10 * REPLAY_BOND);
        vm.prank(challenger);
        usdc.approve(address(game), type(uint256).max);
    }

    /// @dev Posts the first checkpoint, at `seq`, signed by the vault's signer under the turn's current assignment,
    /// returning its prefix.
    function _postCurrent(uint64 seq) internal returns (bytes32) {
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, seq, keccak256("root"));
        LogHeads.HeadV2 memory head = _nextHead();
        (c.turn, c.position, c.release, c.generation) = (head.turn, head.position, head.release, head.generation);
        (uint8 v, bytes32 r, bytes32 s_) = vm.sign(_signerKey(), checkpointDigestOf(address(vault), c));
        store.postCheckpoint(c, abi.encodePacked(r, s_, v), UNCHECKED_PQ);
        return c.prefix;
    }

    /// @dev Cools every contract a strike and its promotion read, as a strike's own transaction finds them.
    function _coolStrike() internal {
        _coolPromotion();
        vm.cool(address(game));
        vm.cool(address(game.extension()));
        vm.cool(address(escrow));
        vm.cool(address(holds));
        vm.cool(address(usdc));
        vm.cool(address(monkey));
    }
}
