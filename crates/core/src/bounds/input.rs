//! From `V114`, the caps on the strings a command carries in from custody, the staking mirror and the price feeds,
//! checked before the command acts, so a refusal echoes none of them.
//!
//! In protocol version `V124` and later, a custody reference of exactly eight bytes is also rejected. A held
//! deposit's leaf key hashes the bytes of its reference under kind byte 33. A queued withdrawal's leaf key hashes the
//! eight big-endian bytes of its request seq under the same kind byte. Without this rule, a held deposit and a queued
//! withdrawal could share one leaf, and the state root would bind only one of them. Every command that can record a
//! held deposit under a reference it carries is checked here: `Deposit`, `HouseCapital`, `AccessDeposit` and
//! `RetryDepositScreening`. A custody receipt's reference is built by the engine and is at least 156 bytes long. The
//! activation to `V124` checks the held and pending deposits that an earlier version recorded (`admin::activation`).

use crate::bounds::{
    MAX_CONTRACT_CODE_BYTES, MAX_QUOTE_SOURCES, MAX_REFERENCE_BYTES, MAX_SOURCE_NAME_BYTES, check_bytes, check_count,
};
use crate::command::Command;
use crate::governance::MAX_PROPOSAL_BYTES;
use crate::merkle::QUEUED_SEQ_BYTES;
use crate::price::SourceQuote;
use crate::protocol::ProtocolVersion;

impl Command {
    /// Returns the reason a command other than an admin command or a price is rejected under `version`, which is the
    /// cap it exceeds or the rule it breaks. The reason identifies the cap or rule and repeats none of the input.
    /// Returns `None` when the command is within every cap and rule. An admin command's caps are
    /// `AdminCommand::check_bounds`, and a price's are `check_quotes`.
    pub(crate) fn input_breach(&self, version: ProtocolVersion) -> Option<String> {
        let custody = |reference: &str| {
            check_bytes("a custody reference", reference, MAX_REFERENCE_BYTES)
                .and_then(|()| check_reference_length(reference, version))
                .err()
        };
        let staking = |reference: &str| check_bytes("a chain mirror's reference", reference, MAX_REFERENCE_BYTES).err();
        match self {
            Command::Deposit { chain_ref, .. }
            | Command::HouseCapital { chain_ref, .. }
            | Command::RetryDepositScreening { chain_ref, .. } => custody(chain_ref),
            Command::AccessDeposit { deposit, .. } => custody(&deposit.chain_ref),
            Command::Stake { chain_ref, .. }
            | Command::Unstake { chain_ref, .. }
            | Command::SwitchRotation { chain_ref, .. } => staking(chain_ref),
            Command::Slash(slash) => staking(&slash.chain_ref),
            Command::ElectOperator(election) => staking(&election.chain_ref),
            Command::InstallOperator(installation) => staking(&installation.chain_ref),
            Command::AdoptRotationSet(adoption) => staking(&adoption.chain_ref),
            Command::AssignTurn(assignment) => staking(&assignment.chain_ref),
            Command::PassProposal(passed) => staking(&passed.chain_ref).or_else(|| {
                let bytes = passed.command_bytes.as_ref().map_or(0, |bytes| bytes.len());
                check_count("bytes in a proposal's command", bytes, MAX_PROPOSAL_BYTES).err()
            }),
            Command::ProveFault(fault) => staking(&fault.chain_ref),
            _ => None,
        }
    }
}

/// Checks that a custody reference cannot give a held deposit a queued withdrawal's leaf key, as the module
/// documentation explains.
/// Error cases:
/// - `version` is `V124` or later and `reference` is exactly `QUEUED_SEQ_BYTES` long
fn check_reference_length(reference: &str, version: ProtocolVersion) -> Result<(), String> {
    if version.rejects_eight_byte_references() && reference.len() == QUEUED_SEQ_BYTES {
        return Err(format!(
            "a custody reference is {QUEUED_SEQ_BYTES} bytes, the length of a queued withdrawal's seq"
        ));
    }
    Ok(())
}

/// Checks a `Prices` command's quotes against their caps.
/// Error cases:
/// - more quotes than `MAX_QUOTE_SOURCES`, a source's name over `MAX_SOURCE_NAME_BYTES`, or a futures contract's
///   code over `MAX_CONTRACT_CODE_BYTES`
pub(crate) fn check_quotes(quotes: &[SourceQuote]) -> Result<(), String> {
    check_count("quotes in a price", quotes.len(), MAX_QUOTE_SOURCES)?;
    quotes.iter().try_for_each(|quote| {
        check_bytes("a quote source's name", &quote.source, MAX_SOURCE_NAME_BYTES)?;
        quote
            .contract
            .as_deref()
            .map_or(Ok(()), |code| check_bytes("a futures contract's code", code, MAX_CONTRACT_CODE_BYTES))
    })
}
