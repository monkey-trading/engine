//! The judgement's arithmetic at its boundaries, the commitment as the contract computes it, and who a resolution pays.

use alloy::primitives::{Address, B256, U256, b256};

use crate::vote::chain::{Answer, Challenge, Opening, RESOLVED, Tally, Vote, claimable, commitment_of, pays};
use crate::vote::decide::judge;
use crate::vote::tests::fixed;

/// A range of 100 to 101 at a 15 bps tolerance: below it, 15 bps of 100 is 0.15, so 99.85 is inside and anything
/// lower is outside; above it, 15 bps of 101 is 0.1515, so 101.1515 is inside and anything higher outside.
#[test]
fn a_mid_is_outside_only_past_the_tolerance_of_the_nearer_end_exactly() {
    let range = (fixed("100"), fixed("101"));
    let at = |mid: &str| judge(fixed(mid), range, 15);
    assert_eq!(at("100.5"), (Answer::Inside, 0), "inside the range");
    assert_eq!(at("100"), (Answer::Inside, 0), "at its low end");
    assert_eq!(at("101"), (Answer::Inside, 0), "at its high end");
    assert_eq!(at("99.85"), (Answer::Inside, 15), "exactly the tolerance below is inside");
    assert_eq!(at("99.849999999").0, Answer::Outside, "a billionth past it is outside");
    assert_eq!(at("101.1515"), (Answer::Inside, 15), "exactly the tolerance above, of the high end, is inside");
    assert_eq!(at("101.151500001").0, Answer::Outside, "a billionth past it is outside");
    assert_eq!(at("90"), (Answer::Outside, 1_000), "a tenth below is 1,000 bps of the low end");
    assert_eq!(judge(fixed("1"), (fixed("2"), fixed("2")), 10_000), (Answer::Inside, 5_000), "a tolerance of a whole");
}

#[test]
fn a_mid_far_past_any_scale_is_outside() {
    let huge = engine_core::Fixed::from_raw(i128::MAX / 2);
    assert_eq!(judge(huge, (fixed("1"), fixed("2")), 10_000), (Answer::Outside, i64::MAX));
}

/// `cast keccak $(cast abi-encode "f(uint256,address,uint8,bytes32)" 7 0x1111111111111111111111111111111111111111 2
/// 0x5a5a…5a)`: what `PriceVote.commitmentOf(7, 0x1111…11, Answer.Inside, 0x5a5a…5a)` returns.
#[test]
fn the_commitment_is_the_contracts_commitment_of() {
    let commitment = commitment_of(7, Address::repeat_byte(0x11), Answer::Inside, B256::repeat_byte(0x5a));
    assert_eq!(commitment, b256!("0xe259207708bcacb88f5d841c828a74c065091b498f5693bc9329f872b3124135"));
    assert_ne!(commitment, commitment_of(7, Address::repeat_byte(0x11), Answer::Outside, B256::repeat_byte(0x5a)));
}

#[test]
fn a_resolution_with_a_quorum_pays_its_side_and_every_revealed_voter_when_inconclusive_and_without_one_none() {
    let at = |status, outcome| Challenge {
        opening: Opening { status, outcome, quorum: true, ..Opening::default() },
        ..Challenge::default()
    };
    let resolved = |outcome| at(RESOLVED, outcome);
    let (outside, inside, inconclusive) = (Answer::Outside as u8, Answer::Inside as u8, Answer::Inconclusive as u8);
    assert!(pays(&resolved(1), outside) && !pays(&resolved(1), inside), "upheld: the outside voters");
    assert!(pays(&resolved(2), inside) && !pays(&resolved(2), outside), "rejected: the inside voters");
    assert!([outside, inside, inconclusive].iter().all(|answer| pays(&resolved(3), *answer)), "inconclusive: all");
    assert!(!pays(&resolved(3), 0), "never an unrevealed commitment");
    assert!(!pays(&at(1, 3), inside), "nor an open challenge");
    let without =
        |outcome| Challenge { opening: Opening { quorum: false, ..resolved(outcome).opening }, ..resolved(outcome) };
    let answers = [outside, inside, inconclusive];
    assert!((1..=3).all(|outcome| answers.iter().all(|answer| !pays(&without(outcome), *answer))), "no quorum: none");
}

#[test]
fn a_claim_takes_the_counted_share_less_what_was_claimed() {
    let tally =
        Tally { payoutWeight: U256::from(300), pool: U256::from(1_000), forfeited: U256::from(90), ..Tally::default() };
    let challenge = Challenge { tally, ..Challenge::default() };
    let vote = Vote { counted: U256::from(100), claimedMonkey: U256::from(200), ..Vote::default() };
    assert_eq!(claimable(&challenge, &vote), (U256::from(133), U256::from(30)), "a third, rounded down");
    let claimed = Vote { claimedMonkey: U256::from(333), claimedUsdc: U256::from(30), ..vote };
    assert_eq!(claimable(&challenge, &claimed), (U256::ZERO, U256::ZERO));
    assert_eq!(claimable(&Challenge::default(), &claimed), (U256::ZERO, U256::ZERO), "no payout weight");
}
