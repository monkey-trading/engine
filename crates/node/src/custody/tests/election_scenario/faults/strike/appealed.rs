//! This module holds the appeal dev scenario, which `scripts/dev-bond-appeal.sh` runs. It runs on the stage of the
//! proof scenarios (`watched`). The vault's store records its holds. The vault lists a `PriceVote` among its dispute
//! contracts, and the price vote takes its bonds through a bond escrow at the interim bonds. The timelock also lists a
//! `BondAppeal` over the vault and the price vote, with the shortest appeal period, a day. The appeal takes the price
//! vote's terms, a minute each to commit and reveal, which the scenario warps past. A, B and C bond 2,000 MONKEY each.
//! Each vote reserves a tenth of the voter's weight, as the price vote's do. A liveness promotion makes a member's
//! standby key epoch 2's signer, and a heartbeat binds that member's assignment under epoch 2. It checks:
//! 1. a checkpoint that epoch 2's key signs at the node's last seq names the member's assignment. The other two members
//!    judge a quote in it outside and uphold a challenge of it. The vote strikes epoch 2 and slashes the member's whole
//!    self-bond. It pays the challenger half and holds the other half for the member's appeal;
//! 2. the member appeals the held half on the grounds of a vendor error, posting the price bond, and the other two
//!    members uphold the appeal. The held half returns to the member, and the member claims its bond back. The strike
//!    stands, and the challenger keeps its half.

use alloy::primitives::{Address, U256, keccak256};
use alloy::sol_types::{SolCall, SolValue};

use crate::checkpoints::scenario::deploy;
use crate::custody::tests::election_scenario::chain::{Chain, approveCall, mintCall};
use crate::custody::tests::election_scenario::faults::signerEpochCall;
use crate::custody::tests::election_scenario::faults::strike::artefacts::{
    self, balanceOfCall, epochStruckCall, forge, hasCheckpointAtCall,
};
use crate::custody::tests::election_scenario::faults::strike::artefacts::{
    holdOfCall, latestRootCall, latestSeqCall, lockedBondCall, totalSupplyCall,
};
use crate::custody::tests::election_scenario::faults::strike::stage;
use crate::custody::tests::election_scenario::faults::strike::watched::{Proving, event, proving_on};
use crate::custody::tests::election_scenario::monkey;
use crate::vote::chain::{UPHELD, challengeCountCall, challengeOfCall};

/// The calls the scenario makes to the price vote, the store, the escrow and the appeal contract, and the events it
/// reads, as `contracts/src/` declares them.
mod abi {
    alloy::sol! {
        struct Named { uint64 seq; uint32 market; string source; string mid; uint64 ts; string contractCode; }
        function challenge(uint64 checkpointSeq, Named quote, uint256 expectedRules, uint256 maxBond)
            external
            returns (uint256 id);
        function rulesVersion() external view returns (uint256);
        function addDisputeContract(address account) external;
        function bondOf(uint8 kind) external view returns (uint256);
        function appeal(address source, uint256 holdId, uint8 grounds, uint256 maxBond) external returns (uint256 id);
        function appealOf(address source, uint256 holdId) external view returns (uint256);
        function commitmentOf(uint256 id, address voter, uint8 answer, bytes32 salt) external view returns (bytes32);
        function commit(uint256 id, bytes32 commitment) external;
        function reveal(uint256 id, uint8 answer, bytes32 salt) external;
        function resolve(uint256 id) external;
        function claimBond(uint256 id) external;
        event Appealed(
            uint256 indexed id,
            address indexed source,
            uint256 indexed holdId,
            address member,
            uint8 grounds,
            uint256 bond,
            uint64 snapshotBlock,
            uint64 commitEnds,
            uint64 revealEnds
        );
        event Resolved(uint256 indexed id, uint8 status, uint256 uphold, uint256 reject, uint256 revealed);
    }
}

use abi::{
    Appealed, Named, Resolved, addDisputeContractCall, appealCall, appealOfCall, bondOfCall, challengeCall,
    claimBondCall, commitCall, commitmentOfCall, resolveCall, revealCall, rulesVersionCall,
};

