//! A side of the replay dispute game (`contracts/src/ReplayDispute.sol`), which settles a checkpoint whose state root
//! the published commands do not produce: the sides dissect the checkpoint's commands 16 ways down to one command, then
//! that command's micro-steps 16 ways down to one, and a proof of that micro-step decides.
//!
//! A side computes every claim it posts by replaying its own copy of the log (`claims`), and plays each game it is a
//! side of one move a poll (`play`), proving the last step when it holds a prover (`prove`). The prover is the
//! release's guest, through a backend that the side's config chooses, or the stand-in for development. The trading
//! server defends its own checkpoints (`defend`, `[replay_dispute]`) in the defence the game reserves for whoever the
//! checkpoint's signer authorizes, opened while a run holds the key and played for the process's life; `engine watch`
//! challenges a root its replay does not reach and defends one it does in one of the three open defences
//! (`crate::watch::dispute`). The cap of four defences a challenge is #2172's interim rule.

pub(crate) mod alerts;
pub(crate) mod chain;
pub(crate) mod claims;
pub(crate) mod contract;
pub(crate) mod cursor;
pub(crate) mod defend;
#[cfg(test)]
pub(crate) mod fake;
pub(crate) mod play;
pub(crate) mod prove;
mod publish;
pub(crate) mod states;

use std::sync::Arc;
use std::time::Duration;

use alloy::primitives::Address;
use anyhow::Context;
use tokio::time::sleep;
use tracing::warn;

use crate::config::NodeConfig;
use crate::custody::StandbyReader;
use crate::dispute::chain::{Endpoint, Reads};
use crate::dispute::claims::LogClaims;
use crate::dispute::contract::{availabilityCall, moveTimeCall, proofWindowCall, proofsCall, sessionTimeCall};
use crate::dispute::defend::{Defender, KeyHeld};
use crate::dispute::play::Deployment;
use crate::dispute::prove::Prover;
use crate::standby_key::chain::StandbyChain;
use crate::tee::EnclaveKey;

/// How long a start waits before reading the game's terms again after a failed read.
const TERMS_RETRY: Duration = Duration::from_secs(5);

/// The game's terms at `game`, read at an agreed block of `chain`, for the deployment of `vault` on `chain_id`.
/// Error cases:
/// - the block cannot be agreed, or a read fails
pub(crate) async fn deployment(
    chain: &impl StandbyChain,
    (chain_id, vault, game): (u64, Address, Address),
) -> anyhow::Result<Deployment> {
    let block = chain.latest().await?;
    Ok(Deployment {
        chain_id,
        vault,
        game,
        proofs: block.view(game, proofsCall {}).await?,
        availability: block.view(game, availabilityCall {}).await?,
        move_time: block.view(game, moveTimeCall {}).await?,
        proof_window: block.view(game, proofWindowCall {}).await?,
        session_time: block.view(game, sessionTimeCall {}).await?,
    })
}

/// Refuses a game that asks for commands on another Availability contract than `responder`, the one whose requests the
/// node answers: there every request would go unanswered, and the reserved game that asked would lose.
/// Error cases:
/// - the game's Availability contract is not `responder`
fn answers_requests(deployment: &Deployment, responder: Address) -> anyhow::Result<()> {
    let asks = deployment.availability;
    anyhow::ensure!(
        asks == responder,
        "the replay dispute game asks for commands on the Availability contract {asks}, not on {responder}, which \
         [availability] contract names and whose requests the node answers"
    );
    Ok(())
}

/// The stand-in prover the hex key in the file at `path` signs for.
/// Error cases:
/// - the file cannot be read, or holds no secp256k1 key in hex; the error names the file alone
pub(crate) fn stand_in(path: &std::path::Path) -> anyhow::Result<Prover> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let bytes = hex::decode(text.trim().trim_start_matches("0x"))
        .with_context(|| format!("{} holds no key in hex", path.display()))?;
    let key = k256::ecdsa::SigningKey::from_slice(&bytes)
        .with_context(|| format!("{} holds no secp256k1 key", path.display()))?;
    Ok(Prover::stand_in(key))
}

