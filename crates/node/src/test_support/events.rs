//! One sample of every engine event, for tests that must cover each kind.

use alloy::primitives::B256;
use engine_core::Fixed;
use engine_core::access::{AccessReject, EligibilityClass};
use engine_core::awards::{AwardApproved, AwardPaid, Severity};
use engine_core::binary::{BinaryFilled, BinaryListed, BinaryPayoutRow, BinarySettled, ExpiryKind};
use engine_core::carry::{CarrySource, StateCarried};
use engine_core::corporate::{Adjustment, CorporateAction};
use engine_core::deposits::{DepositBeneficiary, DepositReceipt, DepositReject, DepositStatus};
use engine_core::emissions::TokenUnits;
use engine_core::event::{CancelReason, Event, Fill, Reject};
use engine_core::inputs::InputSource;
use engine_core::levels::{LevelKind, LevelsRemoved};
use engine_core::notes::{
    NoteTerms, NoteTermsSet, NotesAccrued, NotesRedeemed, NotesRedemptionQueued, NotesSubscribed,
};
use engine_core::price::PriceError;
use engine_core::sub_accounts::{
    FundsReceived, FundsTransferred, SubAccountOpened, SubAccountRejected, TransferRejected,
};
use engine_core::types::{AccountId, Side};

use super::{covered, guaranteed, refusals};

