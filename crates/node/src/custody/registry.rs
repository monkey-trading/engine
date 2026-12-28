//! The operator registry's mirrorable events, as `contracts/src/OperatorRegistry.sol` declares
//! them, its schedule's, as `contracts/src/OperatorSchedule.sol` does, the vote contract's, as
//! `contracts/src/ParameterVote.sol` does, and the fault proof contract's, as
//! `contracts/src/FaultProof.sol` does, decoded for the staking mirror, which reads them in the same
//! proven blocks as the staking contract's.

use alloy::primitives::{B256, keccak256};
use alloy::rpc::types::Log;
use alloy::sol;
use alloy::sol_types::{SolCall, SolEvent};
use anyhow::{Context, bail, ensure};
use engine_core::emissions::TokenUnits;
use engine_core::governance::decode_command;
use engine_core::turns::{SetMember, TurnReason};
use engine_core::types::AccountId;

use crate::custody::evm::StakingEventKind;
use crate::seed_relay::schedule::TURN_SECS;

sol! {
    event RotationChanged(bool enabled, bool electionCancelled);
    event Elected(
        uint64 indexed epoch,
        address indexed candidate,
        address adminKey,
        bytes32 adminPqKeyId,
        bytes32 release,
        uint64 effectiveAt
    );
    event OperatorInstalled(
        address indexed candidate, address indexed adminKey, bytes32 indexed release, bytes32 adminPqKeyId
    );
    event RotationSetAdopted(
        uint32 indexed setId,
        uint64 indexed epoch,
        uint64 effectiveAt,
        bool quorum,
        address[] candidates,
        address[] adminKeys,
        bytes32[] adminPqKeyIds,
        uint256[] weights
    );
    event TurnAssigned(
        uint64 indexed turn,
        uint32 indexed setId,
        uint16 position,
        uint8 reason,
        address candidate,
        address adminKey,
        bytes32 release,
        uint64 generation
    );
    event ProposalPassed(
        uint256 indexed id,
        uint32 indexed setId,
        bool fast,
        uint256 yesWeight,
        uint256 totalWeight,
        bytes32 commandHash,
        bytes command
    );
    event FaultProven(address indexed member, uint64 indexed turn, uint16 position, uint64 signerEpoch, uint64 seq);
    function schedule() external view returns (address);
    function rotationState() external view returns (bool enabled, bytes32 release, uint64 generation, uint64 until);
    function turnsRunUntil() external view returns (uint64);
    function turnLength() external view returns (uint64);
    function vault() external view returns (address);
}

/// The topics of the registry events the engine mirrors.
pub(super) const SIGNATURES: [B256; 3] =
    [RotationChanged::SIGNATURE_HASH, Elected::SIGNATURE_HASH, OperatorInstalled::SIGNATURE_HASH];

/// The engine's view of a registry log: a rotation switch, an election with its effective time
/// in milliseconds, or an installation the timelock made.
/// Error cases:
/// - the log is none of the events, or does not decode
/// - an effective time whose milliseconds pass `i64`
pub(super) fn decode(log: &Log) -> anyhow::Result<StakingEventKind> {
    match log.topic0() {
        Some(&RotationChanged::SIGNATURE_HASH) => {
            let event = RotationChanged::decode_log(&log.inner).context("decoding RotationChanged")?.data;
            Ok(StakingEventKind::RotationChanged {
                enabled: event.enabled,
                election_cancelled: event.electionCancelled,
            })
        }
        Some(&Elected::SIGNATURE_HASH) => {
            let event = Elected::decode_log(&log.inner).context("decoding Elected")?.data;
            let effective_at = i64::try_from(event.effectiveAt)
                .ok()
                .and_then(|seconds| seconds.checked_mul(1000))
                .with_context(|| format!("election effective time {} is out of range", event.effectiveAt))?;
            Ok(StakingEventKind::Elected {
                epoch: event.epoch,
                candidate: AccountId(event.candidate.into()),
                admin_key: AccountId(event.adminKey.into()),
                admin_pq_key_id: event.adminPqKeyId,
                release: event.release,
                effective_at,
            })
        }
        Some(&OperatorInstalled::SIGNATURE_HASH) => {
            let event = OperatorInstalled::decode_log(&log.inner).context("decoding OperatorInstalled")?.data;
            Ok(StakingEventKind::Installed {
                candidate: AccountId(event.candidate.into()),
                admin_key: AccountId(event.adminKey.into()),
                admin_pq_key_id: event.adminPqKeyId,
                release: event.release,
            })
        }
        other => bail!("unexpected registry event {other:?}"),
    }
}

/// The topics of the schedule events the engine mirrors.
pub(super) const SCHEDULE_SIGNATURES: [B256; 2] = [RotationSetAdopted::SIGNATURE_HASH, TurnAssigned::SIGNATURE_HASH];