/// The appeal period: a day, the least the contract takes.
const APPEAL_SECS: u64 = 86_400;
/// The escrow's kind of a price bond.
const PRICE: u8 = 1;
/// A price vote's answer that the quote lay outside its tolerance.
const OUTSIDE: u8 = 1;
/// An appeal's grounds of a data vendor's error, its answer to uphold it and its status once upheld.
const VENDOR_ERROR: u8 = 1;
const UPHOLD: u8 = 1;
const APPEAL_UPHELD: u8 = 2;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Anvil and compiled contracts; scripts/dev-bond-appeal.sh runs it"]
async fn dev_scenario_a_struck_member_appeals_the_held_half_and_stakers_uphold_it() {
    let _tracing = tracing::subscriber::set_default(
        tracing_subscriber::fmt().with_ansi(false).with_writer(std::io::stderr).finish(),
    );
    let Proving { chain, member, key2, seq, sealed, held, store, .. } = proving_on("bond-appeal", true).await;
    let mut chain = chain;
    let contracts = chain.availability.expect("the dispute contracts");
    let (vote, escrow) = (contracts.price_vote.expect("the price vote"), contracts.escrow);
    let args = (chain.vault, vote, APPEAL_SECS).abi_encode_params();
    let appeals = deploy(&chain.provider, chain.accounts[0], "BondAppeal.sol/BondAppeal.json", &args).await;
    chain.govern_each(vec![(store, addDisputeContractCall { account: appeals }.abi_encode())]).await;
    let voters: Vec<Address> = chain.accounts[2..5].iter().copied().filter(|account| *account != member).collect();
    assert_eq!(voters.len(), 2, "the other two members vote");
    println!("PASS: the timelock named BondAppeal {appeals} among the vault's dispute contracts");

    // 1. A checkpoint epoch 2's key signs at the node's last seq names the member's assignment. The other two members
    //    uphold a challenge of a quote in it.
    let parent = (chain.view(chain.vault, latestSeqCall {}).await, chain.view(chain.vault, latestRootCall {}).await);
    let signed = forge(&chain, (key2.as_ref(), 2), &sealed, parent, held, (chain.accounts[7], U256::ZERO)).await;
    artefacts::post(&chain, chain.accounts[7], &signed).await;
    let challenger = chain.impersonated("the price challenger").await;
    let price_bond = chain.view(escrow, bondOfCall { kind: PRICE }).await;
    chain.send(chain.accounts[0], chain.usdc, mintCall { to: challenger, amount: price_bond }.abi_encode()).await;
    chain.send(challenger, chain.usdc, approveCall { spender: vote, amount: price_bond }.abi_encode()).await;
    let quote = Named {
        seq,
        market: 1,
        source: "coinbase".into(),
        mid: "100000".into(),
        ts: sealed.stamp,
        contractCode: String::new(),
    };
    let rules = chain.view(vote, rulesVersionCall {}).await;
    let call = challengeCall { checkpointSeq: seq, quote, expectedRules: rules, maxBond: price_bond };
    chain.send(challenger, vote, call.abi_encode()).await;
    let id = chain.view(vote, challengeCountCall {}).await;
    let opening = chain.view(vote, challengeOfCall { id }).await.opening;
    vote_through(&chain, vote, (id, OUTSIDE), &voters, (opening.commitEnds, opening.revealEnds)).await;
    let bond = chain.view(chain.staking, lockedBondCall { candidate: member }).await;
    assert_eq!(bond, monkey(stage::BOND));
    let supply = chain.view(chain.monkey, totalSupplyCall {}).await;
    // With room for the promotion the strike asks for.
    artefacts::send(&chain, chain.accounts[1], vote, resolveCall { id }.abi_encode()).await;
    let resolved = chain.view(vote, challengeOfCall { id }).await.opening;
    assert_eq!((resolved.outcome, resolved.member), (UPHELD, member), "upheld, naming the member");
    assert!(chain.view(chain.staking, lockedBondCall { candidate: member }).await.is_zero(), "the whole bond");
    let hold = chain.view(vote, holdOfCall { holdId: U256::from(1) }).await;
    let half = bond / U256::from(2);
    assert_eq!((hold.member, hold.epoch, hold.released), (member, 2, false), "{hold:?}");
    assert_eq!(U256::from(hold.amount), half, "half held for an appeal");
    assert_eq!(chain.view(chain.monkey, balanceOfCall { account: vote }).await, half, "the price vote holds it");
    assert_eq!(chain.view(chain.monkey, balanceOfCall { account: challenger }).await, bond - half, "the rest paid");
    assert_eq!(chain.view(chain.monkey, totalSupplyCall {}).await, supply, "nothing burned yet");
    assert_strike_stands(&chain, store, seq).await;
    println!(
        "PASS: the other two members upheld challenge {id}: epoch 2 struck, the member's {} MONKEY self-bond slashed, \
         half paid to the challenger and half held in the price vote",
        stage::BOND
    );

    // 2. The member appeals the held half on the grounds of a vendor error, and the other two members uphold it.
    let price_bond = chain.view(escrow, bondOfCall { kind: PRICE }).await;
    chain.send(chain.accounts[0], chain.usdc, mintCall { to: member, amount: price_bond }.abi_encode()).await;
    chain.send(member, chain.usdc, approveCall { spender: appeals, amount: price_bond }.abi_encode()).await;
    let usdc = chain.view(chain.usdc, balanceOfCall { account: member }).await;
    let held_by_member = chain.view(chain.monkey, balanceOfCall { account: member }).await;
    let appeal = appealCall { source: vote, holdId: U256::from(1), grounds: VENDOR_ERROR, maxBond: price_bond };
    // An appeal comes in a later second than its hold.
    chain.mine_at(chain.latest_timestamp().await + 1).await;
    let receipt = chain.send(member, appeals, appeal.abi_encode()).await;
    let appealed = event::<Appealed>(&receipt);
    assert_eq!((appealed.member, appealed.bond), (member, price_bond), "the member posts the price bond");
    let appeal_id = appealed.id;
    assert_eq!(chain.view(appeals, appealOfCall { source: vote, holdId: U256::from(1) }).await, appeal_id);
    let posted = chain.view(chain.usdc, balanceOfCall { account: member }).await;
    assert_eq!(usdc - posted, price_bond, "the bond taken");
    vote_through(&chain, appeals, (appeal_id, UPHOLD), &voters, (appealed.commitEnds, appealed.revealEnds)).await;
    let receipt = chain.send(chain.accounts[1], appeals, resolveCall { id: appeal_id }.abi_encode()).await;
    assert_eq!(event::<Resolved>(&receipt).status, APPEAL_UPHELD, "the appeal is upheld");
    let returned = chain.view(chain.monkey, balanceOfCall { account: member }).await - held_by_member;
    assert_eq!(returned, half, "the held half returns to the member");
    chain.send(chain.accounts[1], appeals, claimBondCall { id: appeal_id }.abi_encode()).await;
    assert_eq!(chain.view(chain.usdc, balanceOfCall { account: member }).await, usdc, "and the member claims the bond");
    assert!(chain.view(vote, holdOfCall { holdId: U256::from(1) }).await.released, "the hold is released");
    assert!(chain.view(chain.monkey, balanceOfCall { account: vote }).await.is_zero());
    assert_eq!(chain.view(chain.monkey, balanceOfCall { account: challenger }).await, bond - half, "the challenger's");
    assert_eq!(chain.view(chain.monkey, totalSupplyCall {}).await, supply, "nothing burned");
    assert_strike_stands(&chain, store, seq).await;
    println!(
        "PASS: the member appealed the held half and the other two members upheld appeal {appeal_id}: the {} MONKEY \
         and the {} USDC bond returned to the member, while the strike stands and the challenger keeps its half",
        half / monkey(1),
        price_bond / U256::from(1_000_000u64)
    );
}

