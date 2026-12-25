//! The scenario node's stop, and its restarts under another signer: a promotion's standby key over the same log, and
//! a takeover's, which cuts the log back to the vault's finalized checkpoint first, as the next signer's start does.
//! Each mines past Anvil's finality lag first, so the vault's finalized checkpoint, which the start anchors its log at,
//! is its latest, and starts with none of the host files its predecessor kept beside the log, which the next signer's
//! host does not hold: the custody watcher scans again from what the engine's state records, and the checkpoint
//! worker reserves its relayer's next nonce afresh.

use std::sync::Arc;

use serde_json::json;

use super::super::chain::Chain;
use super::Node;
use crate::checkpoints::staking_scenario::access::Source;
use crate::tee::EnclaveKey;

impl Node {
    /// Stops the checkpoint worker, the operator list's reader and the custody watcher, and drains the
    /// sequencer. Returns the screening source, for a node that resumes.
    pub(in crate::custody::tests::election_scenario) async fn stop(self) -> Option<Source> {
        if let Some(api) = self.api {
            api.abort();
            let _ = api.await;
        }
        if let Some((asking, _)) = self.asking {
            asking.abort();
            let _ = asking.await;
        }
        if let Some(operators) = self.operators {
            operators.abort();
            let _ = operators.await;
        }
        if let Some((poster, status)) = self.checkpoints {
            poster.abort();
            let _ = poster.await;
            status.abort();
            let _ = status.await;
        }
        self.custody.abort();
        let _ = self.custody.await;
        drop(self.state);
        self.sequencer.await.unwrap().unwrap();
        self.history.abort();
        let _ = self.history.await;
        self.tracking.abort();
        self.access
    }

    /// Stops this node and starts it again over the same log, clock and screening source under `key`, the signer a
    /// promotion installed, posting checkpoints if it did. The start keeps the log through the vault's checkpoint,
    /// the last entry another key's journal leaves it to authenticate.
    pub(in crate::custody::tests::election_scenario) async fn restart_as(
        self,
        chain: &Chain,
        key: Arc<EnclaveKey>,
    ) -> Self {
        let (posting, dir, clock) = (self.posting, self.dir.clone(), self.clock.clone());
        let access = self.stop().await;
        finalize_latest(chain).await;
        forget_cursors(&dir).await;
        Self::launch(chain, key, posting, Some((dir, clock, access)), None).await
    }

    /// Stops this node and starts it under `key`, the next signer, through its takeover start's cut
    /// (`node::keys::cut_to_finalized_anchor`): the log cut back to the vault's finalized checkpoint, the rollback that
    /// drops kept beside it first, so the log records it before any other command and every market reopens through
    /// its pre-open window. Returns the node and the rollback the cut kept.
    pub(in crate::custody::tests::election_scenario) async fn take_over(
        self,
        chain: &Chain,
        key: Arc<EnclaveKey>,
    ) -> (Self, Option<engine_core::pre_open::Rollback>) {
        let (posting, dir, clock) = (self.posting, self.dir.clone(), self.clock.clone());
        let access = self.stop().await;
        finalize_latest(chain).await;
        let reader = super::setup::poster(chain, &dir, &key, chain.accounts[9]);
        let ours = engine_core::types::AccountId(key.address());
        let kept = crate::node::cut_against(&dir, ours, &reader.chain).await.expect("the takeover's cut");
        forget_cursors(&dir).await;
        (Self::launch(chain, key, posting, Some((dir, clock, access)), None).await, kept)
    }
}

/// Mines past Anvil's finality lag, two epochs of 32 slots, so its finalized block is its latest.
async fn finalize_latest(chain: &Chain) {
    chain.rpc("anvil_mine", json!(["0x41"])).await;
}

/// Removes the custody watcher's deposit and staking cursors beside the log in `dir` (`setup::custody_section`),
/// which name seqs a cut drops, and the checkpoint worker's submission reservation, the predecessor's work.
async fn forget_cursors(dir: &std::path::Path) {
    // The watcher stores its cursors on blocking threads, which outlive the task's abort: a write already started
    // lands after the stop, so each is removed again until a second passes with none.
    for _ in 0..10 {
        for cursor in ["custody.json", "staking.json", "checkpoint-submission.json"] {
            match std::fs::remove_file(dir.join(cursor)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                removed => removed.expect("the cursor is removed"),
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}
