//! The price vote dev scenario, which `scripts/dev-price-vote.sh` runs. On Anvil, the vault names its holds and a
//! `PriceVote` over a bond escrow at the interim bonds among its dispute contracts, with the contract's shortest commit
//! and reveal periods, a minute each, which the scenario warps past, and the deployment's quorum, slash and first rule
//! set; the registry follows the vault and the vault names the registry, whose `Staking` weighs the votes. Three stakers
//! stake MONKEY 50:30:20, and a dev node posts its checkpoints over a log of BTC-USD prices from Coinbase and Kraken.
//! Each staker runs the voter `engine vote` runs, through the custody quorum, with its own key and data directory, the
//! node's log as its copy, and its own loopback stand-in for Coinbase's published trades; the node's price vote watch
//! reads the vote through the custody quorum too. It checks:
//! 1. a challenge of an honest Coinbase quote holds its checkpoint, `challengeOf` decodes as the voter reads it to the
//!    challenge the scenario opened, and the node raises `price_challenged`; every stand-in agrees with the log, so each
//!    voter commits its whole stake and reveals inside; a voter resolves it rejected, the hold ends, the bond is
//!    forfeited to the voters, who claim it pro rata and pay their USDC out of the escrow to their own accounts, and the
//!    alert resolves;
//! 2. a challenge of another honest quote while no voter runs gets no vote: once both windows pass anyone resolves it
//!    inconclusive without a quorum, the hold ends, and the bond, doubled by the lost challenge, comes back less the
//!    inconclusive forfeit, which, with no member named, the vault books as house capital, paying no voter;
//! 3. a challenge of a third quote, which the first two stakers' stand-ins contradict by 1% and the third's agrees
//!    with: the first two answer outside, 80% of the weight, and the third inside; a voter resolves it upheld, the
//!    checkpoint's epoch is struck and the signer retired, the bond, doubled again, returns to the challenger, the third
//!    staker's commitment is settled and slashed 10% of its weight, which the node mirrors, and the first two claim the
//!    slashed MONKEY pro rata; the voters' payouts leave the challenger's credit in the escrow and its account as they
//!    were;
//! 4. the node's log replays to its roots, with the slashed voter's stake as the node holds it.

mod challenges;
mod stakers;
mod venue;
mod watched;

use std::sync::Arc;
use std::time::Duration;

use alloy::primitives::{Address, U256};
use alloy::sol;
use alloy::sol_types::SolCall;
use engine_core::emissions::TokenUnits;
use engine_core::types::AccountId;
use k256::ecdsa::SigningKey;
use tokio::sync::mpsc::UnboundedReceiver;

use super::availability::custody;
use super::chain::price_vote::SLASH_BPS;
use super::chain::{Chain, approveCall, mintCall};
use super::node::Node;
use crate::custody::StandbyReader;
use crate::price_challenges::Watch;
use crate::sequencer::replay_path;
use crate::tee::EnclaveKey;
use crate::test_support::{Alert, capture_alerts_and_resolutions_printed, wait_for};
use crate::vote::chain::{Answer, REJECTED, RESOLVED, UPHELD, Vote, resolveCall, voteOfCall};
use challenges::{
    PRICE, balanceOfCall, bondOfCall, challenge_of, checkpointSignerCall, claimableCall, covering, hasCheckpointAtCall,
    holdsAtCall, open, price, reservedCall, stakesCall, totalDepositedCall,
};
use stakers::{Staker, poll};

sol! {
    function setCustody(address vault_, address schedule_) external;
    function setRegistry(address registry_) external;
}

