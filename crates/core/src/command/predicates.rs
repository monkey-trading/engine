//! What kind of command a [`Command`] or [`AdminCommand`] is: who may sign it, and which
//! activations and snapshots it carries.

use crate::command::{AdminCommand, Command};
use crate::protocol::ProtocolVersion;

impl AdminCommand {
    /// Whether this is a dated publisher snapshot.
    pub fn is_benchmark_snapshot(&self) -> bool {
        matches!(self, Self::SetBenchmarkRates(_))
    }

    /// Whether the operator may sign this command: listings, parameters, benchmark rates, stress
    /// floors, reduce-only, the emission schedule, corporate actions, the staking config, and from `V35`
    /// parameter notices and operator rotations, from `V49` markup notices, from `V52` listing
    /// notices, from `V78` the status notice, from `V104` an option surface, and from `V81` a relisting of several markets. The
    /// node alone sequences the others, from its config and build, from `V90` a carried genesis, from `V95` the notes'
    /// genesis terms and from `V121` the input counters, but for an award, the award cap and the notes' terms, which
    /// only a passed vote applies. The node alone also sequences the record that deposits need custody receipts.
    pub fn is_operator_command(&self) -> bool {
        match self {
            AdminCommand::SetParams(_)
            | AdminCommand::UpsertMarket(_)
            | AdminCommand::SetBenchmarkRate { .. }
            | AdminCommand::SetBenchmarkRates(_)
            | AdminCommand::SetStressFloor { .. }
            | AdminCommand::SetReduceOnly { .. }
            | AdminCommand::InitEmissions(_)
            | AdminCommand::ScheduleCorporateAction(_)
            | AdminCommand::InitStaking(_)
            | AdminCommand::AnnounceParams(_)
            | AdminCommand::AnnounceMarkup { .. }
            | AdminCommand::AnnounceListing { .. }
            | AdminCommand::RotateOperator { .. }
            | AdminCommand::AdoptCloseSpreadCeiling { .. }
            | AdminCommand::SetNotice { .. }
            | AdminCommand::SetOptionSurface(_)
            | AdminCommand::SetBinaryVol(_)
            | AdminCommand::ClearNotice
            | AdminCommand::RelistMarkets { .. } => true,
            AdminCommand::SetClientAuth(_)
            | AdminCommand::SetAccessPolicy(_)
            | AdminCommand::SetOperator(_)
            | AdminCommand::SetOperatorPqKey { .. }
            | AdminCommand::SetToxicityNotional(_)
            | AdminCommand::SetCloseSpreadCeilings { .. }
            | AdminCommand::SetGovernance(_)
            | AdminCommand::SetFaultProof(_)
            | AdminCommand::ActivateCustodyFinality { .. }
            | AdminCommand::ActivateProtocol { .. }
            | AdminCommand::ApproveAward(_)
            | AdminCommand::SetAwardCap(_)
            | AdminCommand::CarryState(_)
            | AdminCommand::SetSubAccountFactory(_)
            | AdminCommand::InitNotes(_)
            | AdminCommand::SetNoteTerms(_)
            | AdminCommand::InitInputCounters(_)
            | AdminCommand::RequireDepositReceipts => false,
        }
    }
}

impl Command {
    /// Targets an activation that applies before an overdue epoch closes: one that validates staking
    /// cash reserves (`V28` to `V31`), `V75`, whose close waits for the staking mirror, or `V83`, whose
    /// closes run in turn and split the operator's share to each epoch's end. One that applies runs the
    /// close under its rules in the same command; a refused one leaves it pending.
    pub(crate) fn changes_staking_reserves(&self, current: ProtocolVersion) -> bool {
        let Some(admin) = self.admin_command() else { return false };
        let target = match admin {
            AdminCommand::ActivateProtocol { version } | AdminCommand::ActivateCustodyFinality { version, .. } => {
                *version
            }
            _ => return false,
        };
        (current < ProtocolVersion::V28 && target >= ProtocolVersion::V28)
            || (current < ProtocolVersion::V29 && target >= ProtocolVersion::V29)
            || (current < ProtocolVersion::V30 && target >= ProtocolVersion::V30)
            || (current < ProtocolVersion::V31 && target >= ProtocolVersion::V31)
            || (current < ProtocolVersion::V75 && target >= ProtocolVersion::V75)
            || (current < ProtocolVersion::V83 && target >= ProtocolVersion::V83)
    }

    /// Whether this activates a protocol version, as the node sequences it or as a passed vote does.
    pub fn is_activation(&self) -> bool {
        let activates = |admin: &AdminCommand| matches!(admin, AdminCommand::ActivateProtocol { .. });
        matches!(self, Self::Admin(admin) if activates(admin))
            || matches!(self, Self::ApplyProposal(voted) if activates(&voted.command))
    }

    /// Whether this sets the protocol parameters: the operator's, a signed request's or a passed vote's `SetParams`.
    pub(crate) fn sets_params(&self) -> bool {
        matches!(self.admin_command(), Some(AdminCommand::SetParams(_)))
    }

    /// The admin command this carries: the operator's, a signed request's or a passed vote's.
    fn admin_command(&self) -> Option<&AdminCommand> {
        match self {
            Self::Admin(admin) => Some(admin),
            Self::SignedAdmin(request) => Some(&request.command),
            Self::ApplyProposal(voted) => Some(&voted.command),
            _ => None,
        }
    }

    /// Whether this node-only activation must precede dated benchmark catch-up.
    pub fn is_dated_rate_activation(&self) -> bool {
        matches!(self,
            Self::Admin(AdminCommand::ActivateProtocol { version }
                | AdminCommand::ActivateCustodyFinality { version, .. }) if *version >= ProtocolVersion::V18)
    }

    /// Whether this carries an atomic dated benchmark snapshot, signed or during genesis.
    pub fn is_benchmark_batch(&self) -> bool {
        matches!(self, Self::Admin(AdminCommand::SetBenchmarkRates(_)))
            || matches!(self, Self::SignedAdmin(req) if matches!(req.command, AdminCommand::SetBenchmarkRates(_)))
    }
}
