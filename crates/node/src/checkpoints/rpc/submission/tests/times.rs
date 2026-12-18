//! The checkpoint store's times read at the observed block: a checkpoint's window end and when it stops being young.

use alloy::sol_types::SolCall;

use super::*;
use crate::checkpoints::rpc::submission::tests::fakes::CHAIN_TIME;
use crate::checkpoints::store::{payableFromCall, uncappedFromCall};
use crate::checkpoints::{CheckpointTimes, View};

/// The times of the checkpoints a read names come from the store at the observation's block, and a seq the store
/// holds no checkpoint at is left out; a claim's window end is the store's, and a seq it holds none at is an error.
#[tokio::test]
async fn checkpoint_times_are_the_stores_at_the_observed_block() {
    let dir = scratch_dir("checkpoint-times-rpc");
    let server = Server::start(&dir).await;
    let cp = checkpoint(10);
    {
        let mut state = server.state.lock().unwrap();
        state.latest = Some(cp.clone());
        state.finalized = Some(cp.clone());
        state.times.insert(10, (CHAIN_TIME + 3_600, CHAIN_TIME + 86_400));
    }
    let chain = rpc(&server.url, &dir);
    let at = chain.observe(View::Finalized, &[]).await.unwrap();
    let evidence = at.lifecycle.clone().unwrap();
    let reads = server.state.lock().unwrap().calls.len();
    let times = chain.checkpoint_times(&evidence, &[10, 11]).await.unwrap();
    assert_eq!(
        times,
        [CheckpointTimes { seq: 10, payable_from: CHAIN_TIME + 3_600, uncapped_from: CHAIN_TIME + 86_400 }]
    );
    let calls = server.state.lock().unwrap().calls[reads..].to_vec();
    let (payable, uncapped) = (hex::encode(payableFromCall::SELECTOR), hex::encode(uncappedFromCall::SELECTOR));
    let hash = evidence.block_hash;
    // Seq 11 reads zero and its second time is never asked for.
    assert_eq!(calls, [(payable.clone(), hash), (uncapped, hash), (payable, hash)]);

    assert_eq!(chain.payable_from(&at, 10).await.unwrap(), Some(CHAIN_TIME + 3_600));
    let error = chain.payable_from(&at, 11).await.unwrap_err().to_string();
    assert!(error.contains("no checkpoint at seq 11"), "{error}");
}
