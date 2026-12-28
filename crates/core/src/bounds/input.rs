//! From `V114`, the caps on the strings a command carries in from custody, the staking mirror and the price feeds,
//! checked before the command acts, so a refusal echoes none of them.

use crate::bounds::{
    MAX_CONTRACT_CODE_BYTES, MAX_QUOTE_SOURCES, MAX_REFERENCE_BYTES, MAX_SOURCE_NAME_BYTES, check_bytes, check_count,
};
use crate::command::Command;
use crate::governance::MAX_PROPOSAL_BYTES;
use crate::price::SourceQuote;

impl Command {
    /// The cap a command other than an admin command or a price passes, naming it and echoing none of the input;
    /// `None` within every cap. An admin command's caps are `AdminCommand::check_bounds`, and a price's
    /// `check_quotes`.
    pub(crate) fn input_breach(&self) -> Option<String> {
        let custody = |reference: &str| check_bytes("a custody reference", reference, MAX_REFERENCE_BYTES).err();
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
