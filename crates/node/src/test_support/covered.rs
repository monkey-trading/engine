//! The check that every event variant has a sample among `every_event`'s.

use engine_core::event::Event;

/// Matches each of `events` exhaustively, so a variant added without a sample, or without a line here, fails to
/// compile.
pub(super) fn every_variant(events: &[Event]) {
    for event in events {
        match event {
            Event::CorporateActionScheduled { .. }
            | Event::CorporateEntitlementsCaptured { .. }
            | Event::CorporateDividend { .. }
            | Event::CorporateSplit { .. }
            | Event::CorporateCashInLieu { .. }
            | Event::CorporateActionApplied { .. }
            | Event::CorporateActionFailed { .. }
            | Event::EligibilityAttested { .. }
            | Event::EligibilityRejected { .. }
            | Event::DepositHeld { .. }
            | Event::DepositPending { .. }
            | Event::Deposited { .. }
            | Event::DepositRejected { .. }
            | Event::CustodyDepositChanged { .. }
            | Event::CustodyDepositRejected { .. }
            | Event::WithdrawalApproved { .. }
            | Event::WithdrawalQueued { .. }
            | Event::WithdrawalQueueUpdated { .. }
            | Event::WithdrawalRejected { .. }
            | Event::HouseCapitalMoved { .. }
            | Event::OrderAccepted { .. }
            | Event::OrderRejected { .. }
            | Event::MultiOrderAccepted { .. }
            | Event::MultiOrderRejected { .. }
            | Event::OrderCancelled { .. }
            | Event::Fill(_)
            | Event::CloseOut { .. }
            | Event::BadDebt { .. }
            | Event::WriteOffRepaid { .. }
            | Event::Financing { .. }
            | Event::FinancingApplied { .. }
            | Event::BenchmarkRateMissing { .. }
            | Event::BenchmarkRateObserved { .. }
            | Event::BenchmarkRateUndated { .. }
            | Event::MarketOpened { .. }
            | Event::MarketClosed { .. }
            | Event::MarketPreOpen { .. }
            | Event::MarketReopened { .. }
            | Event::MarketRolled { .. }
            | Event::StressChanged { .. }
            | Event::HouseLossChanged { .. }
            | Event::PricesRejected { .. }
            | Event::AdminApplied
            | Event::AdminRejected { .. }
            | Event::InputRefused { .. }
            | Event::RequestRefused { .. }
            | Event::ReissueQueued { .. }
            | Event::ReissueRefused { .. }
            | Event::TraceHorizonRefused { .. }
            | Event::MirroredInputRefused { .. }
            | Event::EmissionAllocated { .. }
            | Event::EmissionPeriodClosed { .. }
            | Event::EmissionPeriodsCancelled { .. }
            | Event::Staked { .. }
            | Event::Unstaked { .. }
            | Event::Slashed { .. }
            | Event::StakingRejected { .. }
            | Event::DistributionAllocated { .. }
            | Event::OperatorShareAllocated { .. }
            | Event::OperatorShareWithheld { .. }
            | Event::OperatorFaultProven { .. }
            | Event::OperatorFaultRefused { .. }
            | Event::DistributionEpochClosed { .. }
            | Event::DistributionEpochsSkipped { .. }
            | Event::AwardApproved(_)
            | Event::AwardPaid(_)
            | Event::NotesSubscribed(_)
            | Event::NotesRedemptionQueued(_)
            | Event::NotesRedeemed(_)
            | Event::NotesAccrued(_)
            | Event::NoteTermsSet(_)
            | Event::NotesRejected { .. }
            | Event::StateCarried(_)
            | Event::RotationSwitched { .. }
            | Event::OperatorElected { .. }
            | Event::OperatorInstalled { .. }
            | Event::ElectionRejected { .. }
            | Event::ElectionRefused { .. }
            | Event::InstallationRefused { .. }
            | Event::RotationSetAdopted { .. }
            | Event::TurnAssigned { .. }
            | Event::TurnRefused { .. }
            | Event::TurnTaken { .. }
            | Event::TurnTakenRejected { .. }
            | Event::RolledBack(_)
            | Event::RollbackRefused { .. }
            | Event::ProposalScheduled { .. }
            | Event::RestrictionApplied { .. }
            | Event::ProposalRefused { .. }
            | Event::RestrictionLapsed { .. }
            | Event::SessionKeyRegistered { .. }
            | Event::SessionKeyRevoked { .. }
            | Event::SessionKeyRejected { .. }
            | Event::PositionLevelsSet { .. }
            | Event::PositionLevelTriggered { .. }
            | Event::GuaranteedStopFilled(_)
            | Event::BinaryListed(_)
            | Event::BinaryFilled(_)
            | Event::BinarySettled(_)
            | Event::BinaryPayout(_)
            | Event::PositionLevelsRemoved { .. }
            | Event::SubAccountOpened(_)
            | Event::SubAccountRejected(_)
            | Event::FundsTransferred(_)
            | Event::FundsReceived(_)
            | Event::TransferRejected(_)
            | Event::CatchUpDeferred { .. } => {}
        }
    }
}
