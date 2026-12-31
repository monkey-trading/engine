// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {BondHoldStore} from "../src/BondHolds.sol";
import {BondEscrow} from "../src/BondEscrow.sol";
import {CheckpointHolds} from "../src/CheckpointHolds.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {LogHeads} from "../src/LogHeads.sol";
import {ExitVerifier} from "../src/ExitVerifier.sol";
import {PriceVote} from "../src/PriceVote.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";
import {checkpointDigestOf, nextCheckpoint} from "./helpers/CheckpointSigning.sol";
import {BOND_BURN_BPS, OTHER_BOND_BURN_BPS} from "./helpers/BondBurnTerms.sol";

/// Price challenges of a checkpoint whose turn assignment names a member that held office under its epoch. An upheld
/// vote slashes the member's whole self-bond. The price vote holds half of the bond for the member's appeal, pays the
/// rest to the challenger and promotes the next member at once. It keeps gas for the promotion and refuses a self-bond
/// slash that fails with no reason. A member that challenges its own quote wins back only half its bond. A vote without
/// quorum pays the member nothing: its forfeit goes to the vault, so a member's challenge of its own checkpoint costs
/// the forfeit.
contract PriceVoteMemberTest is LivenessTest {
    uint256 internal constant PRICE_BOND = 25_000e6;
    uint64 internal constant PERIOD = 1 hours;

    address internal holdsDeployer = makeAddr("holds deployer");
    address internal voteDeployer = makeAddr("price vote deployer");
    address internal otherShareDeployer = makeAddr("other share price vote deployer");
    address internal challenger = makeAddr("challenger");
    address internal voter = makeAddr("voter");
    address internal silent = makeAddr("silent voter");

    CheckpointStore internal store;
    CheckpointHolds internal holds;
    BondEscrow internal escrow;
    PriceVote internal priceVote;
    /// @dev A second price vote that the vault lists as a dispute contract. It is deployed with `OTHER_BOND_BURN_BPS`,
    /// a quarter, instead of the launch value of half. It holds that share of each slashed self-bond for the member's
    /// appeal.
    PriceVote internal quarterSharePriceVote;

    function setUp() public {
        _deployLiveness();
        store = vault.checkpointStore();
        vm.prank(holdsDeployer);
        holds = new CheckpointHolds(vault);
        MockUSDC usdc = MockUSDC(address(vault.usdc()));
        escrow = new BondEscrow(usdc, address(vault), 5_000e6, PRICE_BOND, 25_000e6, 2_000, 8, 30 days);
        PriceVote.Rules memory rules;
        rules.window = 30;
        rules.toleranceBps = [uint16(5), 10, 10, 10, 10, 10, 10, 15];
        vm.prank(voteDeployer);
        priceVote = new PriceVote(
            vault,
            escrow,
            PriceVote.Terms(PERIOD, PERIOD, 2_000, 1_000),
            PriceVote.RuleBounds(1, 300, 500),
            rules,
            BOND_BURN_BPS
        );
        vm.prank(otherShareDeployer);
        quarterSharePriceVote = new PriceVote(
            vault,
            escrow,
            PriceVote.Terms(PERIOD, PERIOD, 2_000, 1_000),
            PriceVote.RuleBounds(1, 300, 500),
            rules,
            OTHER_BOND_BURN_BPS
        );
        usdc.mint(challenger, 10 * PRICE_BOND);
        vm.startPrank(challenger);
        usdc.approve(address(priceVote), type(uint256).max);
        usdc.approve(address(quarterSharePriceVote), type(uint256).max);
        vm.stopPrank();
        _stake(voter, 1_000_000e18);
        _stake(silent, 100_000e18);
        _startTurn();
        // Alice takes the turn: her first head binds her assignment under the vault's first epoch.
        _beat();
    }

    function test_anUpheldVoteHoldsHalfTheNamedMembersSelfBondPaysTheChallengerTheRestAndPromotes() public {
        // A liveness promotion first, so the members' standby keys rest on an epoch the strike leaves.
        _lapse();
        schedule.promote();
        _beat();
        address member = schedule.turnOf(turn).candidate;
        assertTrue(member != alice);
        _postCurrent(20);
        uint256 id = _challenge();
        uint256 bond = staking.lockedBond(member);
        assertEq(bond, MIN_BOND);
        uint256 supply = monkey.totalSupply();
        _commit(id, voter, PriceVote.Answer.Outside);
        vm.warp(block.timestamp + PERIOD);
        _reveal(id, voter, PriceVote.Answer.Outside);
        vm.warp(block.timestamp + PERIOD);
        vm.expectEmit(address(priceVote));
        emit BondHoldStore.BondHeld(1, member, 2, bond / 2);
        vm.expectEmit(address(priceVote));
        emit PriceVote.Resolved(id, PriceVote.Outcome.Upheld, true, 1_000_000e18, 0, 0, 0, member, bond);
        priceVote.resolve(id);
        assertEq(priceVote.challengeOf(id).member, member);
        assertEq(staking.lockedBond(member), 0, "the whole bond");
        assertEq(monkey.totalSupply(), supply, "nothing burned");
        assertEq(priceVote.holdOf(1).amount, bond / 2, "half held for an appeal");
        assertEq(monkey.balanceOf(address(priceVote)), bond / 2);
        assertEq(monkey.balanceOf(challenger), bond / 2, "the rest paid to the challenger");
        assertEq(escrow.claimable(challenger), PRICE_BOND, "and its bond returned");
        assertFalse(store.hasCheckpointAt(20));
        assertEq(vault.signerEpoch(), 3, "the next member promoted in the strike");
    }

    /// @notice The upheld vote holds the share that the contract was deployed with. Here the share is a quarter, so a
    /// contract that held a fixed half would fail the test.
    function test_anUpheldVoteHoldsTheShareTheContractWasDeployedWith() public {
        priceVote = quarterSharePriceVote;
        uint256 id = _upheldVote();
        uint256 supply = monkey.totalSupply();
        priceVote.resolve(id);
        assertEq(staking.lockedBond(alice), 0, "the whole bond");
        assertEq(monkey.totalSupply(), supply, "nothing burned");
        assertEq(priceVote.holdOf(1).member, alice);
        assertEq(priceVote.holdOf(1).amount, MIN_BOND / 4, "a quarter held for an appeal");
        assertEq(monkey.balanceOf(address(priceVote)), MIN_BOND / 4);
        assertEq(monkey.balanceOf(challenger), MIN_BOND * 3 / 4, "the rest paid to the challenger");
        assertEq(escrow.claimable(challenger), PRICE_BOND, "and its bond returned");
    }

    /// @notice A vote without quorum pays the named member nothing: the forfeit goes to the vault as house capital and
    /// the silent voters' slashes stay in the contract.
    function test_withoutQuorumTheNamedMemberTakesNothingAndTheVaultTheForfeit() public {
        _postCurrent(20);
        uint256 id = _challenge();
        _commit(id, silent, PriceVote.Answer.Inside);
        vm.warp(block.timestamp + 2 * PERIOD);
        uint256 forfeited = PRICE_BOND * 2_000 / 10_000;
        uint256 held = vault.usdc().balanceOf(address(vault));
        vm.expectEmit(address(priceVote));
        emit PriceVote.Resolved(id, PriceVote.Outcome.Inconclusive, false, 0, 0, 0, forfeited, address(0), 0);
        priceVote.resolve(id);
        assertEq(escrow.claimable(alice), 0, "the member is paid nothing");
        assertEq(vault.usdc().balanceOf(address(vault)) - held, forfeited, "the vault takes the forfeit");
        assertEq(escrow.claimable(challenger), PRICE_BOND - forfeited);
        uint256 before = monkey.balanceOf(alice);
        priceVote.settle(id, silent);
        assertEq(monkey.balanceOf(alice), before, "the member takes none of the silent slashes");
        assertEq(priceVote.challengeOf(id).pool, 1_000e18, "1% of the silent voter's weight");
        assertEq(monkey.balanceOf(address(priceVote)), 1_000e18, "kept in the contract");
        assertEq(staking.reserved(silent), 0);
    }

    /// @notice A member that challenges its own checkpoint from a second address, with stakers quiet, loses the forfeit:
    /// the second address gets its bond back less the forfeit, and the member's own balances do not move.
    function test_aSelfChallengeWithoutQuorumCostsTheForfeit() public {
        _postCurrent(20);
        MockUSDC usdc = MockUSDC(address(vault.usdc()));
        // The member's second address is the challenger: its whole bond is the member's money.
        uint256 spent = usdc.balanceOf(challenger);
        (uint256 memberUsdc, uint256 memberMonkey) = (usdc.balanceOf(alice), monkey.balanceOf(alice));
        uint256 id = _challenge();
        vm.warp(block.timestamp + 2 * PERIOD);
        priceVote.resolve(id);
        escrow.claim(challenger);
        uint256 forfeited = PRICE_BOND * 2_000 / 10_000;
        assertEq(spent - usdc.balanceOf(challenger), forfeited, "the round trip costs the forfeit");
        assertEq(usdc.balanceOf(alice), memberUsdc, "the member recovers nothing");
        assertEq(escrow.claimable(alice), 0);
        assertEq(monkey.balanceOf(alice), memberMonkey);
    }

    /// @notice A member can challenge its own quote from a second address and have it upheld. It still wins back only
    /// half its self-bond, because the strike holds the other half for an appeal that stakers decide.
    function test_aMemberThatChallengesItsOwnQuoteWinsBackOnlyHalfItsSelfBond() public {
        // The member's second address is the challenger.
        uint256 memberMonkey = monkey.balanceOf(alice) + monkey.balanceOf(challenger);
        uint256 supply = monkey.totalSupply();
        priceVote.resolve(_upheldVote());
        assertEq(staking.lockedBond(alice), 0, "the whole bond slashed");
        uint256 back = monkey.balanceOf(alice) + monkey.balanceOf(challenger) - memberMonkey;
        assertEq(back, MIN_BOND / 2, "only half of it back");
        assertEq(priceVote.holdOf(1).amount, MIN_BOND / 2, "the other half held");
        assertEq(monkey.totalSupply(), supply);
    }

    /// @notice An upheld strike that pauses the vault keeps gas for its promotion: with less left, the resolution
    /// reverts and changes nothing; with enough, it lands.
    function test_anUpheldStrikeKeepsGasForItsPromotion() public {
        uint256 id = _upheldVote();
        bytes memory resolve = abi.encodeCall(PriceVote.resolve, (id));
        (bool ok, bytes memory reason) = address(priceVote).call{gas: 1_000_000}(resolve);
        assertFalse(ok);
        assertEq(bytes4(reason), PriceVote.PromotionGasShort.selector);
        assertTrue(store.hasCheckpointAt(20), "the refused resolution struck nothing");
        priceVote.resolve{gas: 1_000_000 + priceVote.PROMOTION_GAS()}(id);
        assertFalse(store.hasCheckpointAt(20));
    }

    /// @notice A self-bond slash that fails with no reason, as one starved of gas does, reverts the resolution, while one
    /// the staking contract refuses with a reason leaves the strike to land with nothing slashed.
    function test_aSelfBondSlashThatFailsWithNoReasonRevertsTheResolution() public {
        uint256 id = _upheldVote();
        address member = schedule.turnOf(turn).candidate;
        vm.mockCallRevert(address(staking), abi.encodeWithSelector(staking.slashBond.selector), "");
        vm.expectRevert(abi.encodeWithSelector(PriceVote.BondSlashFailed.selector, id, member));
        priceVote.resolve(id);
        vm.mockCallRevert(address(staking), abi.encodeWithSelector(staking.slashBond.selector), "refused");
        priceVote.resolve(id);
        vm.clearMockedCalls();
        assertFalse(store.hasCheckpointAt(20));
        assertEq(staking.lockedBond(member), MIN_BOND, "nothing slashed");
        assertEq(escrow.claimable(challenger), PRICE_BOND);
    }

    /// @notice A checkpoint that names an assignment which never held office under the checkpoint's epoch names no one:
    /// the store does not check a checkpoint's turn and position against the schedule, so a key holder can sign one that
    /// names another member's assignment, and an upheld vote strikes it with that member's self-bond spared.
    function test_anUpheldVoteOnAnAssignmentThatNeverHeldOfficeUnderItsEpochNamesNoOne() public {
        LogHeads.HeadV2 memory aliceHead = _nextHead();
        // A liveness promotion starts epoch 2, under which alice's assignment binds nothing.
        _lapse();
        schedule.promote();
        assertEq(vault.signerEpoch(), 2);
        assertFalse(logHeads.boundUnder(aliceHead.turn, aliceHead.position, 2));
        _postNaming(20, aliceHead);
        uint256 id = _upheldVoteOnPosted();
        priceVote.resolve(id);
        assertEq(priceVote.challengeOf(id).member, address(0), "no member is named");
        assertEq(staking.lockedBond(alice), MIN_BOND, "her self-bond is unchanged");
        assertFalse(store.hasCheckpointAt(20), "and the strike landed");
        assertEq(vault.signerEpoch(), 3, "promoting past the struck epoch");
    }

    /// @notice Under log heads that follow another vault, no assignment is named, whatever the heads bound.
    function test_anUpheldVoteUnderLogHeadsOfAnotherVaultNamesNoOne() public {
        _postCurrent(20);
        uint256 id = _upheldVoteOnPosted();
        vm.mockCall(address(logHeads), abi.encodeWithSelector(logHeads.vault.selector), abi.encode(address(0xdead)));
        priceVote.resolve(id);
        vm.clearMockedCalls();
        assertEq(priceVote.challengeOf(id).member, address(0), "no member is named");
        assertEq(staking.lockedBond(alice), MIN_BOND, "her self-bond is unchanged");
        assertFalse(store.hasCheckpointAt(20), "and the strike landed");
    }

    /// @notice A forfeit resolved after the vault's exit started is paid to its governance, the timelock that releases
    /// the house remainder, whether or not the exit has settled, and nothing is left in the vault or the escrow.
    function test_aForfeitResolvedAfterTheExitStartedReachesGovernance() public {
        for (uint256 settle; settle < 2; ++settle) {
            setUp();
            _postCurrent(20);
            uint256 id = _challenge();
            _commit(id, silent, PriceVote.Answer.Inside);
            vm.warp(block.timestamp + EXIT_PERIOD);
            vault.startExit(ExitVerifier.ExitTerms(0, 0, 0, 0, 0, 0, new uint64[](0)), new bytes32[](0));
            // The second pass resolves past the claim window, when any claim would settle the exit.
            if (settle == 1) vm.warp(block.timestamp + CLAIM_WINDOW + 1);
            MockUSDC usdc = MockUSDC(address(vault.usdc()));
            (uint256 held, uint256 timelock) = (usdc.balanceOf(address(vault)), usdc.balanceOf(address(governance)));
            priceVote.resolve(id);
            uint256 forfeited = PRICE_BOND * 2_000 / 10_000;
            assertEq(usdc.balanceOf(address(governance)) - timelock, forfeited, "the timelock takes the forfeit");
            assertEq(usdc.balanceOf(address(vault)), held, "the vault takes nothing");
            assertEq(escrow.claimable(address(vault)), 0);
            assertEq(escrow.claimable(address(governance)), 0, "nothing waits in the escrow");
        }
    }

    // ── Helpers ──

    /// @dev Challenges checkpoint 20, with the voter answering outside, warped to the reveal's end.
    function _upheldVoteOnPosted() internal returns (uint256 id) {
        id = _challenge();
        _commit(id, voter, PriceVote.Answer.Outside);
        vm.warp(block.timestamp + PERIOD);
        _reveal(id, voter, PriceVote.Answer.Outside);
        vm.warp(block.timestamp + PERIOD);
    }

    /// @dev Posts checkpoint 20 under the turn's member and challenges it, with the voter answering outside, warped to
    /// the reveal's end.
    function _upheldVote() internal returns (uint256 id) {
        _postCurrent(20);
        id = _challenge();
        _commit(id, voter, PriceVote.Answer.Outside);
        vm.warp(block.timestamp + PERIOD);
        _reveal(id, voter, PriceVote.Answer.Outside);
        vm.warp(block.timestamp + PERIOD);
    }

    function _moreDisputes() internal override returns (address[] memory more) {
        more = new address[](2);
        more[0] = vm.computeCreateAddress(voteDeployer, vm.getNonce(voteDeployer));
        more[1] = vm.computeCreateAddress(otherShareDeployer, vm.getNonce(otherShareDeployer));
    }

    function _vaultHolds() internal override returns (CheckpointHolds) {
        return CheckpointHolds(vm.computeCreateAddress(holdsDeployer, vm.getNonce(holdsDeployer)));
    }

    /// @dev Challenges the quote in the last command of checkpoint 20, in a later Arbitrum block than the stakes.
    function _challenge() internal returns (uint256 id) {
        ARB.setBlockNumber(ARB.arbBlockNumber() + 1);
        PriceVote.Quote memory quote = PriceVote.Quote(20, 1, "coinbase", "97012.25", uint64(block.timestamp), "");
        (uint256 rules, uint256 bond) = (priceVote.rulesVersion(), escrow.bondOf(BondEscrow.Kind.Price));
        vm.prank(challenger);
        id = priceVote.challenge(20, quote, rules, bond);
    }

    function _commit(uint256 id, address account, PriceVote.Answer answer) internal {
        bytes32 commitment = priceVote.commitmentOf(id, account, answer, keccak256(abi.encode(id, account)));
        vm.prank(account);
        priceVote.commit(id, commitment);
    }

    function _reveal(uint256 id, address account, PriceVote.Answer answer) internal {
        vm.prank(account);
        priceVote.reveal(id, answer, keccak256(abi.encode(id, account)));
    }

    /// @dev Posts the first checkpoint, at `seq`, signed by the vault's signer under the turn's current assignment.
    function _postCurrent(uint64 seq) internal {
        _postNaming(seq, _nextHead());
    }

    /// @dev Posts the first checkpoint, at `seq`, signed by the vault's signer, naming `head`'s assignment.
    function _postNaming(uint64 seq, LogHeads.HeadV2 memory head) internal {
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, seq, keccak256("root"));
        (c.turn, c.position, c.release, c.generation) = (head.turn, head.position, head.release, head.generation);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(_signerKey(), checkpointDigestOf(address(vault), c));
        store.postCheckpoint(c, abi.encodePacked(r, s, v), UNCHECKED_PQ);
    }
}