/// The store's challenge window: ten minutes, past a vote's two.
const WINDOW_SECS: u64 = 600;
/// The stakers' keys' bytes and their stakes in MONKEY, 50:30:20.
const STAKERS: [(u8, u64); 3] = [(0x61, 50_000), (0x62, 30_000), (0x63, 20_000)];
/// The price bond's base, 25,000 USDC, the interim value (`[bond_escrow]` in `ops/runbooks/production-deployment.toml`).
const PRICE_BOND: u64 = 25_000_000_000;
/// The share of an inconclusive challenge's bond the escrow forfeits: 20%.
const INCONCLUSIVE_FORFEIT_BPS: u64 = 2_000;
/// A resolved challenge's `Outcome` with neither side's majority.
const INCONCLUSIVE: u8 = 3;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Anvil and compiled contracts; scripts/dev-price-vote.sh runs it"]
async fn dev_scenario_stakers_reject_an_honest_quote_and_uphold_a_false_one() {
    let (_tracing, mut alerts, mut resolutions) = capture_alerts_and_resolutions_printed();
    let signing = Arc::new(EnclaveKey::generate());
    let deployer = SigningKey::from_slice(&[0x42; 32]).expect("the dev operator key");
    let mut chain = Chain::start_with_price_vote(&signing, &deployer, WINDOW_SECS).await;
    // The node names the operator's ML-DSA-65 key, so its log runs the latest version, which mirrors a slash.
    chain.hybrid_operator = true;
    let contracts = chain.availability.expect("the dispute contracts");
    let vote = contracts.price_vote.expect("the price vote");
    // The registry follows the vault, and the vault names the registry, whose staking contract weighs the votes.
    let calls = vec![
        (chain.registry, setCustodyCall { vault_: chain.vault, schedule_: Address::ZERO }.abi_encode()),
        (chain.vault, setRegistryCall { registry_: chain.registry }.abi_encode()),
    ];
    chain.govern_each(calls).await;
    let mut node = Node::start_posting_checkpoints(&chain, signing.clone()).await;
    let custody = custody(&chain, &node);
    let mut stakers = Vec::new();
    for staker in STAKERS {
        stakers.push(Staker::start(&chain, &custody, (vote, contracts.log_heads), &node.dir, staker).await);
    }
    let total = stakers.iter().fold(U256::ZERO, |total, staker| total + staker.stake);
    let challenger = chain.impersonated("price challenger").await;
    let funds = U256::from(7 * PRICE_BOND);
    chain.send(chain.accounts[0], chain.usdc, mintCall { to: challenger, amount: funds }.abi_encode()).await;
    chain.send(challenger, chain.usdc, approveCall { spender: vote, amount: funds }.abi_encode()).await;
    let reader = StandbyReader::connect_named(&custody, contracts.log_heads, "price_vote").expect("the node's reader");
    let mut watch = Watch::new(reader, vote, Duration::from_secs(1));
    watch.step().await.expect("the node's watch reads the vote");
    assert!(raised(&mut alerts).is_empty(), "no challenge, no alert");
    let escrow = contracts.escrow;

    // 1. A challenge of an honest quote, which every stand-in agrees with: rejected, and the bond paid to the voters.
    let quote = price(&mut node, "100000").await;
    for staker in &stakers {
        staker.venue.trade_around(quote.ts, "100000");
    }
    let checkpoint = covering(&chain, &mut node, quote.seq).await;
    let bond = chain.view(escrow, bondOfCall { kind: PRICE }).await;
    assert_eq!(bond, U256::from(PRICE_BOND), "the base price bond");
    let id = open(&chain, (vote, challenger), checkpoint, &quote, total).await;
    assert_eq!(chain.view(contracts.holds, holdsAtCall { seq: checkpoint }).await, U256::from(1), "the hold");
    watch.step().await.expect("the node's watch reads the vote");
    assert_eq!(raised(&mut alerts), [(id, checkpoint)], "the node's alert");
    println!(
        "PASS: a challenge of the Coinbase quote at seq {} holds checkpoint {checkpoint}, the voter decodes it as opened \
         and the node raises price_challenged",
        quote.seq
    );
    let answers = vote_through(&chain, &mut stakers, vote, id).await;
    assert_eq!(answers, [Answer::Inside as u8; 3], "every stand-in agrees with the log");
    let shares: Vec<U256> = stakers.iter().map(|staker| bond * staker.stake / total).collect();
    let mut before = Vec::new();
    for staker in &stakers {
        before.push(chain.view(chain.usdc, balanceOfCall { account: staker.address }).await);
    }
    let expected: Vec<U256> = before.iter().zip(&shares).map(|(held, share)| held + share).collect();
    // A voter claims its share, which credits the escrow, then pays the credit out to its account at its next poll.
    wait_for("the voters to resolve, claim the forfeited bond and pay it out", async {
        loop {
            poll(&mut stakers).await;
            let (mut claimed, mut held) = (Vec::new(), Vec::new());
            for staker in &stakers {
                claimed.push(vote_of(&chain, vote, id, staker.address).await.claimedUsdc);
                held.push(chain.view(chain.usdc, balanceOfCall { account: staker.address }).await);
            }
            if claimed == shares && held == expected {
                break;
            }
        }
    })
    .await;
    let resolved = challenge_of(&chain, vote, id).await;
    assert_eq!((resolved.opening.status, resolved.opening.outcome), (RESOLVED, REJECTED), "rejected");
    assert_eq!(resolved.tally.forfeited, bond, "the whole bond forfeited to the inside voters");
    assert_eq!(chain.view(contracts.holds, holdsAtCall { seq: checkpoint }).await, U256::ZERO, "the hold ends");
    for staker in &stakers {
        let credit = chain.view(escrow, claimableCall { recipient: staker.address }).await;
        assert_eq!(credit, U256::ZERO, "the voter's credit paid out to its account");
        assert_eq!(chain.view(chain.staking, reservedCall { account: staker.address }).await, U256::ZERO);
    }
    assert_eq!(chain.view(escrow, claimableCall { recipient: challenger }).await, U256::ZERO, "the bond is lost");
    watch.step().await.expect("the node's watch reads the vote");
    assert_eq!(ended(&mut resolutions), [(id, "rejected")], "the node's alert resolves");
    println!(
        "PASS: every voter answered inside; challenge {id} was rejected, the hold ended, and the voters paid the \
         {bond} USDC bond pro rata out of the escrow to their accounts: {shares:?}"
    );

    // 2. A challenge no voter answers: inconclusive without a quorum, and the bond back less the forfeit.
    let bond = chain.view(escrow, bondOfCall { kind: PRICE }).await;
    assert_eq!(bond, U256::from(2 * PRICE_BOND), "the lost challenge doubled the bond");
    let quote = price(&mut node, "100100").await;
    let checkpoint = covering(&chain, &mut node, quote.seq).await;
    let id = open(&chain, (vote, challenger), checkpoint, &quote, total).await;
    watch.step().await.expect("the node's watch reads the vote");
    assert_eq!(raised(&mut alerts), [(id, checkpoint)], "the node's alert");
    let ends = challenge_of(&chain, vote, id).await.opening.revealEnds;
    chain.mine_at(ends.max(chain.latest_timestamp().await + 1)).await;
    let vault_usdc = chain.view(chain.usdc, balanceOfCall { account: chain.vault }).await;
    let deposited = chain.view(chain.vault, totalDepositedCall {}).await;
    chain.send(chain.accounts[1], vote, resolveCall { id: U256::from(id) }.abi_encode()).await;
    let resolved = challenge_of(&chain, vote, id).await;
    let opening = &resolved.opening;
    assert_eq!((opening.status, opening.outcome, opening.quorum), (RESOLVED, INCONCLUSIVE, false), "no quorum");
    let forfeit = bond * U256::from(INCONCLUSIVE_FORFEIT_BPS) / U256::from(10_000);
    assert_eq!((resolved.tally.forfeited, opening.member), (forfeit, Address::ZERO), "the forfeit, no member named");
    let held = chain.view(chain.usdc, balanceOfCall { account: chain.vault }).await - vault_usdc;
    let booked = chain.view(chain.vault, totalDepositedCall {}).await - deposited;
    assert_eq!((held, booked), (forfeit, forfeit), "the forfeit reaches the vault, booked as house capital");
    assert_eq!(chain.view(escrow, claimableCall { recipient: chain.vault }).await, U256::ZERO, "none left credited");
    assert_eq!(chain.view(contracts.holds, holdsAtCall { seq: checkpoint }).await, U256::ZERO, "the hold ends");
    let returned = chain.view(escrow, claimableCall { recipient: challenger }).await;
    assert_eq!(returned, bond - forfeit, "the bond back less the inconclusive forfeit");
    for (staker, paid) in stakers.iter().zip(&expected) {
        assert_eq!(vote_of(&chain, vote, id, staker.address).await.counted, U256::ZERO, "no voter ran");
        let usdc = chain.view(chain.usdc, balanceOfCall { account: staker.address }).await;
        let credit = chain.view(escrow, claimableCall { recipient: staker.address }).await;
        assert_eq!((usdc, credit), (*paid, U256::ZERO), "no voter paid");
    }
    watch.step().await.expect("the node's watch reads the vote");
    assert_eq!(ended(&mut resolutions), [(id, "without a quorum")], "the node's alert resolves");
    println!(
        "PASS: challenge {id}, which no voter answered, resolved inconclusive without a quorum; the hold ended and the \
         {bond} USDC bond came back less the {forfeit} forfeit, which the vault booked as house capital"
    );

    // 3. A challenge of a quote two stand-ins contradict: upheld, the epoch struck, and the losing voter slashed.
    let bond = chain.view(escrow, bondOfCall { kind: PRICE }).await;
    assert_eq!(bond, U256::from(4 * PRICE_BOND), "the inconclusive challenge doubled the bond");
    let quote = price(&mut node, "100200").await;
    // 1% above the logged mid is far past crypto's 15 bps.
    for (staker, traded) in stakers.iter().zip(["101202", "101202", "100200"]) {
        staker.venue.trade_around(quote.ts, traded);
    }
    let checkpoint = covering(&chain, &mut node, quote.seq).await;
    let id = open(&chain, (vote, challenger), checkpoint, &quote, total).await;
    let challenger_usdc = chain.view(chain.usdc, balanceOfCall { account: challenger }).await;
    watch.step().await.expect("the node's watch reads the vote");
    assert_eq!(raised(&mut alerts), [(id, checkpoint)], "the node's alert");
    let answers = vote_through(&chain, &mut stakers, vote, id).await;
    let (outside, inside) = (Answer::Outside as u8, Answer::Inside as u8);
    assert_eq!(answers, [outside, outside, inside], "two stand-ins contradict the log");
    let pool = stakers[2].stake * U256::from(SLASH_BPS) / U256::from(10_000);
    let weight = stakers[0].stake + stakers[1].stake;
    let shares: Vec<U256> = stakers[..2].iter().map(|staker| pool * staker.stake / weight).collect();
    wait_for("the voters to resolve, settle the loser and claim the pool", async {
        loop {
            poll(&mut stakers).await;
            let mut claimed = Vec::new();
            for staker in &stakers[..2] {
                claimed.push(vote_of(&chain, vote, id, staker.address).await.claimedMonkey);
            }
            if claimed == shares {
                break;
            }
        }
    })
    .await;
    let resolved = challenge_of(&chain, vote, id).await;
    assert_eq!((resolved.opening.status, resolved.opening.outcome), (RESOLVED, UPHELD), "upheld");
    assert_eq!(resolved.tally.pool, pool, "the loser's slash is the pool");
    let store = crate::checkpoints::store::address(AccountId(chain.vault.into()));
    assert!(!chain.view(store, hasCheckpointAtCall { seq: checkpoint }).await, "the checkpoint is struck");
    assert_eq!(chain.view(chain.vault, checkpointSignerCall {}).await, Address::ZERO, "the signer retired");
    let back = chain.view(escrow, claimableCall { recipient: challenger }).await - returned;
    assert_eq!(back, bond, "the bond returned to the challenger's credit, which no voter's payout touched");
    let held = chain.view(chain.usdc, balanceOfCall { account: challenger }).await;
    assert_eq!(held, challenger_usdc, "the challenger's account unchanged by the voters' payouts");
    for (staker, paid) in stakers.iter().zip(&expected) {
        let usdc = chain.view(chain.usdc, balanceOfCall { account: staker.address }).await;
        assert_eq!(usdc, *paid, "an upheld challenge forfeits nothing, so the voter paid out no more USDC");
    }
    let loser = &stakers[2];
    let lost = vote_of(&chain, vote, id, loser.address).await;
    assert!(lost.settled && lost.slashed == pool, "the inside voter settled and slashed: {lost:?}");
    assert_eq!(chain.view(chain.staking, stakesCall { account: loser.address }).await, loser.stake - pool);
    for (staker, share) in stakers[..2].iter().zip(&shares) {
        assert_eq!(chain.view(chain.monkey, balanceOfCall { account: staker.address }).await, *share, "paid MONKEY");
        assert_eq!(chain.view(chain.staking, stakesCall { account: staker.address }).await, staker.stake);
    }
    for staker in &stakers {
        assert_eq!(chain.view(chain.staking, reservedCall { account: staker.address }).await, U256::ZERO);
    }
    let (account, left) = (AccountId(loser.address.into()), TokenUnits((loser.stake - pool).to()));
    node.wait("the node to mirror the slash", move |engine| engine.staked(account) == left).await;
    watch.step().await.expect("the node's watch reads the vote");
    assert_eq!(ended(&mut resolutions), [(id, "upheld")], "the node's alert resolves");
    assert!(raised(&mut alerts).is_empty(), "nothing more raised");
    println!(
        "PASS: two voters answered outside and one inside; challenge {id} was upheld, the epoch struck and the signer \
         retired, the {bond} USDC bond returned, the inside voter slashed {pool} MONKEY, which the node mirrors, and \
         the outside voters paid it pro rata: {shares:?}"
    );

    // 4. The node's log replays to its roots, with the slashed voter's stake as the node holds it.
    let live = node.query(move |engine| engine.staked(account)).await;
    let dir = node.dir.clone();
    node.stop().await;
    let replayed = replay_path(&dir).expect("the node's log replays");
    assert_eq!(replayed.engine.staked(account), live, "the replayed stake is the live one");
    println!(
        "PASS: the node's log replays to its roots, with the slashed voter's stake of {} as the node holds it",
        live.0
    );
}

