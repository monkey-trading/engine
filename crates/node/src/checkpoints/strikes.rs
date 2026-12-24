//! Strikes the vault's checkpoint store records (`CheckpointStore.strike`): a dispute contract proved that a signer
//! epoch's key signed what the log does not support, and the vault refused that epoch's checkpoints inside their
//! challenge window with every one after them. The checkpoint worker reads each strike as its transaction lands, at
//! the latest block, and pages Critical `checkpoint_struck` naming the epoch, the first checkpoint refused and the
//! transaction. A strike that paused the vault retired its signer: when that is this node's key, from then the API
//! admits no client request (`limits::StrikeFreeze`), as the next signer resumes from the vault's checkpoint before
//! it and drops what this node sequences since. A node the next signer runs, which reads the same strike as it
//! starts, keeps admitting them.

use engine_core::eip712::B256;
use engine_core::types::AccountId;
use tracing::{debug, error, info};

use crate::checkpoints::{CheckpointChain, Poster};

/// How many blocks before the latest the first read looks back for a strike, so one that landed while the node
/// was starting is read: about an hour of Arbitrum's blocks.
pub(crate) const LOOKBACK_BLOCKS: u64 = 15_000;
/// The most blocks one read covers, under the providers' usual bound on a log query.
pub(crate) const SPAN_BLOCKS: u64 = 5_000;

/// A strike the vault's checkpoint store recorded (`CheckpointsStruck`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Strike {
    /// The signer epoch struck.
    pub epoch: u64,
    /// The epoch's signer.
    pub signer: AccountId,
    /// The first checkpoint the vault refused, with every one after it; meaningless when `refused` is zero.
    pub first_seq: u64,
    /// How many checkpoints the vault refused.
    pub refused: u64,
    /// The vault's latest checkpoint after the strike, none when it holds none.
    pub latest: Option<u64>,
    /// Whether the epoch's key was the vault's signer, which the vault retired, pausing withdrawals and claims.
    pub paused: bool,
    /// The transaction that carried the strike.
    pub transaction: B256,
}

/// The strikes one read found, in block order, and the block the next read starts from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Strikes {
    pub found: Vec<Strike>,
    pub next: u64,
}

impl<R: CheckpointChain> Poster<R> {
    /// Reads the strikes recorded from `cursor`, or from `LOOKBACK_BLOCKS` before the latest block on the first
    /// read, pages each, and freezes the API on one that retired this node's key; moves `cursor` past what it read.
    /// A read that fails is tried at the next tick, from the same block.
    pub(super) async fn watch_strikes(&self, cursor: &mut Option<u64>) {
        let strikes = match self.chain.strikes(*cursor).await {
            Ok(strikes) => strikes,
            Err(error) => {
                debug!("reading the checkpoint store's strikes failed: {error:#}");
                return;
            }
        };
        *cursor = Some(strikes.next);
        for strike in &strikes.found {
            self.report_strike(strike);
        }
    }

    /// Pages `strike`, which each read finds once as the cursor moves past it, and freezes the API when it retired
    /// this node's key: a strike that paused the vault retired the signer of the epoch it struck, whose address is the
    /// key's.
    fn report_strike(&self, strike: &Strike) {
        let latest = strike.latest.map_or_else(|| "none".to_owned(), |seq| seq.to_string());
        let ours = strike.paused && strike.signer == self.signer;
        if ours {
            self.struck.freeze();
        }
        let refusal = match strike.refused {
            0 => "refused no checkpoint".to_owned(),
            refused => format!("refused {refused} checkpoint(s) from seq {}", strike.first_seq),
        };
        let consequence = match (strike.paused, ours) {
            (true, true) => {
                "retired this node's signer and paused withdrawals and claims: the node takes no client request, and \
                 trading resumes under the next signer from the vault's latest checkpoint"
            }
            (true, false) => {
                "retired that epoch's signer, another key than this node's, and paused withdrawals and claims"
            }
            (false, _) => "left the signer in force",
        };
        error!(
            alert = "checkpoint_struck",
            epoch = strike.epoch,
            seq = strike.first_seq,
            transaction = %strike.transaction,
            "a dispute contract struck signer epoch {}: the vault {refusal}, its latest checkpoint is {latest}, and it {consequence}",
            strike.epoch
        );
        if ours {
            info!(epoch = strike.epoch, "client requests stopped: the vault retired this node's signer");
        }
    }
}

#[cfg(test)]
mod tests;
