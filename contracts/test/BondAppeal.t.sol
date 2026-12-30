// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";

import {BondAppeal} from "../src/BondAppeal.sol";
import {BondEscrow} from "../src/BondEscrow.sol";
import {BondHoldStore} from "../src/BondHolds.sol";
import {CheckpointHolds} from "../src/CheckpointHolds.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {LogHeads} from "../src/LogHeads.sol";
import {PriceVote} from "../src/PriceVote.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {LivenessTest} from "./helpers/LivenessTest.sol";
import {checkpointDigestOf, nextCheckpoint} from "./helpers/CheckpointSigning.sol";
import {BOND_BURN_BPS} from "./helpers/BondBurnTerms.sol";

/// Appeals of the held half of a slashed self-bond. An upheld price challenge slashes alice's whole self-bond, pays
/// the challenger half of it and holds the other half in the price vote. Alice appeals within the appeal period with
/// the escrow's price bond, and MONKEY stakers commit and reveal. An upheld appeal returns the held half and the bond
/// to her. A rejected one burns the held half and pays the bond to its rejecting voters. One without quorum burns the
/// held half and pays the bond to the vault. A hold that no one appeals is burned once the period ends.
contract BondAppealTest is LivenessTest {
    uint256 internal constant PRICE_BOND = 25_000e6;
    uint64 internal constant PERIOD = 1 hours;
    uint64 internal constant APPEAL_PERIOD = 7 days;
    uint16 internal constant APPEAL_QUORUM_BPS = 2_000;

    address internal holdsDeployer = makeAddr("holds deployer");
    address internal voteDeployer = makeAddr("price vote deployer");
    address internal appealDeployer = makeAddr("appeal deployer");
    address internal replacementDeployer = makeAddr("replacement appeal deployer");
    address internal challenger = makeAddr("challenger");
    address internal voter = makeAddr("voter");
    address internal minor = makeAddr("minor voter");

    CheckpointStore internal store;
    BondEscrow internal escrow;
    PriceVote internal priceVote;
    BondAppeal internal appeals;
    /// @dev A second appeal contract over the same price vote, which the timelock adds as a replacement.
    BondAppeal internal replacement;
    MockUSDC internal usdc;

    function setUp() public {
        _deployLiveness();
        store = vault.checkpointStore();
        vm.prank(holdsDeployer);
        new CheckpointHolds(vault);
        usdc = MockUSDC(address(vault.usdc()));
        escrow = new BondEscrow(usdc, address(vault), 5_000e6, PRICE_BOND, 25_000e6, 2_000, 8, 30 days);
        PriceVote.Rules memory rules;
        rules.window = 30;
        rules.toleranceBps = [uint16(5), 10, 10, 10, 10, 10, 10, 15];
        vm.prank(voteDeployer);
        priceVote = new PriceVote(
            vault,
            escrow,
            PriceVote.Terms(PERIOD, PERIOD, APPEAL_QUORUM_BPS, 1_000),
            PriceVote.RuleBounds(1, 300, 500),
            rules,
            BOND_BURN_BPS
        );
        vm.prank(appealDeployer);
        appeals = new BondAppeal(vault, priceVote, APPEAL_PERIOD);
        vm.prank(replacementDeployer);
        replacement = new BondAppeal(vault, priceVote, APPEAL_PERIOD);
        usdc.mint(challenger, 10 * PRICE_BOND);
        vm.prank(challenger);
        usdc.approve(address(priceVote), type(uint256).max);
        usdc.mint(alice, 10 * PRICE_BOND);
        vm.startPrank(alice);
        usdc.approve(address(appeals), type(uint256).max);
        usdc.approve(address(replacement), type(uint256).max);
        vm.stopPrank();
        _stake(voter, 1_000_000e18);
        _stake(minor, 100_000e18);
        _startTurn();
        // Alice takes the turn. Her first head binds her assignment under the vault's first epoch.
        _beat();
    }

    // ── Construction ──

    function test_theTermsAreThePriceVotesAndTheAppealPeriodIsBounded() public {
        BondAppeal.Terms memory terms = appeals.terms();
        assertEq(terms.appealPeriod, APPEAL_PERIOD);
        PriceVote.Terms memory voting = priceVote.terms();
        assertEq(terms.commitPeriod, voting.commit, "the price vote's commit window");
        assertEq(terms.revealPeriod, voting.reveal, "and reveal window");
        assertEq(terms.quorumBps, voting.quorumBps, "its quorum");
        assertEq(terms.slashBps, voting.slashBps, "its slash");
        assertEq(appeals.UNREVEALED_SLASH_BPS(), priceVote.UNREVEALED_SLASH_BPS(), "its slash of a silent voter");
        assertEq(address(appeals.escrow()), address(escrow), "its escrow");
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.InvalidAppealPeriod.selector, uint64(1 days - 1)));
        new BondAppeal(vault, priceVote, 1 days - 1);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.InvalidAppealPeriod.selector, uint64(30 days + 1)));
        new BondAppeal(vault, priceVote, 30 days + 1);
        vm.mockCall(address(priceVote), abi.encodeWithSignature("vault()"), abi.encode(address(1)));
        vm.expectRevert(BondAppeal.WrongVault.selector);
        new BondAppeal(vault, priceVote, APPEAL_PERIOD);
    }

    // ── The hold ──

    function test_anUpheldChallengeHoldsHalfTheBondAndPaysTheChallengerTheRest() public {
        uint256 supply = monkey.totalSupply();
        _strike();
        BondHoldStore.Hold memory h = priceVote.holdOf(1);
        assertEq(h.member, alice);
        assertEq(h.epoch, 1);
        assertEq(h.amount, MIN_BOND / 2);
        assertEq(h.heldAt, block.timestamp);
        assertFalse(h.released);
        assertEq(priceVote.holdCount(), 1);
        assertEq(monkey.balanceOf(address(priceVote)), MIN_BOND / 2, "the held half");
        assertEq(monkey.balanceOf(challenger), MIN_BOND / 2, "the challenger's half, paid at once");
        assertEq(monkey.totalSupply(), supply, "nothing burned yet");
    }

    function test_onlyADisputeContractTheVaultNamesReleasesOrAppealsAHold() public {
        _strike();
        vm.expectRevert(abi.encodeWithSelector(BondHoldStore.NotDisputeContract.selector, alice));
        vm.prank(alice);
        priceVote.releaseHold(1, alice);
        vm.expectRevert(abi.encodeWithSelector(BondHoldStore.NotDisputeContract.selector, alice));
        vm.prank(alice);
        priceVote.appealHold(1);
        vm.expectRevert(abi.encodeWithSelector(BondHoldStore.UnknownHold.selector, 2));
        vm.prank(address(replacement));
        priceVote.appealHold(2);
        assertEq(priceVote.appealedBy(1), address(0), "no appeal open");
    }

    // ── Two appeal contracts ──

    /// Alice appeals in the first appeal contract an hour before the appeal period ends, so the vote runs past it.
    /// The first contract records itself on the hold. While it decides the appeal, the replacement can neither appeal
    /// the hold nor burn it as unappealed. The first contract then resolves the appeal and returns the held half.
    function test_aReplacementAppealContractCannotTakeAHoldTheFirstIsDeciding() public {
        _strike();
        uint256 closesAt = block.timestamp + APPEAL_PERIOD;
        vm.warp(closesAt - 1 hours);
        ARB.setBlockNumber(ARB.arbBlockNumber() + 1);
        vm.prank(alice);
        uint256 id = appeals.appeal(address(priceVote), 1, BondAppeal.Grounds.VendorError, PRICE_BOND);
        assertEq(priceVote.appealedBy(1), address(appeals), "the first contract hears the appeal");
        bytes memory elsewhere = abi.encodeWithSelector(BondHoldStore.AppealedElsewhere.selector, 1, address(appeals));
        vm.expectRevert(elsewhere);
        vm.prank(alice);
        replacement.appeal(address(priceVote), 1, BondAppeal.Grounds.ReleaseBug, PRICE_BOND);
        _commit(id, voter, BondAppeal.Answer.Uphold);
        // The commit period ends with the appeal period, and the vote's reveal period runs an hour past it.
        vm.warp(closesAt);
        vm.expectRevert(elsewhere);
        replacement.burnUnappealed(address(priceVote), 1);
        _reveal(id, voter, BondAppeal.Answer.Uphold);
        vm.warp(block.timestamp + PERIOD);
        uint256 before = monkey.balanceOf(alice);
        appeals.resolve(id);
        assertEq(monkey.balanceOf(alice) - before, MIN_BOND / 2, "the held half back");
        appeals.claimBond(id);
        appeals.settle(id, voter);
        assertEq(usdc.balanceOf(address(replacement)), 0, "the replacement took no bond");
    }

    /// A hold that no contract has appealed is burned by whichever appeal contract is called once the period ends.
    /// The first contract then finds it released.
    function test_aHoldNoContractAppealedIsBurnedByEitherOnceThePeriodEnds() public {
        _strike();
        vm.warp(block.timestamp + APPEAL_PERIOD);
        uint256 supply = monkey.totalSupply();
        replacement.burnUnappealed(address(priceVote), 1);
        assertEq(supply - monkey.totalSupply(), MIN_BOND / 2, "the held half burned");
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.HoldReleased.selector, address(priceVote), 1));
        appeals.burnUnappealed(address(priceVote), 1);
        vm.expectRevert(abi.encodeWithSelector(BondHoldStore.AlreadyReleased.selector, 1));
        vm.prank(address(appeals));
        priceVote.appealHold(1);
    }

    // ── Appeals ──

    function test_anUpheldAppealReturnsTheHeldHalfAndTheBondToTheMember() public {
        _strike();
        uint256 id = _appeal();
        uint256 monkeyBefore = monkey.balanceOf(alice);
        uint256 usdcBefore = usdc.balanceOf(alice);
        _vote(id, voter, BondAppeal.Answer.Uphold);
        vm.expectEmit(address(appeals));
        emit BondAppeal.Resolved(id, BondAppeal.Status.Upheld, 1_000_000e18, 0, 1_000_000e18);
        appeals.resolve(id);
        assertEq(monkey.balanceOf(alice) - monkeyBefore, MIN_BOND / 2, "the held half back");
        // With no losing voter, the upholding voter has nothing to claim.
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.NothingToClaim.selector, id, voter));
        vm.prank(voter);
        appeals.claim(id);
        appeals.claimBond(id);
        assertEq(usdc.balanceOf(alice) - usdcBefore, PRICE_BOND, "and the bond, claimed");
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.AlreadyClaimed.selector, id, alice));
        appeals.claimBond(id);
        assertTrue(priceVote.holdOf(1).released);
        assertEq(monkey.balanceOf(challenger), MIN_BOND / 2, "the challenger keeps its half");
        assertFalse(store.hasCheckpointAt(20), "the strike stands");
    }

    function test_aRejectedAppealBurnsTheHeldHalfAndPaysTheBondToItsRejectingVoters() public {
        _strike();
        uint256 id = _appeal();
        uint256 supply = monkey.totalSupply();
        _vote(id, voter, BondAppeal.Answer.Reject);
        appeals.resolve(id);
        assertEq(supply - monkey.totalSupply(), MIN_BOND / 2, "the held half burned");
        assertEq(appeals.appealDetails(id).payoutWeight, 1_000_000e18);
        vm.prank(voter);
        appeals.claim(id);
        assertEq(usdc.balanceOf(voter), PRICE_BOND, "the only rejecting voter takes the bond");
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.NothingToClaim.selector, id, voter));
        vm.prank(voter);
        appeals.claim(id);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.NotResolved.selector, id));
        appeals.claimBond(id);
        assertEq(monkey.balanceOf(challenger), MIN_BOND / 2, "the challenger keeps its half");
    }

    function test_rejectingVotersShareTheBondByWeight() public {
        _strike();
        uint256 id = _appeal();
        _commit(id, voter, BondAppeal.Answer.Reject);
        _commit(id, minor, BondAppeal.Answer.Reject);
        vm.warp(block.timestamp + PERIOD);
        _reveal(id, voter, BondAppeal.Answer.Reject);
        _reveal(id, minor, BondAppeal.Answer.Reject);
        vm.warp(block.timestamp + PERIOD);
        appeals.resolve(id);
        vm.prank(voter);
        appeals.claim(id);
        vm.prank(minor);
        appeals.claim(id);
        assertEq(usdc.balanceOf(voter), PRICE_BOND * 10 / 11);
        assertEq(usdc.balanceOf(minor), PRICE_BOND / 11);
    }

    function test_anAppealWithoutQuorumBurnsTheHeldHalfAndPaysTheBondToTheVault() public {
        _strike();
        uint256 id = _appeal();
        uint256 supply = monkey.totalSupply();
        uint256 house = usdc.balanceOf(address(vault));
        // The minor voter alone holds less than the quorum's share of the weight.
        _vote(id, minor, BondAppeal.Answer.Uphold);
        appeals.resolve(id);
        assertEq(uint8(appeals.appealDetails(id).status), uint8(BondAppeal.Status.NoQuorum));
        assertEq(supply - monkey.totalSupply(), MIN_BOND / 2, "the held half burned");
        assertEq(usdc.balanceOf(address(vault)) - house, PRICE_BOND, "the bond to the vault as house capital");
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.NotPayee.selector, id, minor));
        vm.prank(minor);
        appeals.claim(id);
        assertEq(monkey.balanceOf(challenger), MIN_BOND / 2, "the challenger keeps its half");
    }

    function test_aCommitmentReservesTheSlashOfItsWeight() public {
        _strike();
        uint256 id = _appeal();
        uint256 before = staking.reserved(minor);
        _commit(id, minor, BondAppeal.Answer.Uphold);
        BondAppeal.Vote memory v = appeals.voteOf(id, minor);
        assertEq(v.counted, 100_000e18, "the whole weight counted");
        assertEq(v.reserved, 10_000e18, "a tenth of it reserved");
        assertEq(staking.reserved(minor) - before, 10_000e18);
        assertEq(staking.reservations(address(appeals), minor), 10_000e18);
    }

    function test_anUpheldAppealSlashesItsRejectingVotersToItsUpholdingOnes() public {
        address peer = makeAddr("peer voter");
        _stake(peer, 1_000_000e18);
        _strike();
        uint256 id = _appeal();
        _commit(id, voter, BondAppeal.Answer.Uphold);
        _commit(id, peer, BondAppeal.Answer.Uphold);
        _commit(id, minor, BondAppeal.Answer.Reject);
        vm.warp(block.timestamp + PERIOD);
        _reveal(id, voter, BondAppeal.Answer.Uphold);
        _reveal(id, peer, BondAppeal.Answer.Uphold);
        _reveal(id, minor, BondAppeal.Answer.Reject);
        vm.warp(block.timestamp + PERIOD);
        appeals.resolve(id);
        uint256 stake = staking.stakes(minor);
        appeals.settle(id, minor);
        assertEq(stake - staking.stakes(minor), 10_000e18, "the losing voter loses a tenth of its weight");
        assertEq(appeals.appealDetails(id).pool, 10_000e18);
        assertEq(staking.reservations(address(appeals), minor), 0, "and its reservation is released");
        vm.prank(voter);
        appeals.claim(id);
        vm.prank(peer);
        appeals.claim(id);
        assertEq(monkey.balanceOf(voter), 5_000e18, "the upholding voters share the slash by weight");
        assertEq(monkey.balanceOf(peer), 5_000e18);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.NotPayee.selector, id, minor));
        vm.prank(minor);
        appeals.claim(id);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.AlreadySettled.selector, id, minor));
        appeals.settle(id, minor);
    }

    function test_aRejectedAppealSlashesItsUpholdingVotersAndASilentOne() public {
        _strike();
        uint256 id = _appeal();
        _commit(id, voter, BondAppeal.Answer.Reject);
        _commit(id, minor, BondAppeal.Answer.Uphold);
        address silent = makeAddr("silent appeal voter");
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.NotResolved.selector, id));
        appeals.settle(id, minor);
        vm.warp(block.timestamp + PERIOD);
        _reveal(id, voter, BondAppeal.Answer.Reject);
        vm.warp(block.timestamp + PERIOD);
        appeals.resolve(id);
        // The minor voter committed and never revealed. A silent commitment loses a hundredth of its weight.
        appeals.settle(id, minor);
        assertEq(appeals.voteOf(id, minor).slashed, 1_000e18);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.NotCommitted.selector, id, silent));
        appeals.settle(id, silent);
        vm.prank(voter);
        appeals.claim(id);
        assertEq(monkey.balanceOf(voter), 1_000e18, "the rejecting voter takes the slash");
        assertEq(usdc.balanceOf(voter), PRICE_BOND, "and the bond");
    }

    /// The minor voter reveals an answer to uphold the appeal. The voter and the peer voter reveal answers to reject
    /// the appeal, and the appeal is rejected with quorum. Settling the minor voter's commitment slashes a tenth of its
    /// counted weight. The two rejecting voters share the slashed MONKEY and the bond by counted weight, one part to
    /// three.
    function test_aRejectedAppealSlashesItsRevealedUpholdingVotersToItsRejectingOnes() public {
        address peer = makeAddr("peer voter");
        _stake(peer, 3_000_000e18);
        _strike();
        uint256 id = _appeal();
        _commit(id, voter, BondAppeal.Answer.Reject);
        _commit(id, peer, BondAppeal.Answer.Reject);
        _commit(id, minor, BondAppeal.Answer.Uphold);
        vm.warp(block.timestamp + PERIOD);
        _reveal(id, voter, BondAppeal.Answer.Reject);
        _reveal(id, peer, BondAppeal.Answer.Reject);
        _reveal(id, minor, BondAppeal.Answer.Uphold);
        vm.warp(block.timestamp + PERIOD);
        appeals.resolve(id);
        assertEq(uint8(appeals.appealDetails(id).status), uint8(BondAppeal.Status.Rejected));
        uint256 stake = staking.stakes(minor);
        appeals.settle(id, minor);
        assertEq(stake - staking.stakes(minor), 10_000e18, "the upholding voter loses a tenth of its weight");
        assertEq(appeals.voteOf(id, minor).slashed, 10_000e18);
        assertEq(appeals.appealDetails(id).pool, 10_000e18);
        assertEq(staking.reservations(address(appeals), minor), 0, "and its reservation is released");
        vm.prank(voter);
        appeals.claim(id);
        vm.prank(peer);
        appeals.claim(id);
        assertEq(monkey.balanceOf(voter), 2_500e18, "the rejecting voters share the slash by weight");
        assertEq(monkey.balanceOf(peer), 7_500e18);
        assertEq(usdc.balanceOf(voter), PRICE_BOND / 4, "and the bond");
        assertEq(usdc.balanceOf(peer), PRICE_BOND * 3 / 4);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.NotPayee.selector, id, minor));
        vm.prank(minor);
        appeals.claim(id);
    }

    function test_aVoteWithoutQuorumPaysNoVoterAndKeepsItsSlashes() public {
        _strike();
        uint256 id = _appeal();
        _commit(id, minor, BondAppeal.Answer.Uphold);
        vm.warp(block.timestamp + 2 * PERIOD);
        appeals.resolve(id);
        assertEq(uint8(appeals.appealDetails(id).status), uint8(BondAppeal.Status.NoQuorum));
        uint256 kept = monkey.balanceOf(address(appeals));
        appeals.settle(id, minor);
        assertEq(appeals.voteOf(id, minor).slashed, 1_000e18, "the silent commitment slashed");
        assertEq(monkey.balanceOf(address(appeals)) - kept, 1_000e18, "and kept here");
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.NotPayee.selector, id, minor));
        vm.prank(minor);
        appeals.claim(id);
    }

    function test_aCommitmentNeedsStakeThatNoOtherReservationHolds() public {
        _strike();
        uint256 id = _appeal();
        // Another dispute contract holds all of the minor voter's stake.
        vm.mockCall(
            address(staking),
            abi.encodeWithSelector(staking.reserve.selector, minor, uint256(10_000e18)),
            abi.encode(uint256(0))
        );
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.NoWeight.selector, id, minor));
        vm.prank(minor);
        appeals.commit(id, bytes32(0));
    }

    function test_aHoldNoOneAppealsIsBurnedOnceThePeriodEnds() public {
        _strike();
        uint256 closesAt = block.timestamp + APPEAL_PERIOD;
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.AppealOpen.selector, address(priceVote), 1, closesAt));
        appeals.burnUnappealed(address(priceVote), 1);
        vm.warp(closesAt);
        uint256 supply = monkey.totalSupply();
        appeals.burnUnappealed(address(priceVote), 1);
        assertEq(supply - monkey.totalSupply(), MIN_BOND / 2);
        assertEq(monkey.balanceOf(challenger), MIN_BOND / 2, "the challenger keeps its half");
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.HoldReleased.selector, address(priceVote), 1));
        appeals.burnUnappealed(address(priceVote), 1);
    }

    function test_anAppealAfterThePeriodIsRejected() public {
        _strike();
        uint256 closesAt = block.timestamp + APPEAL_PERIOD;
        vm.warp(closesAt);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.AppealClosed.selector, address(priceVote), 1, closesAt));
        vm.prank(alice);
        appeals.appeal(address(priceVote), 1, BondAppeal.Grounds.VendorError, PRICE_BOND);
    }

    function test_aSecondAppealOfTheSameHoldIsRejected() public {
        _strike();
        uint256 id = _appeal();
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.AlreadyAppealed.selector, address(priceVote), 1, id));
        vm.prank(alice);
        appeals.appeal(address(priceVote), 1, BondAppeal.Grounds.ReleaseBug, PRICE_BOND);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.AlreadyAppealed.selector, address(priceVote), 1, id));
        appeals.burnUnappealed(address(priceVote), 1);
    }

    function test_onlyTheMemberAppealsAndOnlyAHoldOfADisputeContract() public {
        _strike();
        vm.warp(block.timestamp + 1);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.NotMember.selector, challenger, alice));
        vm.prank(challenger);
        appeals.appeal(address(priceVote), 1, BondAppeal.Grounds.VendorError, PRICE_BOND);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.NotDisputeContract.selector, address(this)));
        vm.prank(alice);
        appeals.appeal(address(this), 1, BondAppeal.Grounds.VendorError, PRICE_BOND);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.UnknownHold.selector, address(priceVote), 2));
        vm.prank(alice);
        appeals.appeal(address(priceVote), 2, BondAppeal.Grounds.VendorError, PRICE_BOND);
        // The appeal contract itself holds nothing, so a dispute contract like it has no hold to read.
        vm.expectRevert();
        vm.prank(alice);
        appeals.appeal(address(appeals), 1, BondAppeal.Grounds.VendorError, PRICE_BOND);
        vm.expectRevert(BondAppeal.InvalidGrounds.selector);
        vm.prank(alice);
        appeals.appeal(address(priceVote), 1, BondAppeal.Grounds.None, PRICE_BOND);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.BondAboveMax.selector, PRICE_BOND, PRICE_BOND - 1));
        vm.prank(alice);
        appeals.appeal(address(priceVote), 1, BondAppeal.Grounds.VendorError, PRICE_BOND - 1);
    }

    function test_aVoteNeedsWeightAtTheBlockBeforeTheAppeal() public {
        _strike();
        uint256 id = _appeal();
        address late = makeAddr("late staker");
        _stake(late, 1_000e18);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.NoWeight.selector, id, late));
        vm.prank(late);
        appeals.commit(id, bytes32(0));
    }

    function test_anAppealInTheHoldsOwnSecondIsRejected() public {
        _strike();
        ARB.setBlockNumber(ARB.arbBlockNumber() + 1);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.AppealTooSoon.selector, address(priceVote), 1));
        vm.prank(alice);
        appeals.appeal(address(priceVote), 1, BondAppeal.Grounds.VendorError, PRICE_BOND);
        vm.warp(block.timestamp + 1);
        vm.prank(alice);
        appeals.appeal(address(priceVote), 1, BondAppeal.Grounds.VendorError, PRICE_BOND);
    }

    function test_anAppealOfABurnedHoldIsRejected() public {
        _strike();
        vm.warp(block.timestamp + APPEAL_PERIOD);
        appeals.burnUnappealed(address(priceVote), 1);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.HoldReleased.selector, address(priceVote), 1));
        vm.prank(alice);
        appeals.appeal(address(priceVote), 1, BondAppeal.Grounds.VendorError, PRICE_BOND);
    }

    function test_anAppealNeedsARegistry() public {
        _strike();
        vm.warp(block.timestamp + 1);
        vm.mockCall(address(vault), abi.encodeWithSignature("registry()"), abi.encode(address(0)));
        vm.expectRevert(BondAppeal.NoRegistry.selector);
        vm.prank(alice);
        appeals.appeal(address(priceVote), 1, BondAppeal.Grounds.VendorError, PRICE_BOND);
    }

    function test_theVoteRejectsCallsOutOfTurn() public {
        _strike();
        uint256 id = _appeal();
        bytes32 salt = keccak256(abi.encode(id, voter));
        _commit(id, voter, BondAppeal.Answer.Uphold);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.AlreadyCommitted.selector, id, voter));
        vm.prank(voter);
        appeals.commit(id, bytes32(0));
        uint64 commitEnds = appeals.appealDetails(id).commitEnds;
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.RevealNotOpen.selector, id, commitEnds));
        vm.prank(voter);
        appeals.reveal(id, BondAppeal.Answer.Uphold, salt);
        vm.warp(commitEnds);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.CommitClosed.selector, id));
        vm.prank(minor);
        appeals.commit(id, bytes32(0));
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.NotCommitted.selector, id, minor));
        vm.prank(minor);
        appeals.reveal(id, BondAppeal.Answer.Uphold, salt);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.CommitmentMismatch.selector, id, voter));
        vm.prank(voter);
        appeals.reveal(id, BondAppeal.Answer.Reject, salt);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.CommitmentMismatch.selector, id, voter));
        vm.prank(voter);
        appeals.reveal(id, BondAppeal.Answer.None, salt);
        vm.prank(voter);
        appeals.reveal(id, BondAppeal.Answer.Uphold, salt);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.AlreadyRevealed.selector, id, voter));
        vm.prank(voter);
        appeals.reveal(id, BondAppeal.Answer.Uphold, salt);
        uint64 revealEnds = appeals.appealDetails(id).revealEnds;
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.RevealNotEnded.selector, id, revealEnds));
        appeals.resolve(id);
        vm.warp(revealEnds);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.RevealClosed.selector, id));
        vm.prank(voter);
        appeals.reveal(id, BondAppeal.Answer.Uphold, salt);
        appeals.resolve(id);
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.NotOpen.selector, id));
        appeals.resolve(id);
        BondAppeal.Appeal memory a = appeals.appealDetails(id);
        assertEq(uint8(a.status), uint8(BondAppeal.Status.Upheld));
        assertEq(a.uphold, 1_000_000e18, "the tally counted the reveal once");
        assertEq(a.revealed, 1_000_000e18);
    }

    function test_aTiedVoteRejectsTheAppealAndPaysOnlyItsRejectingVoters() public {
        address peer = makeAddr("peer voter");
        _stake(peer, 1_000_000e18);
        _strike();
        uint256 id = _appeal();
        _commit(id, voter, BondAppeal.Answer.Uphold);
        _commit(id, peer, BondAppeal.Answer.Reject);
        vm.warp(block.timestamp + PERIOD);
        _reveal(id, voter, BondAppeal.Answer.Uphold);
        _reveal(id, peer, BondAppeal.Answer.Reject);
        vm.warp(block.timestamp + PERIOD);
        appeals.resolve(id);
        assertEq(uint8(appeals.appealDetails(id).status), uint8(BondAppeal.Status.Rejected), "half is not a majority");
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.NotPayee.selector, id, voter));
        vm.prank(voter);
        appeals.claim(id);
        vm.prank(peer);
        appeals.claim(id);
        assertEq(usdc.balanceOf(peer), PRICE_BOND, "the rejecting voter takes the bond");
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.NotPayee.selector, id, alice));
        vm.prank(alice);
        appeals.claim(id);
    }

    function test_aVoteExactlyAtQuorumHasQuorum() public {
        _strike();
        // A voter alone holds a quarter of the rest of the weight. That is exactly a fifth of the whole, the quorum.
        ARB.setBlockNumber(ARB.arbBlockNumber() + 1);
        uint256 rest = staking.totalWeightAt(ARB.arbBlockNumber() - 1);
        assertEq(rest % 4, 0);
        address exact = makeAddr("voter at quorum");
        uint256 snapshot = vm.snapshotState();
        _stake(exact, rest / 4);
        uint256 id = _appeal();
        assertEq(appeals.appealDetails(id).totalWeight, rest + rest / 4);
        _vote(id, exact, BondAppeal.Answer.Uphold);
        appeals.resolve(id);
        assertEq(uint8(appeals.appealDetails(id).status), uint8(BondAppeal.Status.Upheld), "at quorum");
        vm.revertToState(snapshot);
        _stake(exact, rest / 4 - 4);
        id = _appeal();
        _vote(id, exact, BondAppeal.Answer.Uphold);
        appeals.resolve(id);
        assertEq(uint8(appeals.appealDetails(id).status), uint8(BondAppeal.Status.NoQuorum), "just under it");
    }

    function test_aQuorumlessBondGoesToGovernanceOnceTheExitHasStarted() public {
        _strike();
        uint256 id = _appeal();
        _vote(id, minor, BondAppeal.Answer.Uphold);
        vm.mockCall(address(vault), abi.encodeWithSignature("exitStartedAt()"), abi.encode(uint64(1)));
        address governance = address(vault.governance());
        (uint256 before, uint256 house) = (usdc.balanceOf(governance), usdc.balanceOf(address(vault)));
        appeals.resolve(id);
        assertEq(usdc.balanceOf(governance) - before, PRICE_BOND, "the bond to governance");
        assertEq(usdc.balanceOf(address(vault)), house, "none to the vault");
    }

    function test_aTransferOfAnotherAmountIsRejected() public {
        _strike();
        vm.warp(block.timestamp + 1);
        ARB.setBlockNumber(ARB.arbBlockNumber() + 1);
        // The mock stands for a token that keeps a fee. The appeal contract's balance does not move by the bond.
        vm.mockCall(address(usdc), abi.encodeCall(IERC20.balanceOf, (address(appeals))), abi.encode(uint256(7)));
        vm.expectRevert(BondAppeal.InexactTransfer.selector);
        vm.prank(alice);
        appeals.appeal(address(priceVote), 1, BondAppeal.Grounds.VendorError, PRICE_BOND);
        vm.clearMockedCalls();
        uint256 id = _appeal();
        _vote(id, voter, BondAppeal.Answer.Uphold);
        appeals.resolve(id);
        vm.mockCall(address(usdc), abi.encodeCall(IERC20.balanceOf, (alice)), abi.encode(uint256(7)));
        vm.expectRevert(BondAppeal.InexactTransfer.selector);
        appeals.claimBond(id);
    }

    function test_anAppealNoOneVotesOnBurnsTheHeldHalfAndPaysTheHouse() public {
        _strike();
        uint256 id = _appeal();
        vm.warp(block.timestamp + 2 * PERIOD);
        (uint256 supply, uint256 house) = (monkey.totalSupply(), usdc.balanceOf(address(vault)));
        appeals.resolve(id);
        assertEq(uint8(appeals.appealDetails(id).status), uint8(BondAppeal.Status.NoQuorum), "no weight revealed");
        assertEq(supply - monkey.totalSupply(), MIN_BOND / 2, "the held half burned");
        assertEq(usdc.balanceOf(address(vault)) - house, PRICE_BOND, "the bond to the house");
        assertEq(appeals.houseOwed(), 0);
    }

    function test_anAppealWithNoTotalWeightHasNoQuorum() public {
        _strike();
        // The mock gives the snapshot no weight at all. With nothing revealed, the vote still has no quorum.
        vm.mockCall(address(staking), abi.encodeWithSelector(staking.totalWeightAt.selector), abi.encode(uint256(0)));
        uint256 id = _appeal();
        vm.clearMockedCalls();
        assertEq(appeals.appealDetails(id).totalWeight, 0);
        vm.warp(block.timestamp + 2 * PERIOD);
        appeals.resolve(id);
        assertEq(uint8(appeals.appealDetails(id).status), uint8(BondAppeal.Status.NoQuorum));
        vm.expectRevert(abi.encodeWithSelector(BondAppeal.NotPayee.selector, id, voter));
        vm.prank(voter);
        appeals.claim(id);
    }

    function test_aHousePaymentThatFailsLeavesTheBondOwedAndTheHoldBurned() public {
        _strike();
        uint256 id = _appeal();
        vm.warp(block.timestamp + 2 * PERIOD);
        uint256 supply = monkey.totalSupply();
        // The mock stands for a token that refuses transfers to the vault.
        vm.mockCallRevert(
            address(usdc), abi.encodeWithSelector(usdc.transfer.selector, address(vault), PRICE_BOND), "refused"
        );
        appeals.resolve(id);
        assertEq(uint8(appeals.appealDetails(id).status), uint8(BondAppeal.Status.NoQuorum));
        assertEq(supply - monkey.totalSupply(), MIN_BOND / 2, "the held half burned all the same");
        assertEq(appeals.houseOwed(), PRICE_BOND, "the bond owed");
        vm.expectRevert("refused");
        appeals.payHouse();
        vm.clearMockedCalls();
        uint256 house = usdc.balanceOf(address(vault));
        appeals.payHouse();
        assertEq(usdc.balanceOf(address(vault)) - house, PRICE_BOND, "paid once the token takes it");
        assertEq(appeals.houseOwed(), 0);
    }

    function test_aPaymentThatTakesMoreFromTheContractIsRejected() public {
        _strike();
        uint256 id = _appeal();
        _vote(id, voter, BondAppeal.Answer.Reject);
        appeals.resolve(id);
        // The contract also holds another appeal's bond.
        usdc.mint(address(appeals), PRICE_BOND);
        uint256 held = usdc.balanceOf(address(appeals));
        // The mocks stand for a token that takes a fee from the sender. The contract's balance falls by one base unit
        // more than the claim.
        bytes[] memory balances = new bytes[](2);
        (balances[0], balances[1]) = (abi.encode(held), abi.encode(held - PRICE_BOND - 1));
        vm.mockCalls(address(usdc), abi.encodeCall(IERC20.balanceOf, (address(appeals))), balances);
        vm.expectRevert(BondAppeal.InexactTransfer.selector);
        vm.prank(voter);
        appeals.claim(id);
        vm.clearMockedCalls();
        assertEq(usdc.balanceOf(address(appeals)), held, "both bonds kept");
        vm.prank(voter);
        appeals.claim(id);
        assertEq(usdc.balanceOf(voter), PRICE_BOND, "the claim stays whole until it pays exactly");
        assertEq(usdc.balanceOf(address(appeals)), PRICE_BOND, "the other bond untouched");
    }

    // ── Helpers ──

    /// @dev Posts checkpoint 20 under alice's assignment, has the voter uphold a challenge of it, and resolves it, so
    /// the price vote holds half of alice's self-bond as hold 1.
    function _strike() internal {
        CheckpointStore.Checkpoint memory c = nextCheckpoint(vault, 20, keccak256("root"));
        LogHeads.HeadV2 memory head = _nextHead();
        (c.turn, c.position, c.release, c.generation) = (head.turn, head.position, head.release, head.generation);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(_signerKey(), checkpointDigestOf(address(vault), c));
        store.postCheckpoint(c, abi.encodePacked(r, s, v), UNCHECKED_PQ);
        ARB.setBlockNumber(ARB.arbBlockNumber() + 1);
        PriceVote.Quote memory quote = PriceVote.Quote(20, 1, "coinbase", "97012.25", uint64(block.timestamp), "");
        (uint256 rules, uint256 bond) = (priceVote.rulesVersion(), escrow.bondOf(BondEscrow.Kind.Price));
        vm.prank(challenger);
        uint256 id = priceVote.challenge(20, quote, rules, bond);
        bytes32 commitment =
            priceVote.commitmentOf(id, voter, PriceVote.Answer.Outside, keccak256(abi.encode(id, voter)));
        vm.prank(voter);
        priceVote.commit(id, commitment);
        vm.warp(block.timestamp + PERIOD);
        vm.prank(voter);
        priceVote.reveal(id, PriceVote.Answer.Outside, keccak256(abi.encode(id, voter)));
        vm.warp(block.timestamp + PERIOD);
        priceVote.resolve(id);
    }

    /// @dev Alice appeals hold 1, a second after the hold and in a later Arbitrum block than the stakes.
    function _appeal() internal returns (uint256 id) {
        vm.warp(block.timestamp + 1);
        ARB.setBlockNumber(ARB.arbBlockNumber() + 1);
        vm.prank(alice);
        id = appeals.appeal(address(priceVote), 1, BondAppeal.Grounds.VendorError, PRICE_BOND);
    }

    /// @dev `account` commits and reveals `answer` in appeal `id`, warped to the end of its reveal period.
    function _vote(uint256 id, address account, BondAppeal.Answer answer) internal {
        _commit(id, account, answer);
        vm.warp(block.timestamp + PERIOD);
        _reveal(id, account, answer);
        vm.warp(block.timestamp + PERIOD);
    }

    function _commit(uint256 id, address account, BondAppeal.Answer answer) internal {
        bytes32 commitment = appeals.commitmentOf(id, account, answer, keccak256(abi.encode(id, account)));
        vm.prank(account);
        appeals.commit(id, commitment);
    }

    function _reveal(uint256 id, address account, BondAppeal.Answer answer) internal {
        vm.prank(account);
        appeals.reveal(id, answer, keccak256(abi.encode(id, account)));
    }

    function _moreDisputes() internal override returns (address[] memory more) {
        more = new address[](3);
        more[0] = vm.computeCreateAddress(voteDeployer, vm.getNonce(voteDeployer));
        more[1] = vm.computeCreateAddress(appealDeployer, vm.getNonce(appealDeployer));
        more[2] = vm.computeCreateAddress(replacementDeployer, vm.getNonce(replacementDeployer));
    }

    function _vaultHolds() internal override returns (CheckpointHolds) {
        return CheckpointHolds(vm.computeCreateAddress(holdsDeployer, vm.getNonce(holdsDeployer)));
    }
}