/// Has the stakers' voters commit in challenge `id`, each counted its whole stake and reserving the slash of it, then
/// reveal once the chain reaches the commit window's end, and moves the chain to the reveal window's end; returns each
/// voter's revealed answer.
async fn vote_through(chain: &Chain, stakers: &mut [Staker], vote: Address, id: u64) -> Vec<u8> {
    wait_for("each voter to commit", async {
        loop {
            poll(stakers).await;
            let mut committed = true;
            for staker in stakers.iter() {
                committed &= !vote_of(chain, vote, id, staker.address).await.counted.is_zero();
            }
            if committed {
                break;
            }
        }
    })
    .await;
    for staker in stakers.iter() {
        let committed = vote_of(chain, vote, id, staker.address).await;
        let reserved = staker.stake * U256::from(SLASH_BPS) / U256::from(10_000);
        assert_eq!((committed.counted, committed.reserved), (staker.stake, reserved), "{}", staker.address);
    }
    let opening = challenge_of(chain, vote, id).await.opening;
    chain.mine_at(opening.commitEnds.max(chain.latest_timestamp().await + 1)).await;
    let mut answers = Vec::new();
    wait_for("each voter to reveal", async {
        loop {
            poll(stakers).await;
            answers.clear();
            for staker in stakers.iter() {
                answers.push(vote_of(chain, vote, id, staker.address).await.answer);
            }
            if !answers.contains(&0) {
                break;
            }
        }
    })
    .await;
    chain.mine_at(opening.revealEnds.max(chain.latest_timestamp().await + 1)).await;
    answers
}

