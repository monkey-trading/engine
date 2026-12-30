// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {Availability} from "../src/Availability.sol";
import {BondAppeal} from "../src/BondAppeal.sol";
import {BondEscrow} from "../src/BondEscrow.sol";
import {BondHoldStore} from "../src/BondHolds.sol";
import {CheckpointHolds} from "../src/CheckpointHolds.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {LogHeads} from "../src/LogHeads.sol";
import {OperatorSchedule} from "../src/OperatorSchedule.sol";
import {PriceVote} from "../src/PriceVote.sol";
import {ReplayDispute} from "../src/ReplayDispute.sol";
import {ReplayDisputeExtension} from "../src/ReplayDisputeExtension.sol";
import {ReplayDisputeState} from "../src/ReplayDisputeState.sol";
import {ReplayDisputeTakeOver} from "../src/ReplayDisputeTakeOver.sol";
import {pqSign} from "./mocks/MockPqVerifier.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {PriceVoteTermsStandIn} from "./mocks/PriceVoteTermsStandIn.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";
import {checkpointDigestOf, nextCheckpoint} from "./helpers/CheckpointSigning.sol";

/// A replay challenge of a checkpoint whose turn assignment names a member that held office under its epoch. A
/// challenge no one defends strikes the checkpoint once the defences' time passes and slashes the member's whole
/// self-bond. The game holds its availability contract's share of the bond for the member's appeal and pays the rest
/// to the challenger. Here the share is a quarter, so the tests show that it comes from that contract. A member that
/// challenges its own checkpoint wins back only the rest. A strike whose slash fails with no reason is refused. The
/// named member may open, or take over, its checkpoint's reserved defence with its admin key pair.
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
    /// @dev The game, called as its take-over extension.
    ReplayDisputeTakeOver internal taker;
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
        ReplayDisputeTakeOver takeOverExtension =
            new ReplayDisputeTakeOver(vault, escrow, availability, EMPTY_ROOT, times, 150);
        ReplayDisputeExtension extension =
            new ReplayDisputeExtension(vault, escrow, availability, takeOverExtension, EMPTY_ROOT, times, 150);
        game = new ReplayDispute(vault, escrow, availability, extension, EMPTY_ROOT, times, 150, 8);
        vm.stopPrank();
        (ext, taker) = (ReplayDisputeExtension(address(game)), ReplayDisputeTakeOver(address(game)));
        // The appeal contract takes its terms from a stand-in for the vault's price vote.
        PriceVoteTermsStandIn terms =
            new PriceVoteTermsStandIn(vault, escrow, PriceVote.Terms(1 hours, 1 hours, 2_000, 1_000));
        vm.prank(appealDeployer);
        appeals = new BondAppeal(vault, PriceVote(address(terms)), 7 days);
        usdc.mint(challenger, 10 * REPLAY_BOND);
        vm.prank(challenger);
        usdc.approve(address(game), type(uint256).max);
        // The turn after alice's is drawn for bob, so a test can hand the key on.
        address[] memory order = new address[](1);
        order[0] = alice;
        _startTurn(order, bob);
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

    /// @notice The member appeals the game's held share through the appeal contract, which the game records on the
    /// hold in the storage it shares with its extension. Another dispute contract the vault lists can then no longer
    /// release the hold. A staker upholds the appeal, and the game returns the held quarter to the member.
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
        assertEq(ext.appealedBy(1), address(appeals), "the game records the appeal contract");
        vm.expectRevert(abi.encodeWithSelector(BondHoldStore.AppealedElsewhere.selector, 1, address(appeals)));
        vm.prank(address(faultProof));
        ext.releaseHold(1, address(0));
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

    /// @notice The key has moved on to a member that stays silent, so the member the checkpoint names opens its
    /// reserved defence with its own admin key pair, as the registry records it, and wins: nothing is struck or
    /// slashed.
    function test_theNamedMemberOpensItsCheckpointsReservedDefenceWithItsAdminPairAndWins() public {
        uint256 id = _challengeAndHandTheKeyToBob();
        _checkPq();
        uint256 reserved = game.gameOf(id, 0);
        address relayer = makeAddr("alice's relayer");
        // Bob holds the key and has had half the first move's time to open the defence, and has not.
        vm.warp(ext.challengeOf(id).openedAt + MOVE / 2);
        (bytes memory signature, bytes memory pq) =
            _signedByAdmin(alice, taker.takeOverDigest(reserved, address(0), relayer));
        vm.expectEmit(address(game));
        emit ReplayDisputeState.TakenOver(reserved, address(0), relayer);
        taker.takeOver(reserved, relayer, signature, pq);
        assertEq(ext.gameAt(reserved).defender, relayer, "alice's relayer defends");

        ReplayDisputeState.Claim[] memory claims = new ReplayDisputeState.Claim[](ext.points(reserved).length);
        for (uint256 i; i < claims.length; ++i) {
            claims[i] = ReplayDisputeState.Claim(keccak256(abi.encode("root", i)), keccak256(abi.encode("prefix", i)));
        }
        vm.prank(relayer);
        game.post(reserved, claims);
        vm.warp(block.timestamp + MOVE);
        ext.timeout(reserved);
        assertEq(uint8(ext.challengeOf(id).status), uint8(ReplayDisputeState.Status.Lost), "the challenger missed");
        assertTrue(store.hasCheckpointAt(SEQ), "nothing struck");
        assertEq(staking.lockedBond(alice), MIN_BOND, "nothing slashed");
    }

    /// @notice The member that holds the key next opens the defence and then stops. Once the defence's move has
    /// waited half its time, the member the checkpoint identifies takes the defence over with its admin pair.
    function test_theNamedMemberTakesOverAStalledDefenceWithItsAdminPair() public {
        uint256 id = _challengeAndHandTheKeyToBob();
        uint256 reserved = game.gameOf(id, 0);
        address bobs = makeAddr("bob's relayer");
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(_signerKey(), game.reservedDigest(id, bobs));
        vm.prank(bobs);
        game.defendReserved(id, abi.encodePacked(r, s, v), "");
        _checkPq();
        vm.warp(ext.gameAt(reserved).due - MOVE / 2);
        address alices = makeAddr("alice's relayer");
        (bytes memory signature, bytes memory pq) = _signedByAdmin(alice, taker.takeOverDigest(reserved, bobs, alices));
        taker.takeOver(reserved, alices, signature, pq);
        assertEq(ext.gameAt(reserved).defender, alices, "alice's relayer defends");
    }

    /// @notice The admin pair of a member the checkpoint does not name opens nothing, and neither does the named
    /// member's admin address with another member's ML-DSA-65 half.
    function test_anAdminPairOfAMemberTheCheckpointDoesNotNameIsRefused() public {
        uint256 reserved = game.gameOf(_challenge(), 0);
        _checkPq();
        bytes32 digest = taker.takeOverDigest(reserved, address(0), bob);
        (bytes memory signature, bytes memory pq) = _signedByAdmin(bob, digest);
        vm.expectRevert(ReplayDisputeState.NotAuthorized.selector);
        taker.takeOver(reserved, bob, signature, pq);
        (signature,) = _signedByAdmin(alice, digest);
        vm.expectRevert(ReplayDisputeState.NotAuthorized.selector);
        taker.takeOver(reserved, bob, signature, pq);
    }

    // ── Helpers ──

    /// @dev Returns both halves of `candidate`'s admin key pair's signature over `digest`.
    function _signedByAdmin(address candidate, bytes32 digest) internal pure returns (bytes memory, bytes memory) {
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(_adminKey(candidate), digest);
        return (abi.encodePacked(r, s, v), pqSign(_pqKeyId(vm.addr(_adminKey(candidate))), digest));
    }

    function _moreDisputes() internal override returns (address[] memory more) {
        more = new address[](2);
        // The game, which its deployer deploys after the take-over extension and the extension.
        more[0] = vm.computeCreateAddress(gameDeployer, vm.getNonce(gameDeployer) + 2);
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

    /// @dev Challenges alice's checkpoint `SEQ` near the end of her turn, then hands the key to bob: the next turn, drawn
    /// for him, starts, and his first head binds his assignment. The checkpoint still identifies alice.
    function _challengeAndHandTheKeyToBob() internal returns (uint256 id) {
        vm.warp(schedule.boundary(turn + 1) - 10 minutes);
        id = _challenge();
        _draw(turn + 1);
        vm.warp(schedule.boundary(turn + 1));
        _beat();
        (, OperatorSchedule.Turn memory current) = schedule.turnAt(uint64(block.timestamp));
        assertEq(current.candidate, bob, "bob holds the turn");
        assertEq(schedule.turnOf(store.checkpointAt(SEQ).turn).candidate, alice, "the checkpoint identifies alice");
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