/// Holds the run's `key` in `held` for as long as the run serves, with `[replay_dispute]`. Under that key, the
/// process's defender (`spawn`) opens the reserved defences of the run's checkpoints.
pub(crate) fn spawn_key_hold(
    cfg: &NodeConfig,
    (held, key): (&KeyHeld, &Arc<EnclaveKey>),
    tasks: &mut tokio::task::JoinSet<(&'static str, anyhow::Result<()>)>,
) {
    if cfg.replay_dispute.is_some() {
        tasks.spawn(held.hold(key.clone()));
    }
}

/// Starts the trading server's defence of its own checkpoints, with `[replay_dispute]`, for the process's life: it
/// opens reserved defences under the key `held` holds while a run serves, and plays each its relayer holds whoever
/// holds the turn, so a defence a member opened plays on after it hands over.
/// Error cases:
/// - the sections it needs are missing, the custody reader or the endpoint cannot be built, or the stand-in prover's
///   key cannot be read
pub(crate) fn spawn(
    cfg: &NodeConfig,
    held: &KeyHeld,
    tasks: &mut tokio::task::JoinSet<(&'static str, anyhow::Result<()>)>,
) -> anyhow::Result<()> {
    let Some(section) = &cfg.replay_dispute else { return Ok(()) };
    let checkpoints = cfg.checkpoints.as_ref().context("[replay_dispute] requires [checkpoints]")?;
    let log_heads = cfg.log_heads.as_ref().context("[replay_dispute] requires [log_heads]")?;
    cfg.custody.evm.as_ref().context("[replay_dispute] requires EVM custody")?;
    let vault: Address = cfg.custody.vault.parse().context("custody.vault")?;
    let vault_id: engine_core::types::AccountId = cfg.custody.vault.parse().context("custody.vault")?;
    let chain = StandbyReader::connect_named(&cfg.custody, log_heads.contract, "replay_dispute")?;
    // A reader of its own for each game playing at once, so no play waits for another's read session.
    let readers = (0..defend::PLAYS_AT_ONCE)
        .map(|_| StandbyReader::connect_named(&cfg.custody, log_heads.contract, "replay_dispute"))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let sends = Endpoint::checkpoint(checkpoints, section.relayer, cfg.custody.chain_id)?;
    let prover = Prover::configured(section.stand_in_prover_key_file.as_deref(), section.prover.as_ref())?;
    let ids = (cfg.custody.chain_id, vault, section.contract);
    // Each replay starts from the newest state the follower stored, or the newest daily snapshot, before the place it
    // needs. Each round's agreed claim checks both.
    let snapshots = cfg.daily_snapshots.as_ref().map(|daily| daily.dir.clone());
    let log = LogClaims::new(&cfg.node.log_dir).with_snapshots(snapshots);
    let states = Arc::new(states::States::default());
    let claims = log.clone().with_states(states.clone());
    // The follower stores a state at each place the store's interval cap puts a rebuilt link, so a game over a link
    // replays from the link before it.
    let cap = crate::custody::store_cap::CapReader::configured(cfg, vault_id)?;
    tasks.spawn(async move {
        let cap = cap.read().await.unwrap_or_else(|e| {
            warn!(
                "the replay dispute's states cannot read the checkpoint store's interval cap, so store none at links: \
                 {e:#}"
            );
            None
        });
        (
            "replay_dispute_states",
            states::Follower::new(log, states).with_link_cap(cap).checking_roots().run(states::FOLLOW_EVERY).await,
        )
    });
    let poll = section.poll_interval;
    let key = held.subscribe();
    let responder = cfg.availability.as_ref().context("[replay_dispute] requires [availability]")?.contract;
    tasks.spawn(async move {
        let deployment = loop {
            match deployment(&chain, ids).await {
                Ok(deployment) => break deployment,
                Err(e) => warn!("reading the replay dispute game's terms: {e:#}"),
            }
            sleep(TERMS_RETRY).await;
        };
        if let Err(e) = answers_requests(&deployment, responder) {
            return ("replay_dispute", Err(e));
        }
        let defender = Defender::new((chain, readers), sends, deployment, key, claims, (prover, poll));
        ("replay_dispute", defender.run().await)
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The defender refuses a game whose commands another Availability contract than the responder's publishes.
    #[test]
    fn a_game_asking_another_availability_contract_is_refused() {
        let ours = Address::repeat_byte(0xaa);
        let deployment = Deployment {
            chain_id: 1,
            vault: Address::repeat_byte(1),
            game: Address::repeat_byte(2),
            proofs: Address::repeat_byte(3),
            availability: ours,
            move_time: 1_800,
            proof_window: 21_600,
            session_time: 3_600,
        };
        answers_requests(&deployment, ours).unwrap();
        let other = Address::repeat_byte(0xbb);
        let refused = answers_requests(&deployment, other).unwrap_err().to_string();
        assert!(refused.contains(&ours.to_string()) && refused.contains(&other.to_string()), "{refused}");
    }
}
