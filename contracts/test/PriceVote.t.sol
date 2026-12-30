// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {BondEscrow} from "../src/BondEscrow.sol";
import {CheckpointHolds} from "../src/CheckpointHolds.sol";
import {CheckpointStore} from "../src/CheckpointStore.sol";
import {PriceVote} from "../src/PriceVote.sol";
import {Staking} from "../src/Staking.sol";
import {Vault} from "../src/Vault.sol";
import {TEST_PQ_KEY} from "./mocks/MockPqVerifier.sol";
import {CHALLENGE_WINDOW, postNextCheckpoint} from "./helpers/CheckpointSigning.sol";
import {PriceVoteTest} from "./helpers/PriceVoteTest.sol";

/// Price challenges: a bonded challenge of a logged quote holds its checkpoint while MONKEY stakers commit and reveal
/// whether the quote lay outside its tolerance, weighted at the block before the challenge, each commitment reserving
/// what a loss slashes; an outside majority with quorum strikes the checkpoint, an inside majority forfeits the bond to
/// the inside voters, and anything else forfeits the inconclusive share: to every voter that revealed with quorum, to
/// the vault without it. Losers and silent voters are slashed into a pool the paid voters share.
contract PriceVoteChallengeTest is PriceVoteTest {
    // ── Opening a challenge ──

    function test_aChallengeTakesThePriceBondHoldsTheCheckpointAndRecordsItsVote() public {
        _post(10);
        PriceVote.Quote memory quote = PriceVote.Quote(7, 3, "kraken", "1.08515", 1_800_000_123_456, "ESZ6");
        uint256 balance = usdc.balanceOf(challenger);
        uint64 snapshot = uint64(ARB.arbBlockNumber() - 1);
        uint64 commitEnds = uint64(block.timestamp) + COMMIT;
        vm.expectEmit(address(priceVote));
        emit PriceVote.Challenged(1, 10, challenger, quote, 1, PRICE_BOND, 1, snapshot, commitEnds, commitEnds + REVEAL);
        uint256 id = _challenge(10, quote);
        assertEq(id, 1);
        assertEq(priceVote.challengeCount(), 1);
        assertEq(usdc.balanceOf(challenger), balance - PRICE_BOND);
        assertEq(usdc.balanceOf(address(escrow)), PRICE_BOND);
        assertEq(usdc.balanceOf(address(priceVote)), 0);
        assertEq(holds.holdsOf(address(priceVote), 10), 1);
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        CheckpointStore.Stored memory record = store.checkpointAt(10);
        assertEq(c.challenger, challenger);
        assertEq(c.checkpointSeq, 10);
        assertEq(uint8(c.status), uint8(PriceVote.Status.Open));
        assertEq(uint8(c.outcome), uint8(PriceVote.Outcome.None));
        assertEq(c.epoch, record.epoch);
        assertEq(c.postedAt, record.postedAt);
        assertEq(c.turn, record.turn);
        assertEq(c.position, record.position);
        assertEq(c.points, record.points);
        assertEq(c.snapshotBlock, snapshot);
        assertEq(c.commitEnds, commitEnds);
        assertEq(c.revealEnds, commitEnds + REVEAL);
        assertEq(address(c.staking), address(staking));
        assertEq(c.totalWeight, TOTAL);
        assertEq(c.rulesVersion, 1);
        assertEq(c.bondId, 1);
        assertEq(c.bond, PRICE_BOND);
        assertEq(abi.encode(c.quote), abi.encode(quote));
        bytes32 subject = priceVote.subjectOf(1, quote);
        assertEq(c.subject, subject);
        assertEq(subject, keccak256(abi.encode(uint64(1), quote)));
        assertEq(priceVote.openChallenge(subject), id);
        (,,,, address payer,,) = escrow.bonds(1);
        assertEq(payer, challenger, "the bond returns to the challenger");
    }

    /// @notice The snapshot is the Arbitrum block before the challenge's, by the clock `Staking` keys its history by:
    /// stake added in the challenge's own block counts nothing, whatever `block.number` says.
    function test_theSnapshotIsTheArbitrumBlockBeforeTheChallenge() public {
        vm.roll(5);
        address late = makeAddr("late");
        _stake(late, 50_000e18);
        uint256 id = _postAndChallenge(10);
        assertEq(priceVote.challengeOf(id).snapshotBlock, ARB.arbBlockNumber() - 1);
        assertEq(priceVote.challengeOf(id).totalWeight, TOTAL, "the late stake is not in the total");
        vm.prank(late);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NoWeight.selector, id, late));
        priceVote.commit(id, bytes32("anything"));
    }

    function test_aChallengeNeedsACheckpointTheVaultHoldsInsideItsWindow() public {
        _post(10);
        PriceVote.Quote memory quote = _quote(5);
        (uint256 rules, uint256 bond) = _current();
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NotChallengeable.selector, uint64(11)));
        priceVote.challenge(11, quote, rules, bond);
        vm.warp(block.timestamp + CHALLENGE_WINDOW);
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NotChallengeable.selector, uint64(10)));
        priceVote.challenge(10, quote, rules, bond);
    }

    /// @notice The quote's command lies in the checkpoint's own range: after its parent, up to its own seq; with no
    /// parent, from seq 1.
    function test_theQuotesCommandMustLieInTheCheckpointsOwnRange() public {
        _post(10);
        _expectNotInRange(10, 0);
        _expectNotInRange(10, 11);
        _challenge(10, _quote(1));
        _challenge(10, _quote(10));
        _post(20);
        _expectNotInRange(20, 10);
        _expectNotInRange(20, 21);
        _challenge(20, _quote(11));
        _challenge(20, _quote(20));
        assertEq(holds.holdsOf(address(priceVote), 10), 2);
        assertEq(holds.holdsOf(address(priceVote), 20), 2);
    }

    function test_aQuoteNamesASourceOfOneTo32BytesAMidOfOneTo64AndAContractOfUpTo32() public {
        _post(10);
        PriceVote.Quote memory quote = _quote(5);
        quote.source = "";
        _expectInvalidQuote(quote);
        quote.source = string(new bytes(33));
        _expectInvalidQuote(quote);
        quote = _quote(5);
        quote.mid = "";
        _expectInvalidQuote(quote);
        quote.mid = string(new bytes(65));
        _expectInvalidQuote(quote);
        quote = _quote(5);
        quote.contractCode = string(new bytes(33));
        _expectInvalidQuote(quote);
        (quote.source, quote.mid, quote.contractCode) =
        (string(new bytes(32)), string(new bytes(64)), string(new bytes(32)));
        _challenge(10, quote);
    }

    /// @notice A quote's subject is every field the challenge names: the same quote is refused while a challenge of it
    /// is open, and another mid, time, market, source or contract is another subject.
    function test_oneChallengeOfAQuoteIsOpenAtATime() public {
        _post(10);
        PriceVote.Quote memory quote = _quote(5);
        uint256 id = _challenge(10, quote);
        (uint256 rules, uint256 bond) = _current();
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.AlreadyChallenged.selector, id));
        priceVote.challenge(10, quote, rules, bond);
        quote.mid = "1";
        assertEq(_challenge(10, quote), id + 1);
        quote.ts = 1;
        assertEq(_challenge(10, quote), id + 2);
        quote.market = 2;
        assertEq(_challenge(10, quote), id + 3);
        quote.source = "kraken";
        assertEq(_challenge(10, quote), id + 4);
        quote.contractCode = "CLF7";
        assertEq(_challenge(10, quote), id + 5);
        assertEq(holds.holdsOf(address(priceVote), 10), 6);
    }

    /// @notice A challenge naming another mid or time of a logged quote, rejected because the log holds no such quote,
    /// shields nothing: the quote as logged is challenged while the first is open and after it is rejected.
    function test_aRejectedDecoyLeavesTheLoggedQuoteOpenToChallenge() public {
        priceVote = _shortVote();
        _post(10);
        PriceVote.Quote memory logged = _quote(5);
        PriceVote.Quote memory decoy = _quote(5);
        (decoy.mid, decoy.ts) = ("1", logged.ts + 1);
        uint256 shield = _challenge(10, decoy);
        uint256 id = _challenge(10, logged);
        assertTrue(priceVote.challengeOf(id).subject != priceVote.challengeOf(shield).subject);
        _vote(shield, [INSIDE, INSIDE, INSIDE, NONE]);
        priceVote.resolve(shield);
        assertEq(uint8(priceVote.challengeOf(shield).outcome), uint8(PriceVote.Outcome.Rejected));
        assertTrue(priceVote.decided(priceVote.challengeOf(shield).subject));
        assertFalse(priceVote.decided(priceVote.challengeOf(id).subject), "the logged quote is undecided");
        assertEq(priceVote.openChallenge(priceVote.challengeOf(id).subject), id);
    }

    /// @notice A rejected quote is never challenged again, while one whose vote was inconclusive, with or without
    /// quorum, may be.
    function test_aDecidedQuoteIsNeverChallengedAgainButAnInconclusiveOneMayBe() public {
        priceVote = _shortVote();
        _post(10);
        PriceVote.Quote memory quote = _quote(5);
        uint256 id = _challenge(10, quote);
        _vote(id, [UNSURE, OUTSIDE, INSIDE, UNSURE]);
        priceVote.resolve(id);
        assertEq(uint8(priceVote.challengeOf(id).outcome), uint8(PriceVote.Outcome.Inconclusive));
        _nextBlock();
        id = _challenge(10, quote);
        _vote(id, [NONE, NONE, NONE, NONE]);
        priceVote.resolve(id);
        assertFalse(priceVote.challengeOf(id).quorum);
        _nextBlock();
        id = _challenge(10, quote);
        _vote(id, [INSIDE, OUTSIDE, INSIDE, NONE]);
        priceVote.resolve(id);
        assertEq(uint8(priceVote.challengeOf(id).outcome), uint8(PriceVote.Outcome.Rejected));
        bytes32 subject = priceVote.challengeOf(id).subject;
        assertTrue(priceVote.decided(subject));
        assertEq(priceVote.openChallenge(subject), 0);
        (uint256 rules, uint256 bond) = _current();
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.AlreadyDecided.selector, subject));
        priceVote.challenge(10, quote, rules, bond);
    }

    /// @notice A quote decided under one signer epoch blocks nothing in a history posted under a later epoch after a
    /// strike: the same seq, market, source and contract is another subject there.
    function test_aQuoteDecidedUnderOneEpochMayBeChallengedUnderTheNext() public {
        priceVote = _shortVote();
        _post(10);
        PriceVote.Quote memory quote = _quote(5);
        uint256 id = _challenge(10, quote);
        _vote(id, [OUTSIDE, INSIDE, OUTSIDE, NONE]);
        priceVote.resolve(id);
        bytes32 first = priceVote.challengeOf(id).subject;
        assertTrue(priceVote.decided(first));
        assertEq(first, priceVote.subjectOf(1, quote));
        assertFalse(store.hasCheckpointAt(10), "the upheld vote struck epoch 1");
        // The timelock installs the next signer, whose history posts seq 10 again under epoch 2.
        vm.prank(address(governance));
        vault.setSigner(vm.addr(NEXT_KEY), TEST_PQ_KEY);
        postNextCheckpoint(vault, 10, keccak256("root 10 under epoch 2"), NEXT_KEY);
        assertEq(store.checkpointAt(10).epoch, 2);
        _nextBlock();
        uint256 again = _challenge(10, quote);
        bytes32 subject = priceVote.challengeOf(again).subject;
        assertEq(subject, priceVote.subjectOf(2, quote));
        assertTrue(subject != first);
        assertFalse(priceVote.decided(subject));
        assertEq(priceVote.openChallenge(subject), again);
    }

    function test_aChallengeNeedsTheVaultToNameARegistry() public {
        (PriceVote bare, uint64 seq) = _bareStack();
        PriceVote.Quote memory quote = _quote(seq);
        uint256 rules = bare.rulesVersion();
        vm.prank(challenger);
        vm.expectRevert(PriceVote.NoRegistry.selector);
        bare.challenge(seq, quote, rules, PRICE_BOND);
    }

    /// @notice Stakers vote to reject an earlier challenge, and the challenger then reads the price bond. The
    /// resolution of the earlier challenge lands next. That challenge's loss doubles the price bond. The challenger's
    /// challenge lands after that. The contract rejects the challenge, though the challenger's allowance covers the
    /// doubled bond. The challenger keeps its USDC. A challenge with a maximum above the doubled bond opens, and pays
    /// the doubled bond alone.
    function test_aChallengeIsRejectedWhenTheBondRoseAboveItsChallengersMaximum() public {
        uint256 lost = _postAndChallenge(10);
        _vote(lost, [INSIDE, OUTSIDE, INSIDE, NONE]);
        _post(20);
        PriceVote.Quote memory quote = _quote(20);
        (uint256 rules, uint256 bond) = _current();
        assertEq(bond, PRICE_BOND);
        priceVote.resolve(lost);
        assertEq(usdc.allowance(challenger, address(priceVote)), type(uint256).max);
        uint256 balance = usdc.balanceOf(challenger);
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.BondAboveMax.selector, 2 * PRICE_BOND, PRICE_BOND));
        priceVote.challenge(20, quote, rules, bond);
        assertEq(usdc.balanceOf(challenger), balance, "the challenger keeps its USDC");
        assertEq(priceVote.challengeCount(), 1, "nothing opened");
        assertEq(holds.holdsAt(20), 0, "nothing held");
        vm.prank(challenger);
        uint256 id = priceVote.challenge(20, quote, rules, 4 * PRICE_BOND);
        assertEq(priceVote.challengeOf(id).bond, 2 * PRICE_BOND);
        assertEq(usdc.balanceOf(challenger), balance - 2 * PRICE_BOND, "it pays the bond, not the most it named");
    }

    // ── Committing ──

    /// @notice A commitment reserves the slash of the voter's weight at the snapshot, rounded up, and counts that
    /// weight; the weight is the stake and pending unstake at the snapshot, not later stake.
    function test_aCommitmentReservesTheSlashOfTheVotersSnapshotWeight() public {
        vm.prank(ben);
        staking.startUnstake(10_000e18);
        _nextBlock();
        uint256 id = _postAndChallenge(10);
        _stake(ann, 1_000e18);
        bytes32 commitment = priceVote.commitmentOf(id, ann, OUTSIDE, _salt(id, ann));
        vm.expectEmit(address(priceVote));
        emit PriceVote.Committed(id, ann, 40_000e18, 4_000e18);
        vm.prank(ann);
        priceVote.commit(id, commitment);
        PriceVote.Vote memory v = priceVote.voteOf(id, ann);
        assertEq(v.commitment, commitment);
        assertEq(v.counted, 40_000e18);
        assertEq(v.reserved, 4_000e18);
        assertEq(uint8(v.answer), uint8(NONE));
        assertEq(staking.reservations(address(priceVote), ann), 4_000e18);
        // Ben's pending unstake counts in his weight and his reservation.
        _commit(id, ben, INSIDE);
        assertEq(priceVote.voteOf(id, ben).counted, 30_000e18);
        // A weight whose slash is not whole rounds the reservation up.
        address odd = makeAddr("odd");
        _stake(odd, 15);
        _nextBlock();
        id = _postAndChallenge(20);
        _commit(id, odd, INSIDE);
        assertEq(priceVote.voteOf(id, odd).reserved, 2);
        assertEq(priceVote.voteOf(id, odd).counted, 15);
    }

    function test_aCommitmentIsRefusedAfterTheCommitPeriodTwiceOrWithNoWeight() public {
        uint256 id = _postAndChallenge(10);
        _commit(id, ann, OUTSIDE);
        vm.prank(ann);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.AlreadyCommitted.selector, id, ann));
        priceVote.commit(id, bytes32("again"));
        address none = makeAddr("no stake");
        vm.prank(none);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NoWeight.selector, id, none));
        priceVote.commit(id, bytes32("none"));
        _toReveal(id);
        vm.prank(ben);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.CommitClosed.selector, id));
        priceVote.commit(id, bytes32("late"));
        vm.prank(ben);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.CommitClosed.selector, id + 1));
        priceVote.commit(id + 1, bytes32("unknown"));
    }

    /// @notice A voter with weight at the snapshot whose stake has since gone, or is all reserved elsewhere, has
    /// nothing to reserve and is refused.
    function test_aVoterWithNoFreeStakeIsRefused() public {
        vm.prank(dee);
        staking.startUnstake(10_000e18);
        vm.warp(block.timestamp + COOLDOWN);
        _nextBlock();
        uint256 id = _postAndChallenge(10);
        vm.prank(dee);
        staking.completeUnstake();
        vm.prank(dee);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NoWeight.selector, id, dee));
        priceVote.commit(id, bytes32("gone"));
        vm.prank(disputer);
        staking.reserve(cy, 20_000e18);
        vm.prank(cy);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NoWeight.selector, id, cy));
        priceVote.commit(id, bytes32("reserved"));
    }

    /// @notice One staker's commitments in concurrent challenges each count only the weight their own reservation
    /// covers: stake another reservation holds counts once.
    function test_concurrentCommitmentsCountOnlyWhatEachReserves() public {
        _post(10);
        uint256 first = _challenge(10, _quote(3));
        uint256 second = _challenge(10, _quote(4));
        uint256 third = _challenge(10, _quote(5));
        // Another dispute holds 85% of Ann's stake.
        vm.prank(disputer);
        staking.reserve(ann, 34_000e18);
        _commit(first, ann, OUTSIDE);
        assertEq(priceVote.voteOf(first, ann).reserved, 4_000e18);
        assertEq(priceVote.voteOf(first, ann).counted, 40_000e18);
        _commit(second, ann, OUTSIDE);
        assertEq(priceVote.voteOf(second, ann).reserved, 2_000e18);
        assertEq(priceVote.voteOf(second, ann).counted, 20_000e18, "half her weight");
        vm.prank(ann);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NoWeight.selector, third, ann));
        priceVote.commit(third, bytes32("nothing left"));
        assertEq(staking.reservations(address(priceVote), ann), 6_000e18);
        assertEq(staking.reserved(ann), 40_000e18);
        // Each settles against its own reservation.
        _toReveal(first);
        _reveal(first, ann, OUTSIDE);
        _reveal(second, ann, OUTSIDE);
        _toEnd(first);
        priceVote.resolve(first);
        priceVote.resolve(second);
        priceVote.settle(first, ann);
        assertEq(staking.reservations(address(priceVote), ann), 2_000e18);
        priceVote.settle(second, ann);
        assertEq(staking.reservations(address(priceVote), ann), 0);
    }

    // ── Revealing ──

    function test_aRevealAddsTheCountedWeightToItsAnswer() public {
        uint256 id = _postAndChallenge(10);
        _commit(id, ann, OUTSIDE);
        _commit(id, ben, INSIDE);
        _commit(id, cy, UNSURE);
        _commit(id, dee, OUTSIDE);
        _toReveal(id);
        vm.expectEmit(address(priceVote));
        emit PriceVote.Revealed(id, ann, OUTSIDE, 40_000e18);
        _reveal(id, ann, OUTSIDE);
        _reveal(id, ben, INSIDE);
        _reveal(id, cy, UNSURE);
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        assertEq(c.outside, 40_000e18);
        assertEq(c.inside, 30_000e18);
        assertEq(c.inconclusive, 20_000e18);
        assertEq(c.revealed, 90_000e18);
        assertEq(uint8(priceVote.voteOf(id, ben).answer), uint8(INSIDE));
    }

    function test_aRevealIsTakenOnlyBetweenTheCommitAndRevealEnds() public {
        uint256 id = _postAndChallenge(10);
        _commit(id, ann, OUTSIDE);
        uint64 commitEnds = priceVote.challengeOf(id).commitEnds;
        vm.prank(ann);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.RevealNotOpen.selector, id, commitEnds));
        priceVote.reveal(id, OUTSIDE, _salt(id, ann));
        _toEnd(id);
        vm.prank(ann);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.RevealClosed.selector, id));
        priceVote.reveal(id, OUTSIDE, _salt(id, ann));
    }

    /// @notice A reveal must match its commitment: another answer or salt, or `None`, reverts and leaves the voter free
    /// to reveal correctly, once.
    function test_aRevealMustMatchItsCommitment() public {
        uint256 id = _postAndChallenge(10);
        _commit(id, ann, OUTSIDE);
        _toReveal(id);
        bytes32 salt = _salt(id, ann);
        _expectMismatch(id, INSIDE, salt);
        _expectMismatch(id, OUTSIDE, bytes32("another salt"));
        _expectMismatch(id, NONE, salt);
        _reveal(id, ann, OUTSIDE);
        vm.prank(ann);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.AlreadyRevealed.selector, id, ann));
        priceVote.reveal(id, OUTSIDE, salt);
        vm.prank(ben);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NotCommitted.selector, id, ben));
        priceVote.reveal(id, OUTSIDE, salt);
    }

    function test_theCommitmentHashesTheChallengeTheVoterTheAnswerAndTheSalt() public view {
        bytes32 salt = keccak256("salt");
        assertEq(priceVote.commitmentOf(7, ann, INSIDE, salt), keccak256(abi.encode(uint256(7), ann, uint8(2), salt)));
    }

    // ── Resolving ──

    function test_aResolutionWaitsForTheRevealsEndAndHappensOnce() public {
        uint256 id = _postAndChallenge(10);
        uint64 revealEnds = priceVote.challengeOf(id).revealEnds;
        vm.warp(revealEnds - 1);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.RevealNotEnded.selector, id, revealEnds));
        priceVote.resolve(id);
        vm.warp(revealEnds);
        priceVote.resolve(id);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NotOpen.selector, id));
        priceVote.resolve(id);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NotOpen.selector, id + 1));
        priceVote.resolve(id + 1);
    }

    /// @notice An outside majority with quorum upholds the challenge: the checkpoint's epoch is struck, the hold ends,
    /// the bond returns to the challenger, and the outside voters share the inside voters' slashes and the silent
    /// voter's.
    function test_anOutsideMajorityUpholdsTheChallengeAndStrikesTheCheckpoint() public {
        uint256 id = _postAndChallenge(10);
        _vote(id, [OUTSIDE, INSIDE, OUTSIDE, NONE]);
        vm.expectEmit(address(store));
        emit CheckpointStore.CheckpointsStruck(
            1, address(priceVote), vm.addr(ENCLAVE_KEY), 10, 1, false, 0, vm.addr(ENCLAVE_KEY)
        );
        vm.expectEmit(address(priceVote));
        emit PriceVote.Resolved(id, PriceVote.Outcome.Upheld, true, 60_000e18, 30_000e18, 0, 0, address(0), 0);
        priceVote.resolve(id);
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        assertEq(uint8(c.status), uint8(PriceVote.Status.Resolved));
        assertEq(uint8(c.outcome), uint8(PriceVote.Outcome.Upheld));
        assertTrue(c.quorum);
        assertEq(c.payoutWeight, 60_000e18);
        assertFalse(store.hasCheckpointAt(10));
        assertTrue(store.epochStruck(1));
        assertEq(vault.checkpointSigner(), address(0));
        assertEq(holds.holdsAt(10), 0);
        assertEq(escrow.claimable(challenger), PRICE_BOND, "the bond returns");
        assertEq(escrow.bondOf(BondEscrow.Kind.Price), PRICE_BOND, "a won challenge raises nothing");
        assertTrue(priceVote.decided(c.subject));
        assertEq(priceVote.openChallenge(c.subject), 0);
        // Ben, inside, loses 10% of his weight; Dee, silent, 1%; Ann and Cy lose nothing.
        vm.expectEmit(address(priceVote));
        emit PriceVote.Settled(id, ben, 3_000e18);
        priceVote.settle(id, ben);
        priceVote.settle(id, dee);
        priceVote.settle(id, cy);
        assertEq(staking.stakes(ben), 27_000e18);
        assertEq(staking.stakes(dee), 9_900e18);
        assertEq(staking.stakes(cy), 20_000e18);
        assertEq(staking.reserved(ben), 0);
        assertEq(staking.reserved(dee), 0);
        assertEq(staking.reserved(cy), 0);
        assertEq(priceVote.challengeOf(id).pool, 3_100e18);
        assertEq(monkey.balanceOf(address(priceVote)), 3_100e18);
        // Ann claims two thirds of the pool, settled as she claims; Cy the other third.
        vm.expectEmit(address(priceVote));
        emit PriceVote.Settled(id, ann, 0);
        vm.expectEmit(address(priceVote));
        emit PriceVote.Claimed(id, ann, uint256(3_100e18) * 2 / 3, 0);
        vm.prank(ann);
        priceVote.claim(id);
        assertEq(staking.reserved(ann), 0);
        vm.prank(cy);
        priceVote.claim(id);
        assertEq(monkey.balanceOf(ann), uint256(3_100e18) * 2 / 3);
        assertEq(monkey.balanceOf(cy), uint256(3_100e18) / 3);
        assertLe(monkey.balanceOf(ann) + monkey.balanceOf(cy), 3_100e18);
    }

    /// @notice An inside majority with quorum rejects the challenge: the hold ends, the bond is forfeited whole to the
    /// inside voters pro rata, and the outside voter is slashed for them.
    function test_anInsideMajorityRejectsTheChallengeAndForfeitsTheBondToTheInsideVoters() public {
        uint256 id = _postAndChallenge(10);
        _vote(id, [INSIDE, OUTSIDE, INSIDE, NONE]);
        vm.expectEmit(address(priceVote));
        emit PriceVote.Resolved(
            id, PriceVote.Outcome.Rejected, true, 30_000e18, 60_000e18, 0, PRICE_BOND, address(0), 0
        );
        priceVote.resolve(id);
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        assertEq(c.payoutWeight, 60_000e18);
        assertEq(c.forfeited, PRICE_BOND);
        assertTrue(store.hasCheckpointAt(10), "no strike");
        assertEq(holds.holdsAt(10), 0);
        assertEq(escrow.claimable(challenger), 0);
        assertEq(escrow.bondOf(BondEscrow.Kind.Price), 2 * PRICE_BOND, "a lost challenge doubles the bond");
        assertTrue(priceVote.decided(c.subject));
        priceVote.settle(id, ben);
        priceVote.settle(id, dee);
        assertEq(staking.stakes(ben), 27_000e18);
        assertEq(staking.stakes(dee), 9_900e18);
        vm.prank(ann);
        priceVote.claim(id);
        vm.prank(cy);
        priceVote.claim(id);
        assertEq(escrow.claimable(ann), PRICE_BOND * 2 / 3);
        assertEq(escrow.claimable(cy), PRICE_BOND / 3);
        assertEq(monkey.balanceOf(ann), uint256(3_100e18) * 2 / 3);
        assertEq(monkey.balanceOf(cy), uint256(3_100e18) / 3);
        (,,,,,, uint256 unpaid) = escrow.bonds(c.bondId);
        assertEq(unpaid, PRICE_BOND - PRICE_BOND * 2 / 3 - PRICE_BOND / 3, "rounding dust stays");
        escrow.claim(ann);
        assertEq(usdc.balanceOf(ann), PRICE_BOND * 2 / 3);
    }

    /// @notice An inconclusive majority with quorum forfeits the bond's inconclusive share to every voter that revealed,
    /// whatever its answer, and slashes no revealed voter.
    function test_anInconclusiveMajorityForfeitsItsShareToEveryRevealedVoter() public {
        uint256 id = _postAndChallenge(10);
        _vote(id, [UNSURE, OUTSIDE, INSIDE, UNSURE]);
        uint256 forfeited = PRICE_BOND * INCONCLUSIVE_FORFEIT_BPS / 10_000;
        vm.expectEmit(address(priceVote));
        emit PriceVote.Resolved(
            id, PriceVote.Outcome.Inconclusive, true, 30_000e18, 20_000e18, 50_000e18, forfeited, address(0), 0
        );
        priceVote.resolve(id);
        assertEq(priceVote.challengeOf(id).payoutWeight, TOTAL);
        assertEq(escrow.claimable(challenger), PRICE_BOND - forfeited);
        assertFalse(priceVote.decided(priceVote.challengeOf(id).subject));
        _settleAll(id);
        assertEq(staking.totalStaked(), TOTAL, "no one slashed");
        address[4] memory voters = [ann, ben, cy, dee];
        uint256[4] memory weights = [uint256(40_000e18), 30_000e18, 20_000e18, 10_000e18];
        for (uint256 i; i < 4; ++i) {
            vm.prank(voters[i]);
            priceVote.claim(id);
            assertEq(escrow.claimable(voters[i]), forfeited * weights[i] / TOTAL);
        }
    }

    /// @notice A vote without quorum is inconclusive and pays no voter: the voter that revealed takes nothing, the
    /// silent voters' slashes stay in the contract, and with no member named the forfeit goes to the vault as surplus.
    function test_aVoteWithoutQuorumIsInconclusiveAndPaysNoVoter() public {
        uint256 id = _postAndChallenge(10);
        _vote(id, [NONE, NONE, NONE, OUTSIDE]);
        _post(11);
        uint256 held = usdc.balanceOf(address(vault));
        uint256 deposited = vault.totalDeposited();
        priceVote.resolve(id);
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        assertEq(uint8(c.outcome), uint8(PriceVote.Outcome.Inconclusive));
        assertFalse(c.quorum, "10% revealed, below the 20% quorum");
        assertEq(c.payoutWeight, 0);
        assertEq(usdc.balanceOf(address(vault)) - held, c.forfeited, "the forfeit paid to the vault");
        assertEq(vault.totalDeposited() - deposited, c.forfeited, "and booked as house capital");
        _settleAll(id);
        assertEq(priceVote.challengeOf(id).pool, 900e18, "1% of each silent voter");
        assertEq(monkey.balanceOf(address(priceVote)), 900e18, "kept in the contract");
        vm.prank(dee);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NotPayoutVoter.selector, id, dee));
        priceVote.claim(id);
        assertEq(escrow.claimable(dee), 0);
    }

    /// @notice An account of one base unit of stake that the challenger reveals from, the only voter to reveal, takes
    /// nothing: a challenge of an honest quote that stakers leave without quorum costs its forfeit.
    function test_aOneUnitRevealerTakesNothingFromAVoteWithoutQuorum() public {
        address sybil = makeAddr("sybil");
        _stake(sybil, 1);
        _nextBlock();
        uint256 id = _postAndChallenge(10);
        _commit(id, sybil, UNSURE);
        _toReveal(id);
        _reveal(id, sybil, UNSURE);
        _toEnd(id);
        priceVote.resolve(id);
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        assertFalse(c.quorum);
        assertEq(escrow.claimable(challenger), PRICE_BOND - c.forfeited, "the challenger loses the forfeit");
        priceVote.settle(id, sybil);
        vm.prank(sybil);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NotPayoutVoter.selector, id, sybil));
        priceVote.claim(id);
        assertEq(escrow.claimable(sybil), 0);
        assertEq(monkey.balanceOf(sybil), 0);
    }

    /// @notice Exactly the quorum's share of the total weight revealed is a quorum: Cy's 20% alone upholds.
    function test_exactlyTheQuorumRevealedIsAQuorum() public {
        uint256 id = _postAndChallenge(10);
        _vote(id, [NONE, NONE, OUTSIDE, NONE]);
        priceVote.resolve(id);
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        assertEq(c.revealed * 10_000, c.totalWeight * VOTE_QUORUM_BPS, "exactly the quorum");
        assertTrue(c.quorum);
        assertEq(uint8(c.outcome), uint8(PriceVote.Outcome.Upheld));
    }

    /// @notice One base unit of weight short of the quorum is no quorum: with a unit more staked, Cy's 20,000 is short.
    function test_aUnitShortOfTheQuorumIsNoQuorum() public {
        _stake(makeAddr("one more unit"), 1);
        _nextBlock();
        uint256 id = _postAndChallenge(10);
        _vote(id, [NONE, NONE, OUTSIDE, NONE]);
        priceVote.resolve(id);
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        assertEq(c.totalWeight, TOTAL + 1);
        assertFalse(c.quorum);
        assertEq(uint8(c.outcome), uint8(PriceVote.Outcome.Inconclusive));
    }

    /// @notice With quorum but no answer above half the revealed weight, the vote is inconclusive.
    function test_anEvenSplitIsInconclusive() public {
        uint256 id = _postAndChallenge(10);
        _vote(id, [OUTSIDE, INSIDE, INSIDE, OUTSIDE]);
        priceVote.resolve(id);
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        assertEq(uint8(c.outcome), uint8(PriceVote.Outcome.Inconclusive));
        assertTrue(c.quorum);
        assertEq(c.outside, c.inside);
    }

    /// @notice With no voter revealed and no member named, the forfeit goes to the vault as house capital, and the
    /// silent voters' slashes stay in the contract.
    function test_withNoRevealedVoterAndNoMemberNamedTheForfeitGoesToTheVault() public {
        uint256 id = _postAndChallenge(10);
        _vote(id, [NONE, NONE, NONE, NONE]);
        uint256 held = usdc.balanceOf(address(vault));
        priceVote.resolve(id);
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        assertEq(c.payoutWeight, 0);
        assertEq(c.member, address(0));
        (,,,,,, uint256 unpaid) = escrow.bonds(c.bondId);
        assertEq(unpaid, 0, "nothing left unpaid in the escrow");
        assertEq(usdc.balanceOf(address(vault)) - held, c.forfeited);
        _settleAll(id);
        assertEq(priceVote.challengeOf(id).pool, 1_000e18);
        assertEq(monkey.balanceOf(address(priceVote)), 1_000e18);
        vm.prank(ann);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NotPayoutVoter.selector, id, ann));
        priceVote.claim(id);
    }

    /// @notice While the vault takes no deposits, a forfeit for the vault is still paid to it, and anyone books it as
    /// surplus once deposits reopen.
    function test_aForfeitTheVaultCannotBookYetIsPaidToItAndBookedLater() public {
        uint256 id = _postAndChallenge(10);
        _vote(id, [NONE, NONE, NONE, NONE]);
        _govern(address(vault), abi.encodeCall(Vault.setPauses, (true, false)));
        uint256 held = usdc.balanceOf(address(vault));
        uint256 deposited = vault.totalDeposited();
        priceVote.resolve(id);
        uint256 forfeited = priceVote.challengeOf(id).forfeited;
        assertEq(usdc.balanceOf(address(vault)) - held, forfeited, "paid to the vault");
        assertEq(vault.totalDeposited(), deposited, "not booked while deposits are paused");
        _govern(address(vault), abi.encodeCall(Vault.setPauses, (false, false)));
        _post(11);
        vault.bookSurplus();
        assertEq(vault.totalDeposited() - deposited, forfeited);
    }

    // ── Closing ──

    /// @notice A challenge whose checkpoint another dispute struck closes, before its vote ends or at its resolution:
    /// the hold ends, the bond returns, no voter is slashed and every reservation is released.
    function test_aChallengeOfACheckpointAnotherDisputeStruckClosesAndSlashesNoOne() public {
        _post(10);
        uint256 early = _challenge(10, _quote(4));
        uint256 late = _challenge(10, _quote(5));
        _commit(early, ann, OUTSIDE);
        _commit(late, ann, OUTSIDE);
        _commit(late, ben, INSIDE);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.StillHeld.selector, early));
        priceVote.close(early);
        vm.prank(disputer);
        store.strike(1);
        vm.expectEmit(address(priceVote));
        emit PriceVote.ChallengeClosed(early);
        priceVote.close(early);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NotOpen.selector, early));
        priceVote.close(early);
        vm.prank(cy);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.CommitClosed.selector, early));
        priceVote.commit(early, bytes32("closed"));
        _toReveal(late);
        _reveal(late, ann, OUTSIDE);
        _toEnd(late);
        vm.expectEmit(address(priceVote));
        emit PriceVote.ChallengeClosed(late);
        priceVote.resolve(late);
        assertEq(uint8(priceVote.challengeOf(late).status), uint8(PriceVote.Status.Closed));
        assertEq(uint8(priceVote.challengeOf(late).outcome), uint8(PriceVote.Outcome.None));
        assertEq(holds.holdsAt(10), 0);
        assertEq(escrow.claimable(challenger), 2 * PRICE_BOND);
        assertEq(escrow.bondOf(BondEscrow.Kind.Price), PRICE_BOND, "a closed challenge raises nothing");
        assertFalse(priceVote.decided(priceVote.challengeOf(late).subject));
        priceVote.settle(early, ann);
        priceVote.settle(late, ann);
        priceVote.settle(late, ben);
        assertEq(staking.stakes(ann), 40_000e18);
        assertEq(staking.stakes(ben), 30_000e18, "the silent voter of a closed vote keeps all");
        assertEq(staking.reserved(ann), 0);
        assertEq(staking.reserved(ben), 0);
        vm.prank(ann);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NotPayoutVoter.selector, late, ann));
        priceVote.claim(late);
    }

    /// @notice A checkpoint posted again at the challenged seq under the next signer epoch, at the same time and with the
    /// same points, is another checkpoint: the challenge of the struck one closes.
    function test_aCheckpointPostedAgainUnderAnotherEpochIsAnother() public {
        _post(10);
        uint256 id = _challenge(10, _quote(5));
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        vm.prank(disputer);
        store.strike(1);
        vm.prank(address(governance));
        vault.setSigner(vm.addr(NEXT_KEY), TEST_PQ_KEY);
        postNextCheckpoint(vault, 10, keccak256(abi.encode("root", uint64(10))), NEXT_KEY);
        CheckpointStore.Stored memory again = store.checkpointAt(10);
        assertEq(again.epoch, 2);
        assertEq(again.postedAt, c.postedAt, "posted in the same second");
        assertEq(again.points, c.points, "over the same points");
        priceVote.close(id);
        assertEq(uint8(priceVote.challengeOf(id).status), uint8(PriceVote.Status.Closed));
    }

    // ── Settling ──

    function test_settlingNeedsAnEndedChallengeACommittedVoterAndHappensOnce() public {
        uint256 id = _postAndChallenge(10);
        _commit(id, ann, OUTSIDE);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NotResolved.selector, id));
        priceVote.settle(id, ann);
        _toEnd(id);
        priceVote.resolve(id);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NotCommitted.selector, id, ben));
        priceVote.settle(id, ben);
        priceVote.settle(id, ann);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.AlreadySettled.selector, id, ann));
        priceVote.settle(id, ann);
        assertTrue(priceVote.voteOf(id, ann).settled);
        assertEq(priceVote.voteOf(id, ann).slashed, 4_000e18 / 10, "silent: 1%");
    }

    /// @notice After the registry moves to another vault, the staking contract refuses this contract's slashes:
    /// settlement slashes nothing and still releases each reservation, a reservation already released lapsed is left
    /// alone, and the paid voters still take the forfeited bond.
    function test_afterAVaultMoveSettlementSlashesNothingAndStillReleases() public {
        uint256 id = _postAndChallenge(10);
        _vote(id, [INSIDE, OUTSIDE, INSIDE, NONE]);
        _moveVault();
        priceVote.resolve(id);
        assertEq(uint8(priceVote.challengeOf(id).outcome), uint8(PriceVote.Outcome.Rejected));
        vm.expectEmit(address(priceVote));
        emit PriceVote.Settled(id, ben, 0);
        priceVote.settle(id, ben);
        assertEq(staking.stakes(ben), 30_000e18);
        assertEq(staking.reserved(ben), 0);
        staking.releaseLapsed(address(priceVote), dee);
        priceVote.settle(id, dee);
        assertEq(staking.stakes(dee), 10_000e18);
        assertEq(staking.reserved(dee), 0);
        assertEq(priceVote.challengeOf(id).pool, 0);
        vm.prank(ann);
        priceVote.claim(id);
        assertEq(escrow.claimable(ann), PRICE_BOND * 2 / 3);
        assertEq(staking.reserved(ann), 0);
    }

    /// @notice An outside majority after a vault move still strikes the checkpoint and returns the bond; the inside
    /// voter's slash is refused and its reservation released.
    function test_anUpheldVoteAfterAVaultMoveStillStrikes() public {
        uint256 id = _postAndChallenge(10);
        _vote(id, [OUTSIDE, INSIDE, OUTSIDE, NONE]);
        _moveVault();
        priceVote.resolve(id);
        assertEq(uint8(priceVote.challengeOf(id).outcome), uint8(PriceVote.Outcome.Upheld));
        assertFalse(store.hasCheckpointAt(10));
        assertEq(escrow.claimable(challenger), PRICE_BOND);
        _settleAll(id);
        assertEq(staking.totalStaked(), TOTAL, "no slash after the move");
        assertEq(staking.reserved(ben), 0);
        vm.prank(ann);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NothingToClaim.selector, id, ann));
        priceVote.claim(id);
    }

    /// @notice A slash the staking contract refuses, naming its reason, slashes nothing; one that fails with no
    /// reason, as one run out of gas does, reverts the settlement.
    function test_aSlashThatFailsWithNoReasonRevertsTheSettlement() public {
        uint256 id = _postAndChallenge(10);
        _vote(id, [INSIDE, OUTSIDE, INSIDE, NONE]);
        priceVote.resolve(id);
        vm.mockCallRevert(address(staking), abi.encodeWithSelector(Staking.slash.selector), "");
        vm.expectRevert(abi.encodeWithSelector(PriceVote.SlashFailed.selector, id, ben));
        priceVote.settle(id, ben);
        vm.mockCallRevert(
            address(staking),
            abi.encodeWithSelector(Staking.slash.selector),
            abi.encodeWithSelector(Staking.NotDisputeContract.selector, address(priceVote))
        );
        priceVote.settle(id, ben);
        vm.clearMockedCalls();
        assertEq(priceVote.voteOf(id, ben).slashed, 0);
        assertEq(staking.reserved(ben), 0);
    }

    /// @notice A self-bond slash that cuts a voter's reservation spreads the cut over each of its commitments, so the
    /// order they settle in moves nothing: a losing commitment is slashed its share whether it settles first or last.
    function test_aCutReservationIsSharedByEveryCommitmentInEitherOrder() public {
        address bonded = makeAddr("bonded voter");
        _candidate(bonded, 1_100e18, 7);
        _nextBlock();
        _post(10);
        (uint256 won, uint256 lost) = (_challenge(10, _quote(4)), _challenge(10, _quote(5)));
        _commit(won, bonded, INSIDE);
        _commit(lost, bonded, OUTSIDE);
        assertEq(staking.reservations(address(priceVote), bonded), 220e18, "10% of 1,100 for each");
        for (uint256 i; i < 2; ++i) {
            uint256 id = i == 0 ? won : lost;
            _commit(id, ann, INSIDE);
            _commit(id, ben, INSIDE);
        }
        // The self-bond slash leaves 100 of stake, so the reservation falls from 220 to 100: 50 for each commitment.
        vm.prank(disputer);
        staking.slashBond(bonded, MIN_BOND, disputer);
        assertEq(staking.reservations(address(priceVote), bonded), 100e18);
        _toReveal(won);
        _reveal(won, bonded, INSIDE);
        _reveal(lost, bonded, OUTSIDE);
        for (uint256 i; i < 2; ++i) {
            uint256 id = i == 0 ? won : lost;
            _reveal(id, ann, INSIDE);
            _reveal(id, ben, INSIDE);
        }
        _toEnd(won);
        priceVote.resolve(won);
        priceVote.resolve(lost);
        uint256 snapshot = vm.snapshotState();
        priceVote.settle(won, bonded);
        priceVote.settle(lost, bonded);
        assertEq(priceVote.voteOf(lost, bonded).slashed, 50e18, "settled last, the losing commitment loses its share");
        assertEq(staking.reservations(address(priceVote), bonded), 0);
        vm.revertToState(snapshot);
        priceVote.settle(lost, bonded);
        priceVote.settle(won, bonded);
        assertEq(priceVote.voteOf(lost, bonded).slashed, 50e18, "settled first, the same");
        assertEq(staking.reservations(address(priceVote), bonded), 0);
    }

    /// @notice A cut that empties a voter's reservation leaves its open commitments nothing to slash, and a commitment
    /// made after it reserves afresh, its slash not shared with the older ones.
    function test_aCommitmentAfterAnEmptyingCutKeepsItsWholeReservation() public {
        address bonded = makeAddr("bonded voter");
        _candidate(bonded, MIN_BOND, 7);
        _nextBlock();
        _post(10);
        uint256 early = _challenge(10, _quote(4));
        _commit(early, bonded, OUTSIDE);
        // The stake is the bond alone, which the slash takes whole.
        vm.prank(disputer);
        staking.slashBond(bonded, MIN_BOND, disputer);
        assertEq(staking.reservations(address(priceVote), bonded), 0, "the cut emptied the reservation");
        _stake(bonded, 1_000e18);
        _nextBlock();
        uint256 late = _challenge(10, _quote(5));
        _commit(late, bonded, OUTSIDE);
        uint256 reserved = priceVote.voteOf(late, bonded).reserved;
        assertGt(reserved, 0);
        for (uint256 i; i < 2; ++i) {
            uint256 id = i == 0 ? early : late;
            _commit(id, ann, INSIDE);
            _commit(id, ben, INSIDE);
        }
        _toReveal(early);
        _reveal(early, bonded, OUTSIDE);
        _reveal(late, bonded, OUTSIDE);
        for (uint256 i; i < 2; ++i) {
            uint256 id = i == 0 ? early : late;
            _reveal(id, ann, INSIDE);
            _reveal(id, ben, INSIDE);
        }
        _toEnd(late);
        priceVote.resolve(early);
        priceVote.resolve(late);
        priceVote.settle(early, bonded);
        assertEq(priceVote.voteOf(early, bonded).slashed, 0, "the emptied commitment has nothing left");
        assertEq(staking.reservations(address(priceVote), bonded), reserved, "the later one's reservation is whole");
        priceVote.settle(late, bonded);
        assertEq(priceVote.voteOf(late, bonded).slashed, reserved, "and pays its whole slash");
    }

    /// @notice After a cut, a commitment made later and the rounding of every commitment's shares leave nothing
    /// reserved once all of them settle.
    function test_everyCommitmentSettledAfterACutReleasesTheWholeReservation() public {
        address bonded = makeAddr("bonded voter");
        _candidate(bonded, MIN_BOND + 3, 7);
        _nextBlock();
        _post(10);
        (uint256 first, uint256 second) = (_challenge(10, _quote(3)), _challenge(10, _quote(4)));
        _commit(first, bonded, INSIDE);
        _commit(second, bonded, INSIDE);
        vm.prank(disputer);
        staking.slashBond(bonded, MIN_BOND, disputer);
        assertEq(staking.reservations(address(priceVote), bonded), 3, "the cut leaves the three units staked");
        _stake(bonded, 7);
        _nextBlock();
        uint256 third = _challenge(10, _quote(5));
        _commit(third, bonded, INSIDE);
        uint256[3] memory ids = [first, second, third];
        for (uint256 i; i < 3; ++i) {
            _commit(ids[i], ann, INSIDE);
            _commit(ids[i], ben, INSIDE);
        }
        _toReveal(first);
        for (uint256 i; i < 3; ++i) {
            _reveal(ids[i], bonded, INSIDE);
            _reveal(ids[i], ann, INSIDE);
            _reveal(ids[i], ben, INSIDE);
        }
        _toEnd(third);
        for (uint256 i; i < 3; ++i) {
            priceVote.resolve(ids[i]);
            priceVote.settle(ids[i], bonded);
        }
        assertEq(staking.reservations(address(priceVote), bonded), 0, "no unit left reserved");
    }

    /// @notice A self-bond slash that cut a voter's reservation bounds what settlement slashes to what is left of it.
    function test_settlementSlashesAtMostWhatIsLeftOfTheReservation() public {
        address eve = makeAddr("eve");
        _candidate(eve, 50_000e18, 1);
        _nextBlock();
        uint256 id = _postAndChallenge(10);
        // Another dispute holds all but the 10% the vote reserves.
        vm.prank(disputer);
        staking.reserve(eve, 45_000e18);
        _commit(id, eve, OUTSIDE);
        _commit(id, ann, INSIDE);
        _commit(id, ben, INSIDE);
        assertEq(priceVote.voteOf(id, eve).reserved, 5_000e18);
        _toReveal(id);
        _reveal(id, eve, OUTSIDE);
        _reveal(id, ann, INSIDE);
        _reveal(id, ben, INSIDE);
        _toEnd(id);
        priceVote.resolve(id);
        assertEq(uint8(priceVote.challengeOf(id).outcome), uint8(PriceVote.Outcome.Rejected));
        // A proven fault takes the self-bond, and the reservations shrink to the stake left, in proportion.
        vm.prank(disputer);
        staking.slashBond(eve, type(uint256).max, disputer);
        assertEq(staking.reservations(address(priceVote), eve), 4_900e18);
        priceVote.settle(id, eve);
        assertEq(priceVote.voteOf(id, eve).slashed, 4_900e18);
        assertEq(staking.reservations(address(priceVote), eve), 0);
        assertEq(priceVote.challengeOf(id).pool, 4_900e18);
    }

    // ── Claiming ──

    /// @notice The pool grows as losers settle, and a paid voter claims what it has gained each time; with nothing
    /// new, a claim is refused.
    function test_aPaidVoterClaimsAgainAsLosersSettle() public {
        uint256 id = _postAndChallenge(10);
        _vote(id, [OUTSIDE, INSIDE, OUTSIDE, NONE]);
        priceVote.resolve(id);
        vm.prank(ann);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NothingToClaim.selector, id, ann));
        priceVote.claim(id);
        priceVote.settle(id, ben);
        vm.prank(ann);
        priceVote.claim(id);
        assertEq(monkey.balanceOf(ann), 2_000e18);
        vm.prank(ann);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NothingToClaim.selector, id, ann));
        priceVote.claim(id);
        priceVote.settle(id, dee);
        vm.prank(ann);
        priceVote.claim(id);
        assertEq(monkey.balanceOf(ann), uint256(3_100e18) * 2 / 3);
        assertEq(priceVote.voteOf(id, ann).claimedMonkey, uint256(3_100e18) * 2 / 3);
    }

    function test_aClaimIsRefusedBeforeResolutionAndToVotersTheOutcomeDoesNotPay() public {
        uint256 id = _postAndChallenge(10);
        _vote(id, [OUTSIDE, INSIDE, OUTSIDE, NONE]);
        vm.prank(ann);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NotResolved.selector, id));
        priceVote.claim(id);
        priceVote.resolve(id);
        address[3] memory unpaid = [ben, dee, makeAddr("no vote")];
        for (uint256 i; i < 3; ++i) {
            vm.prank(unpaid[i]);
            vm.expectRevert(abi.encodeWithSelector(PriceVote.NotPayoutVoter.selector, id, unpaid[i]));
            priceVote.claim(id);
        }
    }

    // ── Helpers ──

    function _expectNotInRange(uint64 checkpointSeq, uint64 seq) internal {
        PriceVote.Quote memory quote = _quote(seq);
        (uint256 rules, uint256 bond) = _current();
        vm.prank(challenger);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.NotInRange.selector, checkpointSeq, seq));
        priceVote.challenge(checkpointSeq, quote, rules, bond);
    }

    function _expectInvalidQuote(PriceVote.Quote memory quote) internal {
        (uint256 rules, uint256 bond) = _current();
        vm.prank(challenger);
        vm.expectRevert(PriceVote.InvalidQuote.selector);
        priceVote.challenge(10, quote, rules, bond);
    }

    function _expectMismatch(uint256 id, PriceVote.Answer answer, bytes32 salt) internal {
        vm.prank(ann);
        vm.expectRevert(abi.encodeWithSelector(PriceVote.CommitmentMismatch.selector, id, ann));
        priceVote.reveal(id, answer, salt);
    }

    /// @dev Retires the vault's signer, as the guardian does, and has the registry follow a stand-in vault that names
    /// no dispute contract.
    function _moveVault() internal {
        vm.prank(multisig);
        vault.retireSigner();
        _followStandIn();
    }
}
