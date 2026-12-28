//! A mirrored passed proposal as the tests of the vote's rules build it, naming none of the event's fields that only
//! its input counter reads.

use engine_core::command::AdminCommand;
use engine_core::eip712::B256;
use engine_core::governance::PassedProposal;

/// Proposal `proposal`'s pass, hashed `command_hash`, mirrored from `block` under `chain_ref`.
pub fn passed(
    proposal: u64,
    fast: bool,
    command_hash: B256,
    command: Option<AdminCommand>,
    block: u64,
    chain_ref: String,
) -> PassedProposal {
    let (set, yes_weight, total_weight, command_bytes, input) = (None, None, None, None, None);
    PassedProposal {
        proposal,
        fast,
        command_hash,
        command,
        block,
        chain_ref,
        set,
        yes_weight,
        total_weight,
        command_bytes,
        input,
    }
}
