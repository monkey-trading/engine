//! The admin commands the node sequences unsigned, and the commands only the operator's signature or a vote applies.

use crate::command::AdminCommand;
use crate::engine::Engine;
use crate::event::Events;
use crate::protocol::ProtocolVersion;

impl Engine {
    /// Applies an admin command the node sequences unsigned: client auth, the operator, toxicity
    /// notional weighting, and protocol activation at any time, and genesis, which credits its house
    /// capital last.
    /// Error cases:
    /// - a corporate instruction, which only the signed operator channel accepts
    /// - from `V8`, an operator command once any deposit or house capital is credited
    /// - the emission schedule, which only the operator's signature initialises
    /// - a parameter, markup or listing notice or an operator rotation, which only the operator's signature
    ///   records
    /// - from `V56`, while rotation is on, a command only a vote applies (see
    ///   `Engine::refused_outside_vote`)
    /// - any error case of `admin`
    pub(crate) fn unsigned_admin(&mut self, cmd: &AdminCommand, events: &mut Events) -> Result<(), String> {
        self.unsigned_admin_refusal(cmd)?;
        self.admin(cmd, false, events)
    }

    /// Why an admin command the node sequences itself is refused before it applies, if it is.
    /// Error cases:
    /// - as `unsigned_admin`, before `admin`'s
    pub(crate) fn unsigned_admin_refusal(&self, cmd: &AdminCommand) -> Result<(), String> {
        if self.refused_outside_vote(cmd) {
            return Err("while rotation is on, only a passed vote applies this command".into());
        }
        if matches!(cmd, AdminCommand::ScheduleCorporateAction(_)) {
            return Err("corporate instructions require the signed operator channel".into());
        }
        if self.protocol_version >= ProtocolVersion::V8
            && cmd.is_operator_command()
            && (!self.credited_refs.is_empty() || !self.deposits.is_empty())
        {
            return Err("from protocol V8 the operator signs this command once funds are credited".into());
        }
        if matches!(cmd, AdminCommand::InitEmissions(_)) {
            return Err("the operator signs the emission schedule".into());
        }
        if matches!(
            cmd,
            AdminCommand::AnnounceParams(_)
                | AdminCommand::AnnounceMarkup { .. }
                | AdminCommand::AnnounceListing { .. }
                | AdminCommand::RotateOperator { .. }
        ) {
            return Err("the operator signs a parameter notice or a rotation".into());
        }
        Ok(())
    }
}
