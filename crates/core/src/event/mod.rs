//! Engine outputs and the typed reasons a command is refused.

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::access::{AccessReject, EligibilityClass};
use crate::awards::{AwardApproved, AwardPaid};
use crate::corporate::CorporateAction;
use crate::deposits::{DepositReceipt, DepositReject, DepositStatus};
use crate::eip712::B256;
use crate::emissions::TokenUnits;
use crate::inputs::InputSource;
use crate::levels::{LevelKind, LevelsRemoved};
use crate::notes::{NoteTermsSet, NotesAccrued, NotesRedeemed, NotesRedemptionQueued, NotesSubscribed};
use crate::pre_open::Rollback;
use crate::staking::UsdcUnits;
use crate::sub_accounts::{FundsReceived, FundsTransferred, SubAccountOpened, SubAccountRejected, TransferRejected};
use crate::turns::TurnReason;
use crate::types::{AccountId, MarketId, Millis, OrderId};

mod fill;
mod reject;
mod sink;
pub use fill::{CancelReason, Fill, GuaranteedStopFill};
pub use reject::{GuaranteedStopCapScope, Reject};
pub(crate) use sink::{Earlier, Events};

/// Engine outputs. Clients and the custody layer act on events; they never read state directly.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    CorporateActionScheduled {
        action: CorporateAction,
    },
    CorporateEntitlementsCaptured {
        id: String,
        market: MarketId,
        at: Millis,
        accounts: usize,
    },
    /// Signed account credit in USD; negative for a short's gross debit.
    CorporateDividend {
        id: String,
        market: MarketId,
        account: AccountId,
        quantity: Fixed,
        amount: Fixed,
        fx_mark: Option<Fixed>,
    },
    CorporateSplit {
        id: String,
        market: MarketId,
        new_units: u32,
        old_units: u32,
    },
    CorporateActionApplied {
        id: String,
        market: MarketId,
        at: Millis,
    },
    /// Signed USD realised by closing, at the post-split mark, the fraction a split rounded off a position.
    CorporateCashInLieu {
        id: String,
        market: MarketId,
        account: AccountId,
        amount: Fixed,
    },
    /// No partial adjustment. A failed split stops its market dealing; a failed dividend pays nothing.
    CorporateActionFailed {
        id: String,
        market: MarketId,
        at: Millis,
        reason: String,
    },
    EligibilityAttested {
        account: AccountId,
        class: EligibilityClass,
    },
    EligibilityRejected {
        account: AccountId,
        reason: Reject,
    },
    /// Uncredited until a retry finds the account declared, its subjects classified, and the source working.
    DepositPending {
        chain_ref: String,
        account: Option<AccountId>,
        payer: Option<AccountId>,
        amount: Fixed,
        reason: AccessReject,
    },
    /// The collateral stays in custody and never enters client balances or house NAV.
    DepositHeld {
        chain_ref: String,
        account: Option<AccountId>,
        payer: Option<AccountId>,
        amount: Fixed,
        reason: AccessReject,
    },
    Deposited {
        account: AccountId,
        amount: Fixed,
    },
    /// A deposit the engine refused to credit: out of range, or a reference already credited.
    DepositRejected {
        account: AccountId,
        amount: Fixed,
        chain_ref: String,
        reason: Reject,
    },
    CustodyDepositChanged {
        receipt: DepositReceipt,
        status: DepositStatus,
        /// External principal movement; adoption and finality do not move cash again.
        principal_delta: Fixed,
        /// From `V24`, the access refusal that keeps the receipt's principal out of cash.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uncredited: Option<AccessReject>,
    },
    CustodyDepositRejected {
        receipt: DepositReceipt,
        reason: DepositReject,
    },
    WithdrawalApproved {
        account: AccountId,
        amount: Fixed,
        nonce: u64,
    },
    /// A V22 whole-USDC reservation, in FIFO order, excluded from the account's trading balance.
    WithdrawalQueued {
        account: AccountId,
        amount: Fixed,
        requested_seq: u64,
    },
    /// The reservation left after an approval; zero means this request left the queue.
    WithdrawalQueueUpdated {
        account: AccountId,
        requested_seq: u64,
        remaining: Fixed,
    },
    WithdrawalRejected {
        account: AccountId,
        amount: Fixed,
        reason: Reject,
    },
    HouseCapitalMoved {
        amount: Fixed,
        nav: Fixed,
    },
    OrderAccepted {
        account: AccountId,
        client_id: u64,
        order_id: OrderId,
    },
    OrderRejected {
        account: AccountId,
        client_id: u64,
        reason: Reject,
    },
    /// From `V101`, every leg of a multi-leg order filled: `group` is the command's seq, and `legs` pairs each
    /// leg's list index with the order id of its fill, which the `Fill` events that follow carry. Positions
    /// net per market, so the group names the order that opened or closed a leg, not a position.
    MultiOrderAccepted {
        account: AccountId,
        group: u64,
        legs: Vec<(u32, OrderId)>,
    },
    /// From `V101`, a multi-leg order was refused and no leg filled: `leg` is the list index of the leg whose
    /// refusal `reason` is, or `None` when the order as a whole is refused (its signature, access, shape or
    /// the account's margin).
    MultiOrderRejected {
        account: AccountId,
        leg: Option<u32>,
        reason: Reject,
    },
    OrderCancelled {
        account: AccountId,
        order_id: OrderId,
        reason: CancelReason,
    },
    Fill(Fill),
    /// From `V79`, the levels a request or an order's fill set on the position in `market`; neither if removed.
    PositionLevelsSet {
        account: AccountId,
        market: MarketId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        take_profit: Option<Fixed>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stop_loss: Option<Fixed>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trail_bps: Option<i64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        guaranteed_stop: bool,
    },
    /// From `V79`, a level the position's closing price reached: `price` is the level, `order_id` the closing fill's.
    PositionLevelTriggered {
        account: AccountId,
        market: MarketId,
        level: LevelKind,
        price: Fixed,
        order_id: OrderId,
    },
    /// From `V79`, the levels removed from the position in `market`, or an order named for none, and why.
    PositionLevelsRemoved {
        account: AccountId,
        market: MarketId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        take_profit: Option<Fixed>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stop_loss: Option<Fixed>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trail_bps: Option<i64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        guaranteed_stop: bool,
        reason: LevelsRemoved,
    },
    /// From `V97`, a guaranteed stop fired.
    GuaranteedStopFilled(GuaranteedStopFill),
    /// From `V107`, the engine listed a binary.
    BinaryListed(crate::binary::BinaryListed),
    /// From `V107`, a contract of a binary was bought, sold back or opened short.
    BinaryFilled(crate::binary::BinaryFilled),
    /// From `V107`, a binary settled or was voided, with the root over its holders' payouts.
    BinarySettled(crate::binary::BinarySettled),
    /// A holder's payout at a binary's settlement as the account history lists it: a row of the settlement's derived
    /// output (`Engine::take_derived`), which no command logs.
    BinaryPayout(crate::binary::BinaryPayoutRow),
    CloseOut {
        account: AccountId,
        equity: Fixed,
        margin: Fixed,
    },
    /// Loss beyond the account's balance, absorbed by the house (negative balance protection).
    BadDebt {
        account: AccountId,
        amount: Fixed,
    },
    /// From `V83`, a deposit credited again repaid the house, from its principal, what the house wrote off
    /// (`BadDebt`) against the account since the deposit's reversal, at most that principal.
    WriteOffRepaid {
        account: AccountId,
        amount: Fixed,
    },
    Financing {
        account: AccountId,
        market: MarketId,
        amount: Fixed,
    },
    /// From `V80`, a rollover's financing in place of a `Financing` event per position: the rollover, the time it
    /// charged for, the positions and accounts charged, what the accounts paid the house net of what it credited
    /// them, and the root over each account's charges (`financing`); the rows are `Engine::take_derived`'s.
    FinancingApplied {
        at: Millis,
        span: Millis,
        positions: u64,
        accounts: u64,
        net: Fixed,
        root: B256,
    },
    /// At a rollover from `V14`, a benchmark with no rate and the markets that use it, which accrue no
    /// financing for that day.
    BenchmarkRateMissing {
        benchmark: String,
        markets: Vec<MarketId>,
    },
    /// A legacy rate with unknown publisher date still applies and raises a Critical alert.
    BenchmarkRateUndated {
        benchmark: String,
    },
    /// The dated rate selected at a V18 rollover; stale observations still apply.
    BenchmarkRateObserved {
        benchmark: String,
        effective_date: chrono::NaiveDate,
        rollover_date: chrono::NaiveDate,
        stale: bool,
    },
    MarketOpened {
        market: MarketId,
    },
    MarketClosed {
        market: MarketId,
    },
    /// From `V112`, a market entered its pre-open window, or one it is in runs to a later end: nothing fills in it
    /// until its reopening, the first stamp from `until` at which it is in its session and has an index
    /// (`pre_open`).
    MarketPreOpen {
        market: MarketId,
        until: Millis,
    },
    /// From `V112`, a market reopened from its pre-open window at `index`, the one price every order and level its
    /// reopening fills trades at.
    MarketReopened {
        market: MarketId,
        index: Fixed,
    },
    /// From `V21`, a market priced from futures moved onto `contract`; `adjustment` is what its index
    /// now adds to that contract's median, so the index did not move at the roll.
    MarketRolled {
        market: MarketId,
        contract: String,
        adjustment: Fixed,
    },
    StressChanged {
        market: MarketId,
        level: usize,
    },
    /// From `V62`, the stress level the house's marked loss over the trailing day sets in every market changed
    /// after a command (`house_loss`): the highest whose loss threshold `loss` is above, 0 when none.
    HouseLossChanged {
        level: usize,
        loss: Fixed,
    },
    /// A price update the engine ignored: an unknown market, a malformed venue quote, a quote
    /// stamped more than `MAX_QUOTE_LEAD_MS` after the sequenced time, a quote for a futures contract
    /// the market does not take, or, from `V21`, a quote stamped while the market is closed.
    PricesRejected {
        market: MarketId,
        reason: String,
    },
    AdminApplied,
    AdminRejected {
        reason: String,
    },
    /// From `V114`, a command refused before it acted because an input passes its size cap (`bounds`): `reason` names
    /// the cap and echoes none of the input.
    InputRefused {
        reason: String,
    },
    /// The refusal of a signed request that a compact record logs, in protocol version `V126` and later
    /// (`request_limits`). It contains the record's account, signing key and nonce, and the command contains the full
    /// record. `reason` is the refusal that the engine finds for the request at the sequencer's timestamp. It is `None`
    /// when the engine finds none. The request was then not run, and the node answers it as one to send again.
    RequestRefused {
        account: AccountId,
        signer: AccountId,
        nonce: u64,
        reason: Option<Reject>,
    },
    /// A payout reissue request that the engine queued, in protocol version `V128` and later (`request_limits::reissue`).
    /// The node then signs the approval of `account` under the payout nonce `nonce` again.
    ReissueQueued {
        account: AccountId,
        nonce: u64,
    },
    /// A payout reissue request that the engine rejected (`request_limits::reissue`). `nonce` is the payout nonce of the
    /// approval that the request names. `reason` is the refusal that the engine finds at the sequencer's timestamp. It
    /// is `None` when the engine finds no reason for a compact record. The node answers such a record as a request to
    /// send again. In protocol versions up to `V127`, `reason` is `None` for every reissue command.
    ReissueRefused {
        account: AccountId,
        nonce: u64,
        reason: Option<Reject>,
    },
    /// From `V120`, a command undone and refused because its trace reached `horizon` micro-steps less those kept for
    /// its end (`machine::horizon`). `boundary` names the first boundary of a catch-up it could not defer past that
    /// boundary, which no later command passes either.
    TraceHorizonRefused {
        horizon: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        boundary: Option<Millis>,
    },
    /// From `V121`, a mirrored command of a counted source refused before it acted (`inputs`): it named no index or
    /// another than the next in its contract's count, or fields its event's record cannot be rebuilt from. Nothing
    /// changed, the counter included.
    MirroredInputRefused {
        source: InputSource,
        chain_ref: String,
        reason: String,
    },
    /// From `V19`, an account's share of a finalised emission period: `weight` is its eligible
    /// realised loss in USD (from `V32` less any emission debt it pays, and from `V68` grown by its
    /// tier's emissions boost), and `amount` the base units added to its entitlement.
    EmissionAllocated {
        account: AccountId,
        period: u64,
        weight: Fixed,
        amount: TokenUnits,
    },
    /// From `V19`, a finalised emission period: its budget, what accounts were allocated, and the remainder,
    /// cancelled for good.
    EmissionPeriodClosed {
        period: u64,
        budget: TokenUnits,
        allocated: TokenUnits,
        cancelled: TokenUnits,
    },
    /// From `V19`, the periods from `first` to `last` that no command fell in, whose budgets are cancelled for good.
    EmissionPeriodsCancelled {
        first: u64,
        last: u64,
        cancelled: TokenUnits,
    },
    /// From `V25`, a staking contract's `Staked` event mirrored: `amount` of MONKEY base units added to `account`'s
    /// stake.
    Staked {
        account: AccountId,
        amount: TokenUnits,
    },
    /// From `V25`, a staking contract's `UnstakeCompleted` event mirrored: `amount` of MONKEY base
    /// units removed from `account`'s stake, its cooldown having passed.
    Unstaked {
        account: AccountId,
        amount: TokenUnits,
    },
    /// From `V110`, a staking contract's `Slashed` event mirrored: `amount` of MONKEY base units a dispute contract
    /// slashed removed from `account`'s stake.
    Slashed {
        account: AccountId,
        amount: TokenUnits,
    },
    /// From `V25`, a stake or unstake mirror the engine refused: before staking is initialised, a
    /// zero amount, a reference already credited, or an unstake above the account's stake; from `V110` a slash
    /// likewise, or one before it.
    StakingRejected {
        account: AccountId,
        amount: TokenUnits,
        chain_ref: String,
        reason: Reject,
    },
    /// From `V25`, an account's share of a closed distribution epoch: `amount` of USDC base units
    /// added to its cumulative distribution, which the vault pays against a checkpoint proof.
    DistributionAllocated {
        account: AccountId,
        epoch: u64,
        amount: UsdcUnits,
    },
    /// From `V47`, the operator's share of a closed epoch: `amount` of USDC base units added to the cumulative
    /// distribution of the candidate seated under the key in effect, or of the key's address for an operator no
    /// election installed, in the leaf of its `DistributionAllocated` if it stakes. From `V50` one for each account
    /// whose time in office earned a part, in account order.
    OperatorShareAllocated {
        account: AccountId,
        epoch: u64,
        amount: UsdcUnits,
    },
    /// From `V70`, what a proven fault's haircut withheld from `account`'s part of the operator's share
    /// of a closed epoch: `amount` USDC base units that went to stakers instead.
    OperatorShareWithheld {
        account: AccountId,
        epoch: u64,
        amount: UsdcUnits,
    },
    /// From `V89`, an award a passed vote approved, queued at the back (`awards`).
    AwardApproved(AwardApproved),
    /// From `V89`, what an epoch close paid an award, credited to its recipient's distribution, before the
    /// operator's share and the stakers'.
    AwardPaid(AwardPaid),
    /// From `V90`, a carried genesis applied in full (`carry`).
    StateCarried(crate::carry::StateCarried),
    /// From `V95`, cash an account moved into the senior notes (`notes`).
    NotesSubscribed(NotesSubscribed),
    /// From `V95`, a redemption of senior notes queued until its notice has run.
    NotesRedemptionQueued(NotesRedemptionQueued),
    /// From `V95`, a queued redemption paid into its account's balance at a note's value then.
    NotesRedeemed(NotesRedeemed),
    /// From `V95`, the coupon an epoch close accrued into every holding before it measured its excess.
    NotesAccrued(NotesAccrued),
    /// From `V95`, the senior notes' terms: in force, or with `applies_at` waiting out the cut notice.
    NoteTermsSet(NoteTermsSet),
    /// From `V95`, a subscription or redemption the engine refused.
    NotesRejected {
        account: AccountId,
        amount: Fixed,
        reason: Reject,
    },
    /// From `V25`, a closed distribution epoch: the NAV and floor it measured, the excess above the floor in whole
    /// USDC base units, from `V95` measured after the senior notes' value, which `nav` includes, and what was
    /// allocated of it: from `V89` to awards first (`awarded`, left out at zero), to stakers, and from `V47` to the
    /// operator. House cash fell by the allocated total; the dust is the house's.
    DistributionEpochClosed {
        epoch: u64,
        nav: Fixed,
        floor: Fixed,
        excess: UsdcUnits,
        allocated: UsdcUnits,
        #[serde(default, skip_serializing_if = "UsdcUnits::is_zero")]
        awarded: UsdcUnits,
    },
    /// From `V25`, the distribution epochs from `first` to `last` whose end no command witnessed, and from `V75`
    /// every unclosed epoch before the latest that sequenced time and the staking mirror have both passed, a day
    /// late included; they allocate nothing, and the close after them distributes the whole excess then.
    DistributionEpochsSkipped {
        first: u64,
        last: u64,
    },
    /// From `V37`, the operator registry turned rotation on or off, mirrored; `election_cancelled`
    /// when turning it off cancelled the last election before it took effect.
    RotationSwitched {
        enabled: bool,
        election_cancelled: bool,
    },
    /// From `V37`, an election the operator registry made, mirrored: `admin_key` signs admin
    /// commands from `effective_at`, when it is not the key in effect already; from `V111` with its ML-DSA-65 key
    /// `admin_pq_key_id`.
    OperatorElected {
        epoch: u64,
        candidate: AccountId,
        admin_key: AccountId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        admin_pq_key_id: Option<B256>,
        effective_at: Millis,
    },
    /// From `V48`, an operator the timelock installed, mirrored: `admin_key` signs admin commands
    /// from `effective_at`, seven days after the installation was logged, when it is not the key
    /// in effect already; from `V111` with its ML-DSA-65 key `admin_pq_key_id`.
    OperatorInstalled {
        candidate: AccountId,
        admin_key: AccountId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        admin_pq_key_id: Option<B256>,
        effective_at: Millis,
    },
    /// From `V37`, a registry mirror the engine refused: before `V37` or staking, a reference
    /// already credited, or an event that contradicts the registry state the log holds.
    ElectionRejected {
        chain_ref: String,
        reason: String,
    },
    /// Once the log records the operator's ML-DSA-65 key id (`V108`), an election whose time came but whose key,
    /// another address with no ML-DSA-65 key id, does not take over: the key in effect and its id stay.
    ElectionRefused {
        epoch: u64,
        candidate: AccountId,
        admin_key: AccountId,
        reason: String,
    },
    /// Once the log records the operator's ML-DSA-65 key id (`V108`), an installation whose time came but whose key,
    /// another address with no ML-DSA-65 key id, does not take over: the key in effect and its id stay.
    InstallationRefused {
        candidate: AccountId,
        admin_key: AccountId,
        reason: String,
    },
    /// From `V51`, a rotation set the operator schedule adopted, mirrored; it takes effect on chain at `effective_at`.
    RotationSetAdopted {
        set: u32,
        epoch: u64,
        effective_at: Millis,
    },
    /// From `V51`, a turn the operator schedule assigned, mirrored: `admin_key` signs admin commands from `applies_at`;
    /// from `V111` with the ML-DSA-65 key `admin_pq_key_id` its set named beside it.
    TurnAssigned {
        turn: u64,
        position: u16,
        reason: TurnReason,
        candidate: AccountId,
        admin_key: AccountId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        admin_pq_key_id: Option<B256>,
        applies_at: Millis,
    },
    /// From `V51`, a turn assignment credited but refused, so the key in effect stays: no set mirrored
    /// seven days earlier names its key, or its turn is over; or, once the log records the operator's ML-DSA-65
    /// key id (`V108`), when its time came, it named another address with no ML-DSA-65 key id.
    TurnRefused {
        turn: u64,
        position: u16,
        /// Why the schedule named it.
        cause: TurnReason,
        candidate: AccountId,
        admin_key: AccountId,
        reason: String,
    },
    /// From `V70`, a fault the fault proof contract proved, mirrored: `member`'s enclave signed two heads
    /// of turn `turn`'s assignment at `position` under `signer_epoch` that disagree at `seq`. Its
    /// haircut restarts at the penalty and reaches nothing at `decays_until`.
    OperatorFaultProven {
        member: AccountId,
        turn: u64,
        position: u16,
        signer_epoch: u64,
        seq: u64,
        decays_until: Millis,
    },
    /// A fault the fault proof contract proved, credited but refused before `V70` is in force or the
    /// contract is recorded: it changes nothing else.
    OperatorFaultRefused {
        member: AccountId,
        turn: u64,
        position: u16,
        reason: String,
    },
    /// From `V51`, the turn's member started sequencing it, in an enclave running `release`.
    TurnTaken {
        turn: u64,
        candidate: AccountId,
        release: B256,
    },
    /// From `V51`, a `TurnTaken` the engine refused.
    TurnTakenRejected {
        reason: String,
    },
    /// From `V112`, the node resumed from a log cut back to a checkpoint, which the engine records (`pre_open`).
    RolledBack(Rollback),
    /// A `ResumeAfterRollback` the engine refused: it changes nothing.
    RollbackRefused {
        reason: String,
    },
    /// From `V56`, a passed normal change mirrored: it applies from `applies_at`, when the node
    /// sequences `ApplyProposal` naming it.
    ProposalScheduled {
        proposal: u64,
        applies_at: Millis,
    },
    /// From `V56`, a passed fast-path proposal mirrored and in force as a restriction until `expires_at`.
    RestrictionApplied {
        proposal: u64,
        expires_at: Millis,
    },
    /// From `V56`, a passed proposal credited but refused.
    ProposalRefused {
        proposal: u64,
        reason: String,
    },
    /// From `V56`, a restriction whose lifetime ran out.
    RestrictionLapsed {
        proposal: u64,
    },
    /// From `V41`, a session key the account registered: the key may place and cancel orders for
    /// the account until `expires_at` or an account-signed revocation.
    SessionKeyRegistered {
        account: AccountId,
        session_key: AccountId,
        expires_at: Millis,
    },
    /// From `V41`, a session key the account revoked: its later requests refuse distinctly.
    SessionKeyRevoked {
        account: AccountId,
        session_key: AccountId,
    },
    /// From `V41`, a session key registration or revocation the engine refused.
    SessionKeyRejected {
        account: AccountId,
        session_key: AccountId,
        reason: Reject,
    },
    /// From `V94`, an owner opened a sub-account (`sub_accounts`).
    SubAccountOpened(SubAccountOpened),
    /// From `V94`, an open request the engine refused.
    SubAccountRejected(SubAccountRejected),
    /// From `V94`, cash left an account for another of its owner's, which the paired `FundsReceived` names.
    FundsTransferred(FundsTransferred),
    /// From `V94`, cash reached an account from another of its owner's.
    FundsReceived(FundsReceived),
    /// From `V94`, a transfer the engine refused.
    TransferRejected(TransferRejected),
    /// From `V33`, a command stamped more than `MAX_CATCH_UP_BOUNDARIES` boundaries past the schedule caught up on that
    /// many and did nothing else but for a benchmark batch's outcome; `due` is the first boundary still waiting. From
    /// `V100` the same for a command stamped past more than `MAX_NOTE_EPOCHS_PER_COMMAND` staking epochs' ends the
    /// senior notes have yet to accrue to: it accrued that many, and `due` is the next epoch's end.
    CatchUpDeferred {
        due: Millis,
    },
}

#[cfg(test)]
mod tests;
