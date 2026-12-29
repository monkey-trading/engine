//! The engine's input counters held to the contracts that count each source (`engine_core::inputs`): each counted
//! source's count and running hash are its contract's own at the frontier the log has consumed it to.

use alloy::primitives::{Address, U256};
use alloy::sol;
use engine_core::inputs::{InputCounter, InputSource};

use super::chain::Chain;
use super::node::Node;

sol! {
    function inputCount() external view returns (uint256);
    function inputHashAt(uint256 n) external view returns (bytes32);
    function depositInputs() external view returns (address);
}

/// Asserts the log counts exactly `sources`, each to the count and running hash its contract holds at the frontier
/// the log consumed it to: the vault's deposit counter at the finalised custody frontier's block, every other source at
/// the completed staking scan frontier's. Returns each source's count, in the digest's order.
pub(super) async fn assert_counted(chain: &Chain, node: &Node, sources: &[InputSource]) -> Vec<(InputSource, u64)> {
    // A scan completes past an event only after the command that mirrors it, and only once the node's clock reaches
    // its block's time: wait for the frontier the counts are read at to reach every event the log has consumed.
    node.wait("the staking scan to complete past every mirrored event", |engine| {
        engine.staking().is_some_and(|staking| {
            let completed = staking.completed_through.map(|checkpoint| checkpoint.block);
            staking.mirrored_through.is_none_or(|mirrored| completed.is_some_and(|block| block >= mirrored))
        })
    })
    .await;
    let (counters, custody, scanned) = node
        .query(|engine| {
            let scanned = engine.staking().and_then(|staking| staking.completed_through);
            (engine.input_counters().cloned(), engine.custody_checkpoint(), scanned)
        })
        .await;
    let counters = counters.expect("the custody watcher recorded the input counters");
    let counted: Vec<InputSource> =
        InputSource::ALL.into_iter().filter(|source| counters.get(*source).is_some()).collect();
    assert_eq!(counted, sources, "the sources the log counts: {counters:?}");
    let mut counts = Vec::new();
    for source in counted {
        let counter = counters.get(source).expect("counted");
        let (contract, block) = match source {
            InputSource::Vault => (chain.view(chain.vault, depositInputsCall {}).await, custody.map(|c| c.block)),
            InputSource::Staking => (chain.staking, scanned.map(|s| s.block)),
            InputSource::Registry => (chain.registry, scanned.map(|s| s.block)),
            InputSource::Schedule => (chain.schedule.expect("the scenario deploys it"), scanned.map(|s| s.block)),
            InputSource::Vote => (chain.vote.expect("the scenario deploys it").0, scanned.map(|s| s.block)),
            InputSource::FaultProof => (chain.fault_proof.expect("the node names it").0, scanned.map(|s| s.block)),
        };
        match block {
            Some(block) => {
                assert_eq!(counter_at(chain, contract, block).await, counter, "the {source}'s counter at {block}")
            }
            // With no frontier, the log has consumed nothing of the source.
            None => assert_eq!(counter, InputCounter::default(), "the {source}'s counter with no frontier"),
        }
        counts.push((source, counter.count));
    }
    counts
}

/// `contract`'s count and its running hash after them, read at block `number`.
async fn counter_at(chain: &Chain, contract: Address, number: u64) -> InputCounter {
    let tag = format!("{number:#x}");
    let count: u64 = chain.view_at(contract, inputCountCall {}, &tag).await.to();
    let hash = chain.view_at(contract, inputHashAtCall { n: U256::from(count) }, &tag).await;
    InputCounter { count, hash }
}
