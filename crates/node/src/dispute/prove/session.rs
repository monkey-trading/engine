//! This module feeds a step's SP1 proof to a verification session of `Sp1StepVerifier`, one transaction a call.
//!
//! The verifier checks a compressed proof across many transactions. A session starts from its genesis state. Each
//! transcript part advances a run of the session from a state the session has reached to the next state (`advance`).
//! Once the transcript is complete, the run's query groups are checked in any order (`query`), and the session
//! verifies once every query is checked. The session stores only the hash of each state it reached, so whoever
//! submits the next part passes the run's state back in.
//!
//! A side computes the states its proof's run reaches by calling each stage's `step`, a view, once for each part.
//! Those states depend only on the verifier, the program, the statement and the parts, so the side computes them once
//! and stores them (`Run`). Each call then reads which states the session has reached and which queries it has
//! checked, and sends the first transaction still missing. The calls are idempotent: a part or query group that
//! another transaction already submitted is never sent again, so a restart, a retry or a second side feeding the same
//! session does no harm.

use alloy::primitives::{Address, B256, Bytes, U256, keccak256};
use alloy::sol_types::{SolCall, SolValue};
use anyhow::{Context, ensure};

use crate::dispute::chain::{Due, Reads, Sends};
use crate::dispute::contract::sp1::{
    advanceCall, basefoldStageCall, gkrStageCall, headerStageCall, jaggedStageCall, queriesCheckedCall, queryCall,
    reachedCall, stepCall, zerocheckStageCall,
};
use crate::dispute::play::Played;
use crate::dispute::prove::parts::Proof;

/// The phase a run's transcript ends in, from which its queries are checked: `Sp1Phases.QUERIES`.
const QUERIES: u64 = 5;

/// The states a run of one proof reaches in one verifier, from its genesis to the state its queries are checked from:
/// one more than the proof's transcript parts. Each state is its phase and its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Run {
    pub states: Vec<(U256, Bytes)>,
}

impl Run {
    /// Computes the run of `proof` in the verifier at `verifier`, which verifies a proof of `program`, by calling each
    /// transcript part's stage.
    /// Error cases:
    /// - a read fails
    /// - a stage rejects a part, because the proof does not verify
    /// - the transcript does not end in the query phase
    pub(crate) async fn compute(
        reads: &impl Reads,
        verifier: Address,
        program: B256,
        proof: &Proof,
    ) -> anyhow::Result<Self> {
        let stages = [
            reads.view(verifier, headerStageCall {}).await?,
            reads.view(verifier, gkrStageCall {}).await?,
            reads.view(verifier, zerocheckStageCall {}).await?,
            reads.view(verifier, jaggedStageCall {}).await?,
            reads.view(verifier, basefoldStageCall {}).await?,
        ];
        let digest = B256::from_slice(&<sha2::Sha256 as sha2::Digest>::digest(&proof.statement));
        let mut states = vec![(U256::ZERO, Bytes::new())];
        for (i, part) in proof.transcript.iter().enumerate() {
            let (phase, state) = states.last().cloned().expect("the run starts at genesis");
            let stage = usize::try_from(phase).ok().and_then(|phase| stages.get(phase).copied());
            let stage = stage.with_context(|| format!("part {i} of the transcript comes in phase {phase}"))?;
            let call = stepCall { program, statementDigest: digest, state, part: part.clone().into() };
            let next =
                reads.view(stage, call).await.with_context(|| format!("the verifier's stage rejects part {i}"))?;
            states.push((next.nextPhase, next.nextState));
        }
        let end = states.last().map(|(phase, _)| *phase);
        ensure!(end == Some(U256::from(QUERIES)), "the transcript ends in phase {end:?}, not the query phase");
        Ok(Self { states })
    }

    /// Sends the next transaction of `session` at the verifier `verifier`. That transaction carries the first
    /// transcript part whose state the session has not reached, or else the first query group it has not checked. It
    /// must land by `due`, the end of the session's time. Returns `Played::Waiting` once every part and query is in, as
    /// the session then shows verified.
    /// Error cases:
    /// - a read fails
    /// - the verifier rejects a transaction, because the proof does not verify or the session is unknown
    pub(crate) async fn feed(
        &self,
        (reads, sends): (&impl Reads, &impl Sends),
        (verifier, session, due): (Address, U256, Due),
        proof: &Proof,
    ) -> anyhow::Result<Played> {
        for (i, part) in proof.transcript.iter().enumerate() {
            let (phase, state) = &self.states[i];
            let reached = reads.view(verifier, reachedCall { session, state: hash(&self.states[i + 1]) }).await?;
            if !reached {
                let call = advanceCall { session, phase: *phase, state: state.clone(), part: part.clone().into() };
                return send((sends, due), verifier, ("advance", i), call).await;
            }
        }
        let last = self.states.last().expect("a run holds its genesis");
        let bits = reads.view(verifier, queriesCheckedCall { session, state: hash(last) }).await?;
        for (g, (positions, openings)) in proof.queries.iter().enumerate() {
            if positions.iter().all(|&position| bits.bit(usize::try_from(position).unwrap_or(usize::MAX))) {
                continue;
            }
            let positions = positions.iter().map(|&position| U256::from(position)).collect();
            let call = queryCall { session, state: last.1.clone(), positions, openings: openings.clone().into() };
            return send((sends, due), verifier, ("query", g), call).await;
        }
        Ok(Played::Waiting)
    }
}

/// Returns the hash by which a session records a state, which is `keccak256(abi.encode(phase, state))`.
fn hash((phase, state): &(U256, Bytes)) -> B256 {
    keccak256((*phase, state.clone()).abi_encode_params())
}

/// Sends `call`, the `which`th transaction of its kind, to the verifier by `due`. The verifier accepts a part or a
/// query group again, so a rejection is the proof's own failure, and never a move that another transaction made.
/// Error cases:
/// - the send fails or the verifier rejects it
async fn send<C: SolCall + Send>(
    (sends, due): (&impl Sends, Due),
    verifier: Address,
    (what, which): (&'static str, usize),
    call: C,
) -> anyhow::Result<Played> {
    let block =
        sends.send(verifier, call.abi_encode(), due).await.with_context(|| format!("sending {what} {which}"))?;
    Ok(Played::Moved(what, block))
}

#[cfg(test)]
pub(crate) mod scenario;
#[cfg(test)]
mod tests;