/// The engine's view of a schedule log: a rotation set adopted, or a turn assigned.
/// Error cases:
/// - the log is neither event, or does not decode
/// - a set's member lists differ in length, or a weight or an effective time is out of range
/// - a turn's reason is not one the schedule names
pub(super) fn decode_schedule(log: &Log) -> anyhow::Result<StakingEventKind> {
    match log.topic0() {
        Some(&RotationSetAdopted::SIGNATURE_HASH) => {
            let event = RotationSetAdopted::decode_log(&log.inner).context("decoding RotationSetAdopted")?.data;
            let count = event.candidates.len();
            ensure!(
                event.adminKeys.len() == count && event.adminPqKeyIds.len() == count && event.weights.len() == count,
                "a rotation set's member lists differ in length"
            );
            let members = (event.candidates.iter().zip(&event.adminKeys).zip(&event.adminPqKeyIds).zip(&event.weights))
                .map(|(((candidate, admin_key), admin_pq_key_id), weight)| {
                    let weight =
                        u128::try_from(*weight).with_context(|| format!("set weight {weight} exceeds u128"))?;
                    Ok(SetMember {
                        candidate: AccountId(candidate.0.0),
                        admin_key: AccountId(admin_key.0.0),
                        admin_pq_key_id: Some(*admin_pq_key_id),
                        weight: TokenUnits(weight),
                    })
                })
                .collect::<anyhow::Result<_>>()?;
            Ok(StakingEventKind::RotationSetAdopted {
                set: event.setId,
                epoch: event.epoch,
                effective_at: millis(event.effectiveAt).context("rotation set effective time")?,
                quorum: event.quorum,
                members,
            })
        }
        Some(&TurnAssigned::SIGNATURE_HASH) => {
            let event = TurnAssigned::decode_log(&log.inner).context("decoding TurnAssigned")?.data;
            let reason = match event.reason {
                0 => TurnReason::Draw,
                1 => TurnReason::Skip,
                2 => TurnReason::Promotion,
                other => bail!("turn {} has unknown reason {other}", event.turn),
            };
            Ok(StakingEventKind::TurnAssigned {
                turn: event.turn,
                set: event.setId,
                position: event.position,
                reason,
                candidate: AccountId(event.candidate.0.0),
                admin_key: AccountId(event.adminKey.0.0),
                release: event.release,
                generation: event.generation,
            })
        }
        other => bail!("unexpected schedule event {other:?}"),
    }
}

/// The topics of the vote contract's events the engine mirrors.
pub(super) const VOTE_SIGNATURES: [B256; 1] = [ProposalPassed::SIGNATURE_HASH];

/// The engine's view of a vote log: a passed proposal, with the admin command its bytes are the
/// canonical JSON of, or none when they are not.
/// Error cases:
/// - the log is not `ProposalPassed`, or does not decode
/// - an id past `u64`, a weight past `u128`, or a command that does not hash to the hash the event carries
pub(super) fn decode_vote(log: &Log) -> anyhow::Result<StakingEventKind> {
    match log.topic0() {
        Some(&ProposalPassed::SIGNATURE_HASH) => {
            let event = ProposalPassed::decode_log(&log.inner).context("decoding ProposalPassed")?.data;
            let proposal = u64::try_from(event.id).with_context(|| format!("proposal id {} exceeds u64", event.id))?;
            ensure!(
                keccak256(&event.command) == event.commandHash,
                "proposal {proposal}'s command does not hash to the hash its event carries"
            );
            let weight = |weight: alloy::primitives::U256| {
                u128::try_from(weight).with_context(|| format!("proposal {proposal}'s weight {weight} exceeds u128"))
            };
            Ok(StakingEventKind::ProposalPassed {
                proposal,
                set: event.setId,
                fast: event.fast,
                yes_weight: weight(event.yesWeight)?,
                total_weight: weight(event.totalWeight)?,
                command_hash: event.commandHash,
                command: decode_command(&event.command).map(Box::new),
                bytes: event.command,
            })
        }
        other => bail!("unexpected vote event {other:?}"),
    }
}

/// The schedule `schedule()`'s return data names: the vote contract's, which must be the configured
/// one; `None` for empty data, where the vote contract has no code yet.
/// Error cases:
/// - non-empty data that does not decode as an address
pub(super) fn decode_vote_schedule(
    out: &alloy::primitives::Bytes,
) -> anyhow::Result<Option<alloy::primitives::Address>> {
    if out.is_empty() {
        return Ok(None);
    }
    Ok(Some(scheduleCall::abi_decode_returns(out).context("decoding the vote contract's schedule")?))
}

/// The call that reads a vote contract's schedule.
pub(super) fn vote_schedule_call() -> alloy::primitives::Bytes {
    scheduleCall {}.abi_encode().into()
}

