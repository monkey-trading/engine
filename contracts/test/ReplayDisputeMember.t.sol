// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Availability} from "../src/Availability.sol";
import {BondAppeal} from "../src/BondAppeal.sol";
import {BondEscrow} from "../src/BondEscrow.sol";
import {BondHoldStore} from "../src/BondHolds.sol";
import {CheckpointHolds} from "../src/CheckpointHolds.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {LogHeads} from "../src/LogHeads.sol";
import {PriceVote} from "../src/PriceVote.sol";
import {ReplayDispute} from "../src/ReplayDispute.sol";
import {ReplayDisputeExtension} from "../src/ReplayDisputeExtension.sol";
import {ReplayDisputeState} from "../src/ReplayDisputeState.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {PriceVoteTermsStandIn} from "./mocks/PriceVoteTermsStandIn.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";
import {checkpointDigestOf, nextCheckpoint} from "./helpers/CheckpointSigning.sol";

/// A replay challenge of a checkpoint whose turn assignment names a member that held office under its epoch. A
/// challenge no one defends strikes the checkpoint once the defences' time passes and slashes the member's whole
/// self-bond. The game holds its availability contract's share of the bond for the member's appeal and pays the rest
/// to the challenger. Here the share is a quarter, so the tests show that it comes from that contract. A member that
/// challenges its own checkpoint wins back only the rest. A strike whose slash fails with no reason is refused.
contract ReplayDisputeMemberTest is LivenessTest {
    uint256 internal constant REPLAY_BOND = 25_000e6;
    uint64 internal constant SEQ = 20;
    uint64 internal constant MOVE = 30 minutes;
    bytes32 internal constant EMPTY_ROOT = keccak256("empty engine root");
    /// The availability contract's share of a slashed self-bond to burn, which the game holds for an appeal: a quarter,
    /// other than the launch half.
    uint16 internal constant BURN_BPS = 2_500;

    address internal holdsDeployer = makeAddr("holds deployer");
    address internal gameDeployer = makeAddr("game deployer");
    address internal appealDeployer = makeAddr("appeal deployer");
    address internal challenger = makeAddr("challenger");

    CheckpointStore internal store;
    BondEscrow internal escrow;
    ReplayDispute internal game;
    ReplayDisputeExtension internal ext;
    BondAppeal internal appeals;

    function setUp() public {
        _deployLiveness();
        store = vault.checkpointStore();
        vm.prank(holdsDeployer);
        new CheckpointHolds(vault);
        MockUSDC usdc = MockUSDC(address(vault.usdc()));
        escrow = new BondEscrow(usdc, address(vault), 5_000e6, 25_000e6, REPLAY_BOND, 2_000, 8, 30 days);
        Availability availability = new Availability(vault, escrow, 2 hours, 64, BURN_BPS);
        uint64[3] memory times = [MOVE, 1 hours, 1 hours];
        vm.startPrank(gameDeployer);
        ReplayDisputeExtension extension =
            new ReplayDisputeExtension(vault, escrow, availability, EMPTY_ROOT, times, 150);
        game = new ReplayDispute(vault, escrow, availability, extension, EMPTY_ROOT, times, 150, 8);
        vm.stopPrank();
        ext = ReplayDisputeExtension(address(game));
        // The appeal contract takes its terms from a stand-in for the vault's price vote.
        PriceVoteTermsStandIn terms =
            new PriceVoteTermsStandIn(vault, escrow, PriceVote.Terms(1 hours, 1 hours, 2_000, 1_000));
        vm.prank(appealDeployer);
        appeals = new BondAppeal(vault, PriceVote(address(terms)), 7 days);
        usdc.mint(challenger, 10 * REPLAY_BOND);
        vm.prank(challenger);
        usdc.approve(address(game), type(uint256).max);
        _startTurn();
        // Alice takes the turn: her first head binds her assignment under the vault's first epoch.
        _beat();
    }

    function test_theGameAndItsExtensionHoldTheirAvailabilityContractsShare() public view {
        assertEq(game.bondBurnBps(), BURN_BPS);
        assertEq(game.extension().bondBurnBps(), BURN_BPS, "the extension, whose code the game's strike runs");
    }

    function test_anUndefendedChallengeHoldsTheAvailabilityContractsShareAndPaysTheChallengerTheRest() public {
        uint256 id = _challenge();
        uint256 supply = monkey.totalSupply();
        vm.warp(block.timestamp + MOVE);
        vm.expectEmit(address(game));
        emit BondHoldStore.BondHeld(1, alice, 1, MIN_BOND / 4);
        vm.expectEmit(address(game));
        emit ReplayDisputeState.ChallengeEnded(id, ReplayDisputeState.Status.Struck, alice, MIN_BOND);
        ext.settle(id);
        assertEq(staking.lockedBond(alice), 0, "the whole bond");
        assertEq(monkey.totalSupply(), supply, "nothing burned");
        assertEq(ext.holdOf(1).amount, MIN_BOND / 4, "a quarter held for an appeal");
        assertEq(monkey.balanceOf(challenger), MIN_BOND * 3 / 4, "the rest paid to the challenger");
        assertEq(monkey.balanceOf(address(game)), MIN_BOND / 4, "only the held quarter kept");
        assertEq(escrow.claimable(challenger), REPLAY_BOND, "and its bond returned");
        assertFalse(store.hasCheckpointAt(SEQ));
    }

    /// @notice A member that challenges its own checkpoint, and leaves the challenge undefended, wins back only the
    /// rest of its self-bond. The strike holds the share for an appeal that stakers decide.
    function test_aMemberThatChallengesItsOwnCheckpointWinsBackOnlyTheRestOfItsSelfBond() public {
        MockUSDC usdc = MockUSDC(address(vault.usdc()));
        usdc.mint(alice, REPLAY_BOND);
        vm.prank(alice);
        usdc.approve(address(game), REPLAY_BOND);
        uint256 id = _challengeFrom(alice);
        uint256 before = monkey.balanceOf(alice);
        uint256 supply = monkey.totalSupply();
        vm.warp(block.timestamp + MOVE);
        ext.settle(id);
        assertEq(staking.lockedBond(alice), 0, "the whole bond slashed");
        assertEq(monkey.balanceOf(alice) - before, MIN_BOND * 3 / 4, "only the rest back");
        assertEq(ext.holdOf(1).amount, MIN_BOND / 4, "the share held");
        assertEq(monkey.totalSupply(), supply);
    }

    /// @notice The game serves its holds from its extension, over its own storage: a dispute contract the vault names
    /// releases the held share, here to the member, and any other caller is rejected.
    function test_aDisputeContractTheVaultNamesReleasesTheGamesHold() public {
        uint256 id = _challenge();
        vm.warp(block.timestamp + MOVE);
        ext.settle(id);
        assertEq(ext.holdCount(), 1);
        vm.expectRevert(abi.encodeWithSelector(BondHoldStore.NotDisputeContract.selector, challenger));
        vm.prank(challenger);
        ext.releaseHold(1, challenger);
        uint256 before = monkey.balanceOf(alice);
        vm.prank(address(faultProof));
        ext.releaseHold(1, alice);
        assertEq(monkey.balanceOf(alice) - before, MIN_BOND / 4, "the held quarter to the member");
        assertTrue(ext.holdOf(1).released);
        assertEq(monkey.balanceOf(address(game)), 0);
        vm.expectRevert(abi.encodeWithSelector(BondHoldStore.AlreadyReleased.selector, 1));
        vm.prank(address(faultProof));
        ext.releaseHold(1, address(0));
        // Called as itself, the extension holds nothing.
        assertEq(game.extension().holdOf(1).member, address(0));
    }

    /// @notice The member appeals the game's held share through the appeal contract, and a staker upholds the appeal:
    /// the game returns the held quarter to the member.
    function test_anUpheldAppealReturnsTheGamesHeldShare() public {
        address voter = makeAddr("voter");
        _stake(voter, 1_000_000e18);
        uint256 id = _challenge();
        vm.warp(block.timestamp + MOVE);
        ext.settle(id);
        uint256 bond = escrow.bondOf(BondEscrow.Kind.Price);
        MockUSDC usdc = MockUSDC(address(vault.usdc()));
        usdc.mint(alice, bond);
        vm.prank(alice);
        usdc.approve(address(appeals), bond);
        vm.warp(block.timestamp + 1);
        ARB.setBlockNumber(ARB.arbBlockNumber() + 1);
        vm.prank(alice);
        uint256 appeal = appeals.appeal(address(game), 1, BondAppeal.Grounds.ReleaseBug, bond);
        bytes32 salt = keccak256("salt");
        bytes32 commitment = appeals.commitmentOf(appeal, voter, BondAppeal.Answer.Uphold, salt);
        vm.prank(voter);
        appeals.commit(appeal, commitment);
        vm.warp(block.timestamp + 1 hours);
        vm.prank(voter);
        appeals.reveal(appeal, BondAppeal.Answer.Uphold, salt);
        vm.warp(block.timestamp + 1 hours);
        uint256 before = monkey.balanceOf(alice);
        appeals.resolve(appeal);
        assertEq(monkey.balanceOf(alice) - before, MIN_BOND / 4, "the held quarter returns");
        assertEq(monkey.balanceOf(address(game)), 0);
        assertFalse(store.hasCheckpointAt(SEQ), "the strike stands");
    }

    /// @notice A strike sent with too little gas for the slash of the named member's self-bond reverts and changes
    /// nothing; with enough, it slashes.
    function test_aStrikeStarvedOfGasForTheSelfBondSlashReverts() public {
        uint256 id = _challenge();
        vm.warp(block.timestamp + MOVE);
        bytes memory settle = abi.encodeCall(ReplayDisputeExtension.settle, (id));
        // The least gas that takes the strike to its check of the promotion's gas, found by halving.
        (uint256 low, uint256 high) = (0, 1_000_000);
        while (low < high) {
            uint256 middle = (low + high) / 2;
            (bool ok, bytes memory reason) = address(game).call{gas: middle}(settle);
            if (!ok && reason.length == 0) low = middle + 1;
            else high = middle;
        }
        // With less, the hold after the slash runs out of gas, which reverts with no reason. With less again, the
        // slash itself runs out of gas. Step down to that gas.
        bytes4 starved = ReplayDisputeState.BondSlashFailed.selector;
        bytes memory refusal;
        for (uint256 gas = low; refusal.length == 0 || bytes4(refusal) != starved;) {
            assertGt(gas, 1_000, "no gas starves the slash alone");
            gas -= 1_000;
            bool landed;
            (landed, refusal) = address(game).call{gas: gas}(settle);
            assertFalse(landed);
        }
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
        more = new address[](2);
        // The game, which its deployer deploys after the extension.
        more[0] = vm.computeCreateAddress(gameDeployer, vm.getNonce(gameDeployer) + 1);
        more[1] = vm.computeCreateAddress(appealDeployer, vm.getNonce(appealDeployer));
    }

    function _vaultHolds() internal override returns (CheckpointHolds) {
        return CheckpointHolds(vm.computeCreateAddress(holdsDeployer, vm.getNonce(holdsDeployer)));
    }

    /// @dev Posts the first checkpoint, at `SEQ`, signed by the vault's signer under the turn's current assignment, and
    /// challenges it with another root.
    function _challenge() internal returns (uint256 id) {
        return _challengeFrom(challenger);
    }

    /// @dev Posts checkpoint `SEQ` under the turn's member and challenges it from `from`, claiming another root.
    function _challengeFrom(address from) internal returns (uint256 id) {
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, SEQ, keccak256("root"));
        LogHeads.HeadV2 memory head = _nextHead();
        (c.turn, c.position, c.release, c.generation) = (head.turn, head.position, head.release, head.generation);
        (uint8 v, bytes32 r, bytes32 s_) = vm.sign(_signerKey(), checkpointDigestOf(address(vault), c));
        store.postCheckpoint(c, abi.encodePacked(r, s_, v), UNCHECKED_PQ);
        CheckpointStore.Stored memory record = store.checkpointAt(SEQ);
        uint256 bond = escrow.bondOf(BondEscrow.Kind.Replay);
        vm.prank(from);
        id = game.challenge(
            SEQ, record.epoch, record.postedAt, ReplayDisputeState.Claim(keccak256("another root"), c.prefix), bond
        );
    }
}
