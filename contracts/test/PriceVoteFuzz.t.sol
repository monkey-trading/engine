// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {PriceVote} from "../src/PriceVote.sol";
import {PriceVoteTest} from "./helpers/PriceVoteTest.sol";

/// The outcome arithmetic over any stakes, answers and reservations held elsewhere: quorum and majority, each voter's
/// counted weight and slash, and the shares of the pool and the forfeit, which never pay out more than they hold and,
/// without quorum, pay no voter.
contract PriceVoteFuzzTest is PriceVoteTest {
    uint256 internal constant VOTERS = 4;

    address[VOTERS] internal voters;
    uint256[VOTERS] internal weights;
    uint256[VOTERS] internal counted;
    uint256[VOTERS] internal reservedOf;
    uint8[VOTERS] internal answers;

    /// @param stakes Each voter's stake, bounded to a MONKEY supply's range.
    /// @param choices Each voter's answer: 0 commits and stays silent, 1 to 3 reveal outside, inside or inconclusive.
    /// @param heldElsewhere The share of each voter's stake, in basis points, another dispute holds reserved.
    function testFuzz_theOutcomeAndItsPayoutsFollowTheTallies(
        uint96[VOTERS] calldata stakes,
        uint8[VOTERS] calldata choices,
        uint16[VOTERS] calldata heldElsewhere
    ) public {
        uint256 total = TOTAL;
        for (uint256 i; i < VOTERS; ++i) {
            voters[i] = makeAddr(string(abi.encodePacked("fuzz voter ", vm.toString(i))));
            weights[i] = bound(stakes[i], 1, 1e27);
            answers[i] = uint8(bound(choices[i], 0, 3));
            _stake(voters[i], weights[i]);
            total += weights[i];
        }
        _nextBlock();
        uint256 id = _postAndChallenge(10);
        assertEq(priceVote.challengeOf(id).totalWeight, total);
        for (uint256 i; i < VOTERS; ++i) {
            uint256 elsewhere = weights[i] * bound(heldElsewhere[i], 0, 9_999) / 10_000;
            if (elsewhere != 0) {
                vm.prank(disputer);
                staking.reserve(voters[i], elsewhere);
            }
            uint256 want = _reserveOf(weights[i]);
            uint256 free = weights[i] - elsewhere;
            reservedOf[i] = want < free ? want : free;
            uint256 covered = reservedOf[i] * 10_000 / SLASH_BPS;
            counted[i] = covered < weights[i] ? covered : weights[i];
            PriceVote.Answer committed = answers[i] == 0 ? INSIDE : PriceVote.Answer(answers[i]);
            _commit(id, voters[i], committed);
            assertEq(priceVote.voteOf(id, voters[i]).counted, counted[i]);
            assertEq(priceVote.voteOf(id, voters[i]).reserved, reservedOf[i]);
        }
        _toReveal(id);
        uint256[4] memory tally;
        for (uint256 i; i < VOTERS; ++i) {
            if (answers[i] == 0) continue;
            _reveal(id, voters[i], PriceVote.Answer(answers[i]));
            tally[answers[i]] += counted[i];
            tally[0] += counted[i];
        }
        _toEnd(id);
        priceVote.resolve(id);
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        bool quorum = tally[0] != 0 && tally[0] * 10_000 >= total * VOTE_QUORUM_BPS;
        PriceVote.Outcome outcome = quorum && tally[1] * 2 > tally[0]
            ? PriceVote.Outcome.Upheld
            : quorum && tally[2] * 2 > tally[0] ? PriceVote.Outcome.Rejected : PriceVote.Outcome.Inconclusive;
        assertEq(c.quorum, quorum);
        assertEq(uint8(c.outcome), uint8(outcome));
        assertEq(c.revealed, tally[0]);
        _settleAndClaim(id, outcome, quorum, tally);
    }

    /// @dev Settles every voter, checking each slash against the outcome, then has every paid voter claim, checking
    /// the shares against the pool and the forfeit; a vote without quorum pays no voter.
    function _settleAndClaim(uint256 id, PriceVote.Outcome outcome, bool quorum, uint256[4] memory tally) internal {
        uint256 pool;
        for (uint256 i; i < VOTERS; ++i) {
            priceVote.settle(id, voters[i]);
            uint256 bps = answers[i] == 0 ? 100 : _loses(outcome, answers[i]) ? SLASH_BPS : 0;
            uint256 slashed = counted[i] * bps / 10_000;
            assertLe(slashed, reservedOf[i]);
            assertEq(priceVote.voteOf(id, voters[i]).slashed, slashed);
            assertEq(staking.reservations(address(priceVote), voters[i]), 0, "every reservation ends");
            pool += slashed;
        }
        PriceVote.Challenge memory c = priceVote.challengeOf(id);
        uint256 weight = !quorum
            ? 0
            : outcome == PriceVote.Outcome.Upheld
                ? tally[1]
                : outcome == PriceVote.Outcome.Rejected ? tally[2] : tally[0];
        assertEq(c.payoutWeight, weight);
        assertEq(c.pool, pool, "no member is named, so the pool keeps every slash");
        uint256 paidMonkey;
        uint256 paidUsdc;
        uint256 payees;
        for (uint256 i; i < VOTERS; ++i) {
            if (answers[i] == 0 || !quorum || !_paid(outcome, answers[i])) continue;
            ++payees;
            uint256 monkeyShare = c.pool * counted[i] / weight;
            uint256 usdcShare = c.forfeited * counted[i] / weight;
            if (monkeyShare == 0 && usdcShare == 0) continue;
            vm.prank(voters[i]);
            priceVote.claim(id);
            paidMonkey += monkeyShare;
            paidUsdc += usdcShare;
            assertEq(monkey.balanceOf(voters[i]), monkeyShare);
            assertEq(escrow.claimable(voters[i]), usdcShare);
        }
        assertLe(paidMonkey, c.pool);
        assertLe(paidUsdc, c.forfeited);
        if (weight != 0) {
            assertLe(c.pool - paidMonkey, payees, "at most a unit of dust per paid voter");
            assertLe(c.forfeited - paidUsdc, payees);
        }
        assertEq(monkey.balanceOf(address(priceVote)), c.pool - paidMonkey);
    }

    function _loses(PriceVote.Outcome outcome, uint8 answer) internal pure returns (bool) {
        return (outcome == PriceVote.Outcome.Upheld && answer == uint8(INSIDE))
            || (outcome == PriceVote.Outcome.Rejected && answer == uint8(OUTSIDE));
    }

    function _paid(PriceVote.Outcome outcome, uint8 answer) internal pure returns (bool) {
        if (outcome == PriceVote.Outcome.Upheld) return answer == uint8(OUTSIDE);
        if (outcome == PriceVote.Outcome.Rejected) return answer == uint8(INSIDE);
        return true;
    }
}
