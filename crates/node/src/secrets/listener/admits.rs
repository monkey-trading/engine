//! Who may deliver to a node whose log the sequencer holds: the operator pair the log records, or under elections
//! and daily turns the node's own operator, and while a handover is due the pair it moves to.

use anyhow::Context;
use engine_core::Engine;
use engine_core::auth::Operator;
use engine_core::types::{AccountId, Millis};

use crate::checkpoints::RegistryOperator;
use crate::log::CheckpointDomain;
use crate::secrets::SignedBundle;

/// Checks `signed`, whose ECDSA half `signer` signed for `domain`, carries the signature of one of the pairs `admitted`
/// (`log_admits`), each with both halves when it names an ML-DSA-65 key id (`SignedBundle::check_signed_by`).
/// Error cases:
/// - `admitted` is empty: `signer` is not the operator key in effect
/// - no pair's check passes, as the first pair's refusal says
pub(super) fn check_delivery(
    signed: &SignedBundle,
    domain: CheckpointDomain,
    signer: AccountId,
    admitted: &[Operator],
) -> anyhow::Result<()> {
    let mut checks = admitted.iter().map(|operator| signed.check_signed_by(domain, operator));
    let first =
        checks.next().with_context(|| format!("the bundle is signed by {signer}, not the operator key in effect"))?;
    if first.is_err() && checks.any(|check| check.is_ok()) {
        return Ok(());
    }
    first
}

/// The operators whose address `signer` is that may deliver to a node whose config names `configured`, by `engine`'s
/// log at trusted time `now` (`Authority::Log`): the pair in effect and a due handover's (see `Authority::admitted`).
pub(super) fn log_admits(
    engine: &Engine,
    signer: AccountId,
    configured: Operator,
    installed: Option<RegistryOperator>,
    now: Option<Millis>,
) -> Vec<Operator> {
    let recorded = engine.operator().copied().unwrap_or(configured);
    let (configured_pair, configured) = (configured, configured.address);
    // Under elections each operator's secrets are its own, so a key the registry
    // elects reaches into no other operator's enclave. That narrowing holds only
    // while an election that governs the key is in force: one still handing the
    // key over (the pending rotation is its), or one whose key the log records.
    // An election the log moved on from is historical and narrows nothing, and
    // with none recorded the key the log records stays in effect. A pending
    // rotation to this node's own key names this node's operator the successor,
    // as recovery reads it: during a promotion's notice the outgoing key still
    // signs admin commands, but it reaches into no successor's enclave. So do an
    // election still to take effect that names this node's key, waiting or the
    // last behind them, and the registry's installation of this node's key,
    // before the log's scan passes it. A rotation that keeps the address names
    // no successor apart from the key in effect: it moves the ML-DSA-65 key alone.
    // From `V88` the elections the last waits behind govern as the last does.
    let election = engine.operator_election();
    let governing = engine.election_governs_key();
    // Under daily turns each member's node takes its own operator's delivery only, for as long as the
    // turns hand the keys between members: drawn turns stand after rotation is turned off, until an
    // installation ends them.
    let turns = crate::sequencer::turns::runs_daily_turns(engine);
    let own_key_only = (election.rotation_enabled && governing)
        || turns
        || engine.operator_bounds().rotation.is_some_and(|r| r.address == configured && r.address != recorded.address)
        || engine.awaited_election_keys().any(|key| key == configured)
        || installed.and_then(|seated| seated.unscanned(engine)) == Some(configured);
    // From `V111` the installation may pair the recorded address with another ML-DSA-65 key, which then delivers.
    let unscanned = installed.filter(|seated| seated.unscanned(engine).is_some());
    let installed_pair = unscanned.is_some_and(|seated| seated.seats_pair(configured, configured_pair.pq_key_id));
    let due = now.and_then(|now| engine.due_operator(now)).filter(|due| due.address == signer && !own_key_only);
    // The narrowing is to this node's operator's address: when the log records that address, it records the
    // ML-DSA-65 key in effect for it, which a rotation of that half alone may have moved from the config's.
    let admitted =
        if (own_key_only && configured != recorded.address) || installed_pair { configured_pair } else { recorded };
    (signer == admitted.address).then_some(admitted).into_iter().chain(due).collect()
}