/// One event of each kind and an order rejection for each reason; a new variant needs a sample here.
pub fn every_event() -> Vec<Event> {
    let (account, amount, market) = (AccountId([1; 20]), Fixed::from_int(5), 2);
    let reasons = [
        Reject::Access { reason: AccessReject::UnitedStates },
        Reject::PayoutUnavailable,
        Reject::UnknownMarket,
        Reject::UnknownOrder,
        Reject::InvalidOrder { reason: "qty".into() },
        Reject::MarketClosed,
        Reject::ReduceOnly,
        Reject::NoPrice { error: PriceError::Stale { fresh: 1, needed: 2 } },
        Reject::NoPrice { error: PriceError::Divergent { divergence_bps: 30 } },
        Reject::NoPrice { error: PriceError::OutOfRange { mid: -amount } },
        Reject::NoFxPrice { fx_market: 10 },
        Reject::Slippage { quoted: amount, live: amount, slippage_bps: 5 },
        Reject::InsufficientMargin { equity: amount, required: amount },
        Reject::WeekendMargin { equity: amount, required: amount },
        Reject::InsufficientFunds { available: amount },
        Reject::BelowMinimumWithdrawal { minimum: amount },
        Reject::HouseCapacity,
        Reject::CloseSpreadCeiling { ceiling_bps: 20 },
        Reject::TooManyOrders { max: 100 },
        Reject::TierOrderLimit { tier: 0, max: 25 },
        Reject::InvalidAmount,
        Reject::DuplicateReference,
        Reject::CustodyReceiptRequired,
        Reject::MissingSignature,
        Reject::InvalidSignature,
        Reject::InvalidNonce { expected: 3 },
        Reject::Expired { expires_at: 1_000 },
        Reject::ExpiryTooFar { latest: 2_000 },
        Reject::StakingNotInitialised,
        Reject::InsufficientStake,
        Reject::SlashUnsupported,
        Reject::CarriedFrontier { through: 90 },
        Reject::InvalidSessionKey,
        Reject::SessionKeyRevoked,
        Reject::SessionKeyExpired { expires_at: 1_500 },
        Reject::SessionKeyScope,
        Reject::SessionKeyUnsupported,
        Reject::TooManySessionKeys { max: 10 },
        Reject::BatchUnsupported,
        Reject::LevelTooClose { level: amount, min_distance_bps: 30, reference: amount },
        Reject::LevelsUnsupported,
        Reject::SubAccountsUnavailable,
        Reject::SubAccountRefused,
        Reject::NotCredited,
        Reject::TooManySubAccounts { max: 10 },
        Reject::SubAccountIndex { expected: 1 },
        Reject::TransferTarget,
        Reject::BelowMinimumTransfer { minimum: amount },
        Reject::NotesRefused { reason: "the senior notes are closed".into() },
        Reject::TrailsUnsupported,
        Reject::TrailOutOfRange { bps: 5_001, min_bps: 30, max_bps: 5_000 },
        Reject::TooManyTrails { max: 100_000 },
        Reject::OcoUnsupported,
        Reject::BinaryUnavailable { reason: "the strike is past its cut-off".into() },
    ];
    let reasons: Vec<Reject> =
        reasons.into_iter().chain(guaranteed::rejects(amount)).chain(refusals::rejects()).collect();
    for reason in &reasons {
        match reason {
            Reject::Access { .. }
            | Reject::PayoutUnavailable
            | Reject::UnknownMarket
            | Reject::UnknownOrder
            | Reject::InvalidOrder { .. }
            | Reject::MarketClosed
            | Reject::ReduceOnly
            | Reject::NoPrice { .. }
            | Reject::NoFxPrice { .. }
            | Reject::Slippage { .. }
            | Reject::InsufficientMargin { .. }
            | Reject::WeekendMargin { .. }
            | Reject::InsufficientFunds { .. }
            | Reject::BelowMinimumWithdrawal { .. }
            | Reject::HouseCapacity
            | Reject::CloseSpreadCeiling { .. }
            | Reject::TooManyOrders { .. }
            | Reject::TierOrderLimit { .. }
            | Reject::InvalidAmount
            | Reject::DuplicateReference
            | Reject::CustodyReceiptRequired
            | Reject::MissingSignature
            | Reject::InvalidSignature
            | Reject::InvalidSessionKey
            | Reject::SessionKeyRevoked
            | Reject::SessionKeyExpired { .. }
            | Reject::SessionKeyScope
            | Reject::SessionKeyUnsupported
            | Reject::TooManySessionKeys { .. }
            | Reject::BatchUnsupported
            | Reject::InvalidNonce { .. }
            | Reject::Expired { .. }
            | Reject::ExpiryTooFar { .. }
            | Reject::StakingNotInitialised
            | Reject::InsufficientStake
            | Reject::SlashUnsupported
            | Reject::CarriedFrontier { .. }
            | Reject::LevelTooClose { .. }
            | Reject::LevelsUnsupported
            | Reject::KnockOutUnavailable { .. }
            | Reject::BinaryUnavailable { .. }
            | Reject::RateLimited { .. }
            | Reject::SetupBudget
            | Reject::NotDeclared
            | Reject::UnknownPayout
            | Reject::ReissueStale { .. }
            | Reject::AuthorizationUsable { .. }
            | Reject::SubAccountsUnavailable
            | Reject::SubAccountRefused
            | Reject::NotCredited
            | Reject::TooManySubAccounts { .. }
            | Reject::SubAccountIndex { .. }
            | Reject::TransferTarget
            | Reject::BelowMinimumTransfer { .. }
            | Reject::NotesRefused { .. }
            | Reject::TrailsUnsupported
            | Reject::TrailOutOfRange { .. }
            | Reject::TooManyTrails { .. }
            | Reject::GuaranteedStopUnavailable { .. }
            | Reject::GuaranteedStopTooClose { .. }
            | Reject::GuaranteedStopTooFar { .. }
            | Reject::GuaranteedStopCap { .. }
            | Reject::OcoUnsupported => {}
        }
    }
    let fill = Fill {
        account,
        order_id: 3,
        market,
        side: Side::Sell,
        qty: amount,
        price: amount,
        index: amount,
        spread_bps: 4,
        realised_pnl: -amount,
        fx_index: Some(amount),
        profit_fee: Fixed::ZERO,
        hold_ms: None,
        profit_fee_bps: None,
        position: amount,
        liquidation: true,
    };
    let mut events: Vec<_> =
        reasons.into_iter().map(|reason| Event::OrderRejected { account, client_id: 1, reason }).collect();
    let receipt = DepositReceipt {
        block: 1,
        block_hash: B256::repeat_byte(1),
        tx_hash: B256::repeat_byte(2),
        log_index: 0,
        transaction_deposit_index: 0,
        deposit_id: 0,
        beneficiary: DepositBeneficiary::Trader { account },
        amount,
        event: None,
    };
    events.push(Event::CustodyDepositChanged {
        receipt: receipt.clone(),
        status: DepositStatus::Unfinalised,
        principal_delta: amount,
        uncredited: None,
    });
    events.push(Event::CustodyDepositRejected { receipt: receipt.clone(), reason: DepositReject::InvalidAmount });
    let house = DepositReceipt { beneficiary: DepositBeneficiary::House, ..receipt };
    events.push(Event::CustodyDepositChanged {
        receipt: house.clone(),
        status: DepositStatus::Unfinalised,
        principal_delta: amount,
        uncredited: None,
    });
    events.push(Event::CustodyDepositRejected { receipt: house, reason: DepositReject::InvalidAmount });
    events.extend([
        Event::CorporateActionScheduled {
            action: CorporateAction {
                id: "sample".into(),
                market,
                previous_close: 1000,
                ex_open: 2000,
                adjustment: Adjustment::Dividend { gross_per_unit: amount, withholding_rate: Fixed::from_bps(2500) },
            },
        },
        Event::CorporateEntitlementsCaptured { id: "sample".into(), market, at: 1000, accounts: 1 },
        Event::CorporateDividend { id: "sample".into(), market, account, quantity: amount, amount, fx_mark: None },
        Event::CorporateSplit { id: "sample".into(), market, new_units: 4, old_units: 1 },
        Event::CorporateCashInLieu { id: "sample".into(), market, account, amount },
        Event::CorporateActionApplied { id: "sample".into(), market, at: 2000 },
        Event::CorporateActionFailed { id: "sample".into(), market, at: 2000, reason: "inexact split".into() },
        Event::Deposited { account, amount },
        Event::DepositRejected { account, amount, chain_ref: "0xab:1".into(), reason: Reject::DuplicateReference },
        Event::WithdrawalApproved { account, amount, nonce: 1 },
        Event::WithdrawalQueued { account, amount, requested_seq: 12 },
        Event::WithdrawalQueueUpdated { account, requested_seq: 12, remaining: amount },
        Event::WithdrawalRejected { account, amount, reason: Reject::InsufficientFunds { available: amount } },
        Event::HouseCapitalMoved { amount, nav: amount },
        Event::OrderAccepted { account, client_id: 1, order_id: 3 },
        Event::MultiOrderAccepted { account, group: 12, legs: vec![(0, 3), (1, 4)] },
        Event::MultiOrderRejected { account, leg: Some(1), reason: Reject::MarketClosed },
        Event::MultiOrderRejected { account, leg: None, reason: Reject::BatchUnsupported },
        Event::OrderCancelled { account, order_id: 3, reason: CancelReason::Client },
        Event::OrderCancelled { account, order_id: 3, reason: CancelReason::Unfillable },
        Event::OrderCancelled { account, order_id: 3, reason: CancelReason::Split },
        Event::OrderCancelled { account, order_id: 3, reason: CancelReason::Linked },
        Event::Fill(fill),
        Event::CloseOut { account, equity: amount, margin: amount },
        Event::BadDebt { account, amount },
        Event::Financing { account, market, amount: -amount },
        Event::FinancingApplied {
            at: 1_792_000_000_000,
            span: 86_400_000,
            positions: 2,
            accounts: 1,
            net: amount,
            root: B256::repeat_byte(0x80),
        },
        Event::BenchmarkRateMissing { benchmark: "SOFR".into(), markets: vec![market] },
        Event::BenchmarkRateUndated { benchmark: "SOFR".into() },
        Event::BenchmarkRateObserved {
            benchmark: "SOFR".into(),
            effective_date: chrono::NaiveDate::from_ymd_opt(2026, 10, 20).expect("valid fixture date"),
            rollover_date: chrono::NaiveDate::from_ymd_opt(2026, 10, 20).expect("valid fixture date"),
            stale: false,
        },
        Event::MarketOpened { market },
        Event::MarketClosed { market },
        Event::MarketPreOpen { market, until: 1_793_000_000_000 },
        Event::MarketReopened { market, index: amount },
        Event::MarketRolled { market, contract: "ESH7".into(), adjustment: -amount },
        Event::StressChanged { market, level: 2 },
        Event::HouseLossChanged { level: 2, loss: amount },
        Event::PricesRejected { market, reason: "stale quote".into() },
        Event::EligibilityAttested { account, class: EligibilityClass::Professional },
        Event::EligibilityRejected { account, reason: Reject::InvalidSignature },
        Event::DepositPending {
            account: Some(account),
            payer: Some(account),
            amount,
            chain_ref: "pending".into(),
            reason: AccessReject::SourceUnavailable,
        },
        Event::DepositHeld {
            account: Some(account),
            payer: Some(account),
            amount,
            chain_ref: "held".into(),
            reason: AccessReject::PayerSanctioned,
        },
        Event::AdminApplied,
        Event::AdminRejected { reason: "bad params".into() },
        Event::InputRefused { reason: "a custody reference is over 256 bytes".into() },
        Event::TraceHorizonRefused { horizon: 1 << 32, boundary: None },
        Event::TraceHorizonRefused { horizon: 1 << 32, boundary: Some(1_700_000_000_000) },
        Event::MirroredInputRefused {
            source: InputSource::Staking,
            chain_ref: "0xstake:0".into(),
            reason: "the staking contract's event 2 is next, not 3".into(),
        },
        Event::EmissionAllocated { account, period: 3, weight: amount, amount: TokenUnits(250_000) },
        Event::EmissionPeriodClosed {
            period: 3,
            budget: TokenUnits(1_000_001),
            allocated: TokenUnits(1_000_000),
            cancelled: TokenUnits(1),
        },
        Event::EmissionPeriodsCancelled { first: 4, last: 9, cancelled: TokenUnits(6_000_006) },
        Event::Staked { account, amount: TokenUnits(7) },
        Event::Unstaked { account, amount: TokenUnits(7) },
        Event::Slashed { account, amount: TokenUnits(3) },
        Event::StakingRejected {
            account,
            amount: TokenUnits(7),
            chain_ref: "0xcd:2".into(),
            reason: Reject::InsufficientStake,
        },
        Event::DistributionAllocated { account, epoch: 3, amount: engine_core::UsdcUnits(4_000) },
        Event::OperatorShareAllocated { account, epoch: 3, amount: engine_core::UsdcUnits(1_000) },
        Event::OperatorShareWithheld { account, epoch: 3, amount: engine_core::UsdcUnits(500) },
        Event::DistributionEpochClosed {
            epoch: 3,
            nav: amount,
            floor: amount,
            excess: engine_core::UsdcUnits(4_001),
            allocated: engine_core::UsdcUnits(4_000),
            awarded: engine_core::UsdcUnits(200),
        },
        Event::AwardApproved(AwardApproved {
            award: 0,
            proposal: 7,
            account,
            severity: Severity::High,
            advisory: "GHSA-4v2c-9xq8-jm3w".into(),
            amount: Severity::High.amount(),
        }),
        Event::AwardPaid(AwardPaid {
            award: 0,
            account,
            epoch: 3,
            amount: engine_core::UsdcUnits(200),
            owed: engine_core::UsdcUnits(49_999_999_800),
        }),
        Event::DistributionEpochsSkipped { first: 4, last: 9 },
        Event::NotesSubscribed(NotesSubscribed { account, amount, claim: amount }),
        Event::NotesRedemptionQueued(NotesRedemptionQueued { account, ticket: 0, amount, due: 1_795_000_000_000 }),
        Event::NotesRedeemed(NotesRedeemed {
            account,
            ticket: 0,
            amount,
            value: Fixed::ONE,
            paid: amount,
            claim: Fixed::ZERO,
        }),
        Event::NotesAccrued(NotesAccrued { epoch: 3, until: 1_793_000_000_000, accrued: amount, claims: amount }),
        Event::NoteTermsSet(NoteTermsSet {
            terms: NoteTerms {
                coupon_bps: 500,
                tier_boosts_bps: vec![0, 2_000],
                coverage_bps: 30_000,
                redemption_notice_ms: 2_419_200_000,
                cut_notice_ms: 3_024_000_000,
            },
            applies_at: Some(1_796_000_000_000),
        }),
        Event::NotesRejected { account, amount, reason: Reject::InsufficientFunds { available: Fixed::ZERO } },
        Event::StateCarried(StateCarried {
            source: CarrySource { chain_id: 42_161, vault: account, seq: 70, root: B256::repeat_byte(7) },
            accounts: 3,
            entitled: TokenUnits(9_000),
            staked: TokenUnits(4_000),
            awards: 1,
        }),
        Event::RotationSwitched { enabled: true, election_cancelled: false },
        Event::OperatorElected {
            epoch: 3,
            candidate: account,
            admin_key: account,
            admin_pq_key_id: None,
            effective_at: 1_793_000_000_000,
        },
        Event::OperatorInstalled {
            candidate: account,
            admin_key: account,
            admin_pq_key_id: None,
            effective_at: 1_793_000_000_000,
        },
        Event::ElectionRejected { chain_ref: "0xef:4".into(), reason: "rotation is off".into() },
        Event::ElectionRefused {
            epoch: 3,
            candidate: account,
            admin_key: account,
            reason: "no ML-DSA-65 key id".into(),
        },
        Event::InstallationRefused { candidate: account, admin_key: account, reason: "no ML-DSA-65 key id".into() },
        Event::RotationSetAdopted { set: 1, epoch: 3, effective_at: 1_793_000_000_000 },
        Event::TurnAssigned {
            turn: 20_754,
            position: 0,
            reason: engine_core::turns::TurnReason::Draw,
            candidate: account,
            admin_key: account,
            admin_pq_key_id: None,
            applies_at: 1_793_226_600_000,
        },
        Event::TurnRefused {
            turn: 20_754,
            position: 1,
            cause: engine_core::turns::TurnReason::Skip,
            candidate: account,
            admin_key: account,
            reason: "no notice".into(),
        },
        Event::TurnTaken { turn: 20_754, candidate: account, release: engine_core::eip712::B256::repeat_byte(1) },
        Event::OperatorFaultProven {
            member: account,
            turn: 20_754,
            position: 0,
            signer_epoch: 1,
            seq: 42,
            decays_until: 1_793_864_000_000,
        },
        Event::OperatorFaultRefused {
            member: account,
            turn: 20_754,
            position: 0,
            reason: "fault proofs need protocol V70".into(),
        },
        Event::TurnTakenRejected { reason: "turn 20754 is not the turn in effect".into() },
        Event::RolledBack(engine_core::pre_open::Rollback {
            checkpoint_seq: 40,
            checkpoint_root: engine_core::eip712::B256::repeat_byte(0x40),
            from_ms: 1_792_999_000_000,
            to_ms: 1_793_000_000_000,
        }),
        Event::RollbackRefused { reason: "a resumption after a rollback needs protocol V112".into() },
        Event::ProposalScheduled { proposal: 1, applies_at: 1_793_604_800_000 },
        Event::RestrictionApplied { proposal: 2, expires_at: 1_793_086_400_000 },
        Event::ProposalRefused { proposal: 3, reason: "rotation is off, so the timelock governs".into() },
        Event::RestrictionLapsed { proposal: 2 },
        Event::CatchUpDeferred { due: 1_793_000_000_000 },
        Event::SessionKeyRegistered { account, session_key: account, expires_at: 1_500 },
        Event::SessionKeyRevoked { account, session_key: account },
        Event::SessionKeyRejected { account, session_key: account, reason: Reject::SessionKeyScope },
        Event::PositionLevelsSet {
            account,
            market,
            take_profit: Some(amount),
            stop_loss: None,
            trail_bps: Some(50),
            guaranteed_stop: false,
        },
        Event::PositionLevelTriggered { account, market, level: LevelKind::StopLoss, price: amount, order_id: 9 },
        Event::PositionLevelsRemoved {
            account,
            market,
            take_profit: Some(amount),
            stop_loss: Some(amount),
            trail_bps: None,
            guaranteed_stop: true,
            reason: LevelsRemoved::StopLoss,
        },
        guaranteed::filled(account, market, amount),
        refusals::refused(account, Some(Reject::InvalidNonce { expected: 2 })),
        refusals::refused(account, None),
        Event::WriteOffRepaid { account, amount },
        Event::SubAccountOpened(SubAccountOpened { account, sub_account: AccountId([2; 20]), index: 0 }),
        Event::SubAccountRejected(SubAccountRejected {
            account,
            index: 1,
            reason: Reject::SubAccountIndex { expected: 0 },
        }),
        Event::FundsTransferred(FundsTransferred { account, to: AccountId([2; 20]), amount }),
        Event::FundsReceived(FundsReceived { account, from: AccountId([2; 20]), amount }),
        Event::TransferRejected(TransferRejected {
            account,
            to: AccountId([2; 20]),
            amount,
            reason: Reject::TransferTarget,
        }),
        Event::BinaryListed(BinaryListed {
            market: 1 << 30,
            underlying: market,
            kind: ExpiryKind::Daily,
            strike: amount,
            expiry_ms: 9,
        }),
        Event::BinaryFilled(BinaryFilled {
            account,
            market: 1 << 30,
            side: Side::Buy,
            qty: amount,
            price: Fixed::ONE,
            cash: -amount,
            held: amount,
        }),
        Event::BinarySettled(BinarySettled {
            market: 1 << 30,
            strike: amount,
            expiry_ms: 9,
            average: Some(amount),
            yes: true,
            void: false,
            holders: 1,
            paid: amount,
            payouts_root: B256::repeat_byte(4),
            remaining: 2,
        }),
        BinaryPayoutRow { account, market: 1 << 30, qty: amount, payout: amount }.event(),
    ]);
    events.extend(refusals::reissues(account));
    covered::every_variant(&events);
    events
}
