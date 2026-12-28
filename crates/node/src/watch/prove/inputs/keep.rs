//! The input proofs' keeps: each checkpoint the vault accepts inside its challenge window is kept with `InputProof`
//! (`InputProof.keep`), each poll's new ones in one transaction sent once and let go as an orphan, and a proof that can
//! pay sends a keep of its own checkpoints before it commits where a voted read shows them not kept.

use std::collections::BTreeSet;

use alloy::primitives::{B256, Bytes};
use alloy::sol_types::SolCall;
use tokio::time::Instant;
use tracing::{debug, info, warn};

use super::{KEEP_GAS, KEEP_GAS_EACH, KEEP_MOST, outcome};
use crate::checkpoints::store::latestPastWindowCall;
use crate::custody::Observed;
use crate::watch::chain::WatchChain;
use crate::watch::inputs::abi::keepCall;
use crate::watch::prove::state::InputsProof;
use crate::watch::prove::{Prover, RETRY_AFTER, send};

impl Prover {
    /// Keeps with `InputProof` the postings of `postings` not kept yet, at most `KEEP_MOST`, in one transaction sent
    /// once and let go as an orphan, which holds its nonce until it lands. A posting at or before the latest checkpoint
    /// past its challenge window, which no strike refuses, needs no keep. Once `pass_done`, the postings no longer read
    /// are let go. A read or a transaction that fails leaves them to the next poll.
    /// Error cases:
    /// - the progress cannot be kept (`ProgressUnsaved`)
    pub(super) async fn keep_postings(
        &mut self,
        chain: &impl WatchChain,
        observed: &Observed,
        postings: &BTreeSet<(u64, B256)>,
        pass_done: bool,
    ) -> anyhow::Result<()> {
        let Some(running) = self.inputs.as_mut() else { return Ok(()) };
        if pass_done {
            running.kept.retain(|posting| postings.contains(posting));
        }
        let fresh: Vec<(u64, B256)> =
            postings.iter().filter(|posting| !running.kept.contains(*posting)).take(KEEP_MOST).copied().collect();
        if fresh.is_empty() {
            return Ok(());
        }
        let store = self.deployment.store;
        let past = match chain
            .view(observed.at, "watch_past_window", store, latestPastWindowCall {}.abi_encode().into())
            .await
            .and_then(|out| Ok(latestPastWindowCall::abi_decode_returns(&out)?))
        {
            Ok(past) => past.found.then_some(past.seq),
            Err(e) => {
                debug!("the latest checkpoint past its window could not be read, so nothing is kept this poll: {e:#}");
                return Ok(());
            }
        };
        let seqs: BTreeSet<u64> =
            fresh.iter().map(|(seq, _)| *seq).filter(|seq| past.is_none_or(|past| *seq > past)).collect();
        if !seqs.is_empty() && !self.send_keep(chain, observed, seqs.into_iter().collect()).await? {
            return Ok(());
        }
        self.inputs.as_mut().expect("the input proofs run").kept.extend(fresh);
        Ok(())
    }

    /// Sends `InputProof.keep(seqs)`, kept as an orphan before it goes; whether it was signed.
    /// Error cases:
    /// - the progress cannot be kept (`ProgressUnsaved`)
    pub(super) async fn send_keep(
        &mut self,
        chain: &impl WatchChain,
        observed: &Observed,
        seqs: Vec<u64>,
    ) -> anyhow::Result<bool> {
        let contract = self.inputs.as_ref().expect("the input proofs run").contract;
        let floor = KEEP_GAS.saturating_add(KEEP_GAS_EACH.saturating_mul(seqs.len() as u64));
        let input: Bytes = keepCall { seqs: seqs.clone() }.abi_encode().into();
        let gas = send::gas_limit(chain, (self.account.address, contract), input.clone(), floor, 0).await;
        let sent = match self.sign(chain, observed.at, contract, input, gas).await {
            Ok(sent) => sent,
            Err(e) => {
                warn!("a keep of the checkpoints accepted could not be signed; it is tried at the next poll: {e:#}");
                return Ok(false);
            }
        };
        self.orphan(&sent);
        self.save()?;
        let transaction = sent.hash;
        info!(%transaction, ?seqs, "the checkpoints accepted are kept with the input proof");
        if let Err(e) = self.broadcast(chain, &sent).await {
            debug!(%transaction, "sending the keep failed; it is sent again as it waits: {e:#}");
        }
        Ok(true)
    }

    /// Whether every checkpoint `proof` reads is kept with the input proof at the agreed block `now`'s; a keep of those
    /// not kept is sent, once a `RETRY_AFTER`.
    /// Error cases:
    /// - a read has no quorum, or the progress cannot be kept
    pub(super) async fn inputs_kept(
        &mut self,
        chain: &impl WatchChain,
        now: &Observed,
        epoch: u64,
        proof: &InputsProof,
    ) -> anyhow::Result<bool> {
        let mut missing = Vec::new();
        for checkpoint in proof.fault.checkpoints() {
            if !outcome::kept(chain, now.at, proof.input_proof, checkpoint).await? {
                missing.push(checkpoint.seq);
            }
        }
        if missing.is_empty() {
            return Ok(true);
        }
        let running = self.inputs.as_mut().expect("the input proofs run");
        if running.keeping.get(&epoch).is_none_or(|sent| sent.elapsed() >= RETRY_AFTER)
            && self.send_keep(chain, now, missing).await?
        {
            self.inputs.as_mut().expect("the input proofs run").keeping.insert(epoch, Instant::now());
        }
        Ok(false)
    }
}
