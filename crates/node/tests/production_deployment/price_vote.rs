//! The price vote's constructor values: #1677's terms, the bounds its rule sets keep and its first rule set, within what
//! the contract takes, as the runbooks deploy them.

use std::fs;

use serde::Deserialize;

use super::{DAY, MOVE, RUNBOOK, inputs};

/// The contract's own limits (`contracts/src/PriceVote.sol`): each window from a minute to 7 days, a slash from the
/// unrevealed commitments' 1% to half, and a rule set's window at most an hour.
const MIN_PERIOD: u64 = 60;
const MAX_PERIOD: u64 = 7 * DAY;
const UNREVEALED_SLASH_BPS: u64 = 100;
const MAX_SLASH_BPS: u64 = 5_000;
const MAX_WINDOW: u64 = 3_600;
/// The asset classes a rule set holds a tolerance for, in the engine's `AssetClass` order.
const CLASSES: usize = 8;

/// `PriceVote`'s terms, rule bounds and first rule set.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PriceVote {
    commit: u64,
    reveal: u64,
    quorum_bps: u64,
    slash_bps: u64,
    min_window: u64,
    max_window: u64,
    max_tolerance_bps: u64,
    window: u64,
    tolerance_bps: Vec<u64>,
}

#[test]
fn the_price_vote_values_are_the_decided_and_calibrated_ones() {
    let vote = inputs().price_vote;
    // #1677: commit and reveal 12 hours each, a quorum of 20% of total stake, losers slashed 10%.
    assert_eq!((vote.commit, vote.reveal), (12 * 3_600, 12 * 3_600));
    assert_eq!((vote.quorum_bps, vote.slash_bps), (2_000, 1_000));
    // The watcher calibration (#2129): trades within 30 s either side of the quote, crypto at 15 bps. The other classes
    // stay at their `max_divergence_bps` (FX 5, the others 10) until it measures them.
    assert_eq!(vote.window, 30);
    assert_eq!(vote.tolerance_bps, [5, 10, 10, 10, 10, 10, 10, 15]);
}

#[test]
fn the_price_vote_accepts_its_values() {
    let vote = inputs().price_vote;
    assert!((MIN_PERIOD..=MAX_PERIOD).contains(&vote.commit));
    assert!((MIN_PERIOD..=MAX_PERIOD).contains(&vote.reveal));
    assert!((1..=10_000).contains(&vote.quorum_bps));
    assert!((UNREVEALED_SLASH_BPS..=MAX_SLASH_BPS).contains(&vote.slash_bps));
    assert!(1 <= vote.min_window && vote.min_window <= vote.max_window && vote.max_window <= MAX_WINDOW);
    assert!((1..=10_000).contains(&vote.max_tolerance_bps));
    assert!((vote.min_window..=vote.max_window).contains(&vote.window));
    assert_eq!(vote.tolerance_bps.len(), CLASSES);
    assert!(vote.tolerance_bps.iter().all(|bps| (1..=vote.max_tolerance_bps).contains(bps)));
}

#[test]
fn the_runbooks_price_vote_deployment_carries_the_inputs() {
    let vote = inputs().price_vote;
    let tolerances = vote.tolerance_bps.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
    let args = format!(
        "--constructor-args $VAULT $BOND_ESCROW \"({},{},{},{})\" \"({},{},{})\" \"({},[{tolerances}])\"",
        vote.commit,
        vote.reveal,
        vote.quorum_bps,
        vote.slash_bps,
        vote.min_window,
        vote.max_window,
        vote.max_tolerance_bps,
        vote.window
    );
    let runbook = fs::read_to_string(RUNBOOK).unwrap();
    let line = runbook
        .lines()
        .find(|line| line.contains("PriceVote.sol:PriceVote"))
        .expect("the runbook deploys the price vote");
    assert!(line.trim().ends_with(&args), "the runbook's price vote deployment lacks `{args}`");
    let moving = fs::read_to_string(MOVE).unwrap();
    assert!(
        moving.contains("(deploy-and-rollback.md#deploy-the-price-vote)"),
        "the move does not deploy the price vote"
    );
    assert!(
        moving.contains("\"[$FAULT_PROOF,$INPUT_PROOF,$AVAILABILITY,$PRICE_VOTE]\""),
        "the launch vault does not name the price vote among its dispute contracts"
    );
    assert!(
        moving.contains("[price_vote]\ncontract = \"0x...\"         # $PRICE_VOTE"),
        "the launch release does not name the price vote, so the trading server raises no price_challenged"
    );
    assert!(moving.contains("(watcher.md#price-challenges)"), "the opening does not check the owner's voter");
}