/// Has each of `voters` commit `answer` in vote `id` of `contract`, a price vote or the appeal contract, reveal it once
/// the chain reaches `commit_ends`, and moves the chain to `reveal_ends`.
async fn vote_through(
    chain: &Chain,
    contract: Address,
    (id, answer): (U256, u8),
    voters: &[Address],
    (commit_ends, reveal_ends): (u64, u64),
) {
    for voter in voters {
        let salt = keccak256(voter.abi_encode());
        let commitment = chain.view(contract, commitmentOfCall { id, voter: *voter, answer, salt }).await;
        chain.send(*voter, contract, commitCall { id, commitment }.abi_encode()).await;
    }
    chain.mine_at(commit_ends.max(chain.latest_timestamp().await + 1)).await;
    for voter in voters {
        let salt = keccak256(voter.abi_encode());
        chain.send(*voter, contract, revealCall { id, answer, salt }.abi_encode()).await;
    }
    chain.mine_at(reveal_ends.max(chain.latest_timestamp().await + 1)).await;
}

/// Checks the strike of epoch 2 stands: the epoch is struck, the checkpoint at `seq` is refused, and the vault runs
/// under epoch 3.
async fn assert_strike_stands(chain: &Chain, store: Address, seq: u64) {
    assert!(chain.view(store, epochStruckCall { epoch: 2 }).await, "epoch 2 is struck");
    assert!(!chain.view(store, hasCheckpointAtCall { seq }).await, "the checkpoint is refused");
    assert_eq!(chain.view(chain.vault, signerEpochCall {}).await, 3, "the strike promoted the next member");
}