/// The call that reads the registry's rotation state: whether rotation is on, the named release, the
/// generation of the turn naming the operator (zero when none does) and when the last started turn ends.
pub(super) fn rotation_state_call() -> alloy::primitives::Bytes {
    rotationStateCall {}.abi_encode().into()
}

/// The boundary, in milliseconds, of the drawn turn the registry's `rotationState()` answer `out` names
/// the operator by, a turn before its end; `None` when no turn names it.
/// Error cases:
/// - data that does not decode, or a turn end before a turn or past `i64` milliseconds
pub(super) fn decode_named_turn(out: &alloy::primitives::Bytes) -> anyhow::Result<Option<engine_core::types::Millis>> {
    let state = rotationStateCall::abi_decode_returns(out).context("decoding the registry's rotation state")?;
    if state.generation == 0 {
        return Ok(None);
    }
    let since = state.until.checked_sub(TURN_SECS).and_then(millis);
    since.map(Some).with_context(|| format!("the named turn's end {} is out of range", state.until))
}

/// The call that reads the schedule's `turnsRunUntil()`: when the last drawn turn ends, zero before any.
pub(super) fn turns_run_until_call() -> alloy::primitives::Bytes {
    turnsRunUntilCall {}.abi_encode().into()
}

/// The boundary, in milliseconds, of the last turn the schedule has drawn, a turn before the end its
/// `turnsRunUntil()` answer `out` gives; `None` before any is drawn.
/// Error cases:
/// - data that does not decode, or a turn end before a turn or past `i64` milliseconds
pub(super) fn decode_last_drawn_turn(
    out: &alloy::primitives::Bytes,
) -> anyhow::Result<Option<engine_core::types::Millis>> {
    let until = turnsRunUntilCall::abi_decode_returns(out).context("decoding the schedule's turn end")?;
    if until == 0 {
        return Ok(None);
    }
    let since = until.checked_sub(TURN_SECS).and_then(millis);
    since.map(Some).with_context(|| format!("the last drawn turn's end {until} is out of range"))
}

/// The call that reads the schedule's `turnLength()`, which `SeedSchedule` fixed at deployment.
pub(super) fn turn_length_call() -> alloy::primitives::Bytes {
    turnLengthCall {}.abi_encode().into()
}

/// Why a schedule whose `turnLength()` answer is `out` cannot be mirrored, if it cannot: its turns are
/// not this build's (`engine_core::turns::TURN_MS`), so the engine would read its turn numbers as other
/// times than the chain's.
/// Error cases:
/// - data that does not decode
pub(super) fn turn_length_refusal(out: &alloy::primitives::Bytes) -> anyhow::Result<Option<String>> {
    let length = turnLengthCall::abi_decode_returns(out).context("decoding the schedule's turn length")?;
    Ok((length != TURN_SECS).then(|| format!("its turns last {length} s, and this build's {TURN_SECS} s")))
}

/// The topics of the fault proof contract's events the engine mirrors.
pub(super) const FAULT_SIGNATURES: [B256; 1] = [FaultProven::SIGNATURE_HASH];

/// The engine's view of a fault proof log: a proven fault and the member it names.
/// Error cases:
/// - the log is not `FaultProven`, or does not decode
pub(super) fn decode_fault(log: &Log) -> anyhow::Result<StakingEventKind> {
    match log.topic0() {
        Some(&FaultProven::SIGNATURE_HASH) => {
            let event = FaultProven::decode_log(&log.inner).context("decoding FaultProven")?.data;
            Ok(StakingEventKind::FaultProven {
                member: AccountId(event.member.0.0),
                turn: event.turn,
                position: event.position,
                signer_epoch: event.signerEpoch,
                seq: event.seq,
            })
        }
        other => bail!("unexpected fault proof event {other:?}"),
    }
}

/// The vault a fault proof contract's `vault()` return data names, which must be the configured one;
/// `None` for empty data, where the contract has no code yet.
/// Error cases:
/// - non-empty data that does not decode as an address
pub(super) fn decode_fault_vault(out: &alloy::primitives::Bytes) -> anyhow::Result<Option<alloy::primitives::Address>> {
    if out.is_empty() {
        return Ok(None);
    }
    Ok(Some(vaultCall::abi_decode_returns(out).context("decoding the fault proof contract's vault")?))
}

/// The call that reads a fault proof contract's vault.
pub(super) fn fault_vault_call() -> alloy::primitives::Bytes {
    vaultCall {}.abi_encode().into()
}

/// `seconds` as milliseconds, if they fit `i64`.
fn millis(seconds: u64) -> Option<engine_core::types::Millis> {
    i64::try_from(seconds).ok().and_then(|seconds| seconds.checked_mul(1000))
}