/// `voter`'s commitment in challenge `id`, as the voter decodes it.
async fn vote_of(chain: &Chain, vote: Address, id: u64, voter: Address) -> Vote {
    chain.view(vote, voteOfCall { id: U256::from(id), voter }).await
}

/// Each `price_challenged` raised since the last call, as its challenge and checkpoint; no voter's alert may be among
/// what was raised.
fn raised(alerts: &mut UnboundedReceiver<Alert>) -> Vec<(u64, u64)> {
    let mut challenged = Vec::new();
    while let Ok(alert) = alerts.try_recv() {
        let name = alert["alert"].as_str();
        assert!(!name.starts_with("vote_"), "the voter raised {alert:?}");
        if name == "price_challenged" {
            challenged.push((alert["challenge"].parse().unwrap(), alert["seq"].parse().unwrap()));
        }
    }
    challenged
}

/// Each `price_challenged` resolved since the last call, as its challenge and how it ended, of the endings the node's
/// watch names.
fn ended(resolutions: &mut UnboundedReceiver<Alert>) -> Vec<(u64, &'static str)> {
    let mut ended = Vec::new();
    while let Ok(resolution) = resolutions.try_recv() {
        if resolution["alert_resolved"] != "price_challenged" {
            continue;
        }
        let message = &resolution["message"];
        let how = ["rejected", "without a quorum", "upheld"].into_iter().find(|how| message.contains(how));
        ended.push((resolution["challenge"].parse().unwrap(), how.unwrap_or("another ending")));
    }
    ended
}
