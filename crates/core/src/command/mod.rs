//! Engine inputs. Everything that can change state is a [`Command`], and
//! every command is stamped and sequenced before the engine sees it. The
//! sequenced stream *is* the public event log; replaying it through this
//! crate reproduces the state exactly.

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::access::{AccessDeposit, AccessEvidence, AccessPolicy, EligibilityRequest};
use crate::auth::{ClientAuth, Operator, RequestAuth};
use crate::awards::{AwardApproval, AwardCap};
use crate::benchmark::BenchmarkBatch;
use crate::close_spread::CloseSpreadCeiling;
use crate::corporate::CorporateAction;
use crate::deposits::{CustodyCheckpoint, DepositReceipt, DepositUpdate, LegacyDeposit, ReceiptMove};
use crate::election::{RegistryElection, RegistryInstallation};
use crate::emissions::{EmissionSchedule, TokenUnits};
use crate::governance::{GovernanceConfig, PassedProposal, VotedChange};
use crate::inputs::{InputCountersInit, MirroredInput};
use crate::listing_bounds::ListingNotice;
use crate::market::MarketSpec;
use crate::notes::NoteTerms;
use crate::operator_bounds::ParamsNotice;
use crate::operator_faults::{FaultProofConfig, ProvenFault};
use crate::params::{NotionalWeighting, ProtocolParams};
use crate::pre_open::Rollback;
use crate::price::SourceQuote;
use crate::protocol::ProtocolVersion;
use crate::request_limits::{RefusedRequest, ReissueRequest};
use crate::staking::{StakeSlash, StakingConfig};
use crate::sub_accounts::{OpenSubAccountRequest, SubAccountFactory, TransferRequest};
use crate::turns::{RegistryRotationSet, RegistryTurn};
use crate::types::{AccountId, MarketId, Millis, OrderId};

mod multi;
mod predicates;
mod requests;
pub use multi::*;
pub use requests::*;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    /// The account's signed professional or eligible-client declaration, from V24, with the API's
    /// actual screening input.
    AttestEligibility {
        request: EligibilityRequest,
        evidence: AccessEvidence,
    },
    /// An authenticated order with the API's actual screening input.
    AccessOrder {
        request: OrderRequest,
        evidence: AccessEvidence,
    },
    /// An authenticated withdrawal with the API's actual screening input.
    AccessWithdraw {
        request: WithdrawalRequest,
        evidence: AccessEvidence,
        payout_available: bool,
    },
    /// Retries the screening of a pending deposit; held and credited references refuse it.
    RetryDepositScreening {
        chain_ref: String,
        evidence: AccessEvidence,
    },
    /// A mock or historical custody deposit, including its funding address and screening input.
    AccessDeposit {
        deposit: AccessDeposit,
        evidence: AccessEvidence,
    },
    /// A new quorum-proven custody receipt with its vault caller and screening input, from `V24`;
    /// it is credited, left pending, or held uncredited.
    AccessCustodyDeposit {
        receipt: DepositReceipt,
        payer: Option<AccountId>,
        evidence: AccessEvidence,
    },
    /// An atomic custody replacement screened against its canonical payer, from `V26`.
    AccessCustodyReplacement {
        update: Box<DepositUpdate>,
        payer: Option<AccountId>,
        evidence: AccessEvidence,
    },
    /// Venue quotes from the feed handlers.
    Prices {
        market: MarketId,
        quotes: Vec<SourceQuote>,
    },
    /// Advances time when nothing else is happening, so session changes and
    /// rollovers fire on schedule.
    Tick,
    /// Legacy or mock credit, at most once per reference. The old configured tag is not a finality
    /// proof; receipt-finality rules require exact custody receipts for EVM credits.
    Deposit {
        account: AccountId,
        amount: Fixed,
        chain_ref: String,
    },
    /// A quorum-proven custody receipt transition, from V20.
    CustodyDeposit(Box<DepositUpdate>),
    /// From `V83`, every move of one reorganisation: each live receipt whose transaction-local deposit
    /// is canonical again in another block, possibly at another vault id, applied together.
    CustodyReorganisation {
        moves: Vec<ReceiptMove>,
    },
    /// Finalised scan progress, recorded after its receipts have settled.
    CustodyFinalised(CustodyCheckpoint),
    /// A trader asks to withdraw. If approved, the enclave signs a
    /// withdrawal the vault contract will honour.
    Withdraw {
        account: AccountId,
        amount: Fixed,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth: Option<RequestAuth>,
    },
    /// House capital in or out, applied at most once per `chain_ref`. Equity issuance against it
    /// is not designed yet; for now this only moves house NAV.
    HouseCapital {
        amount: Fixed,
        chain_ref: String,
    },
    PlaceOrder(OrderRequest),
    CancelOrder {
        account: AccountId,
        order_id: OrderId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth: Option<RequestAuth>,
    },
    /// From `V44`, cancels every resting order `account` holds, in order id order, each with the
    /// event a single cancel emits; a no-op with none. One signature and one nonce cover them all.
    CancelAll {
        account: AccountId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth: Option<RequestAuth>,
    },
    /// From `V44`, closes the account's whole position in each named market as one reduce-only
    /// market order apiece (from `V45` at most `Fixed::MAX_INPUT` units of a position), in list
    /// order, with the API's actual screening input as `AccessOrder` has for an order. `V44` is screened throughout, so there is no unscreened form.
    AccessCloseAll {
        request: CloseAllRequest,
        evidence: AccessEvidence,
    },
    /// From `V101`, opens or closes positions in several markets as one all-or-nothing order, with the
    /// API's actual screening input as `AccessCloseAll` has. Every leg fills, or none does and the
    /// account is left as it was.
    AccessMultiOrder {
        request: MultiOrderRequest,
        evidence: AccessEvidence,
    },
    /// From `V79`, sets, moves or removes the levels of a position, with the API's actual screening
    /// input as `AccessCloseAll` has.
    AccessSetPositionLevels {
        request: PositionLevelsRequest,
        evidence: AccessEvidence,
    },
    /// From `V99`, rests a one-cancels-other pair, with the API's actual screening input as `AccessCloseAll` has
    /// (`oco`).
    AccessPlaceOco {
        request: OcoRequest,
        evidence: AccessEvidence,
    },
    /// From `V94`, an owner opens its next sub-account, with the API's actual screening input of the owner
    /// (`sub_accounts`).
    AccessOpenSubAccount {
        request: OpenSubAccountRequest,
        evidence: AccessEvidence,
    },
    /// From `V94`, an owner moves cash between two of its accounts, with the API's actual screening input of
    /// the owner (`sub_accounts`).
    AccessTransferFunds {
        request: TransferRequest,
        evidence: AccessEvidence,
    },
    /// From `V95`, subscribes cash to the senior notes, with the API's actual screening input (`notes`).
    AccessSubscribeNotes {
        request: NotesRequest,
        evidence: AccessEvidence,
    },
    /// From `V95`, queues a redemption of senior notes, with the API's actual screening input (`notes`).
    AccessRedeemNotes {
        request: NotesRequest,
        evidence: AccessEvidence,
    },
    Admin(AdminCommand),
    /// An admin command the operator signed, from `V8`. From `V8`, an unsigned `Admin` operator
    /// command is refused once any deposit or house capital is credited. Boxed: admin commands are
    /// rare, and inline this one would grow every command.
    SignedAdmin(Box<AdminRequest>),
    /// From `V27`, the last fully verified finalized staking block, including empty ranges; from
    /// `V37` with its block time in milliseconds, which an elected key waits for; from `V65`, once the
    /// node reads it, the registry's turn state at that block: the boundary in milliseconds of the
    /// drawn turn naming the operator, or `null` when none does (`Governance::turns_from`); from `V67`
    /// that turn may begin up to a day after the block's time, as one drawn and not yet started; from `V121` a block
    /// time after the command's stamp is refused.
    StakingProgress {
        block: u64,
        block_hash: B256,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        block_time: Option<Millis>,
        #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
        named_turn: Option<Option<Millis>>,
    },
    /// From `V25`, a staking contract's `Staked` event, finalised: `amount` of MONKEY base units
    /// staked for `account`, credited once under `chain_ref`, in the finalised Ethereum `block`
    /// the event was mirrored from (see `Engine`'s staking frontier).
    Stake {
        account: AccountId,
        amount: TokenUnits,
        #[serde(default)]
        block: u64,
        chain_ref: String,
        /// From `V121`, its event's index in its contract's count and its block's time (`inputs`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<MirroredInput>,
    },
    /// From `V25`, a staking contract's `UnstakeCompleted` event, which fires only once the
    /// unstake cooldown has passed: `amount` of MONKEY base units unstaked for `account`, credited
    /// once under `chain_ref`, in the finalised Ethereum `block` the event was mirrored from.
    Unstake {
        account: AccountId,
        amount: TokenUnits,
        #[serde(default)]
        block: u64,
        chain_ref: String,
        /// From `V121`, its event's index in its contract's count and its block's time (`inputs`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<MirroredInput>,
    },
    /// From `V110`, a staking contract's `Slashed` event, finalised, credited once under its chain reference.
    Slash(StakeSlash),
    /// From `V37`, the operator registry's `RotationChanged` event, finalised: rotation turned on
    /// or off, and whether turning it off cancelled an election not yet in effect, credited once
    /// under `chain_ref`, in the finalised Ethereum `block` it was mirrored from.
    SwitchRotation {
        enabled: bool,
        election_cancelled: bool,
        block: u64,
        chain_ref: String,
        /// From `V121`, its event's index in its contract's count and its block's time (`inputs`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<MirroredInput>,
    },
    /// From `V37`, the operator registry's `Elected` event, finalised, credited once under its
    /// chain reference.
    ElectOperator(RegistryElection),
    /// From `V48`, the operator registry's `OperatorInstalled` event, finalised: the timelock
    /// installed `candidate`, whose `admin_key` takes effect seven days after the command is
    /// logged, credited once under its chain reference. The registry installs only while rotation
    /// is off; a mirror while it is on is refused.
    InstallOperator(RegistryInstallation),
    /// From `V51`, the operator schedule's `RotationSetAdopted` event, finalised, credited once under
    /// its chain reference.
    AdoptRotationSet(RegistryRotationSet),
    /// From `V51`, the operator schedule's `TurnAssigned` event, finalised, credited once under its
    /// chain reference.
    AssignTurn(RegistryTurn),
    /// From `V51`, the node's record that its enclave, running `release`, took the turn in effect: the
    /// first command the turn's member sequences in it, sealed like every command.
    TurnTaken {
        turn: u64,
        release: B256,
    },
    /// From `V112`, the node's record that it resumed from a log cut back to a checkpoint, dropping the commands
    /// after it (`pre_open`): applied alone, before anything else in its command.
    ResumeAfterRollback(Rollback),
    /// From `V56`, the vote contract's `ProposalPassed` event, finalised, credited once under its chain
    /// reference. Boxed, as `SignedAdmin` is.
    PassProposal(Box<PassedProposal>),
    /// From `V70`, the fault proof contract's `FaultProven` event, finalised, credited once under its
    /// chain reference.
    ProveFault(ProvenFault),
    /// From `V56`, a passed normal change whose notice has run, which the node sequences with the
    /// command it waits with; its outcome is an admin command's.
    ApplyProposal(Box<VotedChange>),
    /// From `V41`, registers `session_key` to place and cancel orders for `account` until
    /// `expires_at`, capped at `MAX_SESSION_KEY_EXPIRY_MS` ahead, or until revoked; only the
    /// account key's signature authorises it.
    RegisterSessionKey {
        account: AccountId,
        session_key: AccountId,
        expires_at: Millis,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth: Option<RequestAuth>,
    },
    /// From `V41`, revokes `session_key` for `account`, refusing its later requests distinctly; only
    /// the account key's signature authorises it.
    RevokeSessionKey {
        account: AccountId,
        session_key: AccountId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth: Option<RequestAuth>,
    },
    /// The compact record of a signed client request whose refusal changes no state (`request_limits`). The engine
    /// rejects it for the reason that it finds. Nodes send it in protocol version `V126` and later.
    RefusedRequest(RefusedRequest),
    /// A payout reissue request logged in full, with the API's actual screening input (`request_limits::reissue`).
    /// `latest_expires_at` is the expiry of the approval's latest authorization as the node's log holds it, in Unix
    /// seconds, or `None` when the log holds none. Nodes send it in protocol version `V128` and later.
    AccessReissue {
        request: ReissueRequest,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        latest_expires_at: Option<u64>,
        evidence: AccessEvidence,
    },
    /// The compact record of a payout reissue request that the engine rejects with no change of state but the refusal
    /// allowance (`request_limits::reissue`). `latest_expires_at` is as in `AccessReissue`. Nodes send it in protocol
    /// version `V128` and later.
    RefusedReissue {
        request: ReissueRequest,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        latest_expires_at: Option<u64>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum AdminCommand {
    /// Node-only activation with legacy EVM credits reconstructed from the verified public log.
    ActivateCustodyFinality {
        version: ProtocolVersion,
        legacy_deposits: Vec<LegacyDeposit>,
    },
    /// An immutable corporate instruction, submitted before the previous venue close.
    ScheduleCorporateAction(CorporateAction),
    /// Records the access source and freshness bound once, before any screened action can pass.
    SetAccessPolicy(AccessPolicy),
    SetParams(ProtocolParams),
    /// Lists a new market or replaces an existing market's spec.
    UpsertMarket(MarketSpec),
    SetBenchmarkRate {
        benchmark: String,
        annual_bps: i64,
    },
    /// An atomic publisher-history snapshot, installed before missed rollovers are charged.
    SetBenchmarkRates(BenchmarkBatch),
    /// The operator's stress floor for one market, or every market if `market` is `None`. The effective level is the
    /// higher of this and the automatic level, so the operator can raise stress but never suppress it. From `V46` the
    /// level is at most 1, and the floor lapses 72 hours after it is set.
    SetStressFloor {
        market: Option<MarketId>,
        level: usize,
    },
    /// Stops new risk in one market, or from `V8` in every market, listed now or later, if
    /// `market` is `None`. Reducing and closing trades stay allowed in every mode.
    SetReduceOnly {
        market: Option<MarketId>,
        reduce_only: bool,
    },
    /// Records how client requests are authorised from `V3`. A log records it once.
    SetClientAuth(ClientAuth),
    /// Records the operator whose signed admin commands apply from `V8`, with its ML-DSA-65 key's id when it names
    /// one. A log records it once.
    SetOperator(Operator),
    /// Records the id of the operator's ML-DSA-65 key, which `V108`'s activation needs first, beside `address`, the
    /// operator in effect's with no rotation pending. The node alone sequences it, from its config, beside that
    /// activation. A log records it once; later the id moves only with the key, by `RotateOperator`.
    SetOperatorPqKey {
        address: AccountId,
        pq_key_id: B256,
    },
    /// Gives parameters set before `V11`, which do not weigh markouts by notional, the node's
    /// weighting, so that `V11` can activate over them.
    SetToxicityNotional(NotionalWeighting),
    /// Applies `version`'s rules from this seq on. Versions only move forward.
    ActivateProtocol {
        version: ProtocolVersion,
    },
    /// From `V19`, records the MONKEY emission schedule: when period 0 starts, no earlier than this
    /// command, and its budget. A log records it once, and only signed by the operator.
    InitEmissions(EmissionSchedule),
    /// From `V25`, records the MONKEY staking config: the liquidity floor, the epoch length, when epoch 0 starts, and
    /// the unstake cooldown the staking contract enforces. A log records it once.
    InitStaking(StakingConfig),
    /// From `V35`, signed notice of a new profit fee or close-out level, and from `V49` of new stress
    /// parameters, which a `SetParams` may apply from the notice's time on, at least seven days
    /// after the sequenced time. Replaces a pending notice, whatever it names.
    AnnounceParams(ParamsNotice),
    /// From `V49`, signed notice of a listed market's new financing markup, which an `UpsertMarket`
    /// may apply from `effective_at` on, at least seven days after the sequenced time. Replaces that
    /// market's pending markup notice, from `V52` its pending listing notice.
    AnnounceMarkup {
        market: MarketId,
        markup_bps: i64,
        effective_at: Millis,
    },
    /// From `V52`, signed notice of a listed market's new spread bands, margin bands or financing markup, which an
    /// `UpsertMarket` may apply from the notice's time on, at least seven days after the sequenced time, each within
    /// the market's launch bounds (`listing_bounds`). Replaces that market's pending listing notice.
    AnnounceListing {
        market: MarketId,
        notice: ListingNotice,
    },
    /// From `V35`, signed rotation of the operator key to `address`, in effect seven days after it is logged. Replaces
    /// a pending rotation. From `V37`, refused while the operator registry has rotation on. From `V108` it names the
    /// pair: the new key's address and its ML-DSA-65 key's id, either of which may be the one in effect.
    RotateOperator {
        address: AccountId,
        /// From `V108`, the id of the new key's ML-DSA-65 key; left out of the encoding while absent, as before it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pq_key_id: Option<B256>,
    },
    /// From `V40`, installs the close-spread ceiling registry: one entry per listed market, kept apart from
    /// `MarketSpec` so a listing can neither replace nor raise one. The node alone sequences it, at genesis or carrying
    /// the config's ceilings into a log upgrading to `V40`; a log records it once, and later entries move only by an
    /// adopted `AdoptCloseSpreadCeiling`.
    SetCloseSpreadCeilings {
        ceilings: Vec<CloseSpreadCeiling>,
    },
    /// From `V40`, signed adoption of one close-spread ceiling — an entry for a market not yet listed, or a strictly
    /// lower value for an adopted one — in effect from `effective_at`, at least seven days after it is logged. Replaces
    /// a pending adoption. From `V52` an adoption for a market not yet listed names the `listing` its first listing
    /// must be, and none other does; left out of the encoding when none is named.
    AdoptCloseSpreadCeiling {
        market: MarketId,
        max_close_spread_bps: i64,
        effective_at: Millis,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        listing: Option<MarketSpec>,
    },
    /// From `V56`, records the vote contract the node mirrors and how long a fast-path restriction
    /// lasts. The node alone sequences it, from its config; a log records it once.
    SetGovernance(GovernanceConfig),
    /// From `V70`, records the fault proof contract the node mirrors and the penalty a proven fault
    /// carries. The node alone sequences it, from its config; a log records it once.
    SetFaultProof(FaultProofConfig),
    /// From `V104`, signed: sets an expiry's option volatility surface within the parameters' bounds and
    /// reprices its series (`options`).
    SetOptionSurface(crate::options::SurfaceChange),
    /// From `V107`, sets the volatility level of an underlying's binaries (`binary`).
    SetBinaryVol(crate::binary::VolChange),
    /// From `V78`, signed: shows `text` to clients as the operator's status notice, replacing the one in
    /// force (`notice`).
    SetNotice {
        text: String,
    },
    /// From `V78`, signed: removes the notice in force.
    ClearNotice,
    /// From `V81`, signed or voted: relists every market named at once, all or nothing, each as
    /// `UpsertMarket` would, with weekend scheduling and close-outs once after all of them: how an
    /// offset group's calendar changes.
    RelistMarkets {
        specs: Vec<MarketSpec>,
    },
    /// From `V89`, only by a passed vote: queues a bug bounty award at the scale's amount (`awards`).
    ApproveAward(AwardApproval),
    /// From `V89`, only by a passed vote: moves the cap on what one close pays awards (`awards`).
    SetAwardCap(AwardCap),
    /// From `V90`, one part of a carried genesis, which the node alone sequences, in genesis (`carry`).
    CarryState(crate::carry::CarryPart),
    /// From `V94`, records the factory sub-account addresses derive from. The node alone sequences it, from its
    /// config once the custody quorum has read the factory, whether or not votes govern; no vote carries it, and a
    /// log records it once (`sub_accounts`).
    SetSubAccountFactory(SubAccountFactory),
    /// From `V95`, starts the senior notes under the genesis's terms, which the node alone sequences, in genesis
    /// (`notes`).
    InitNotes(NoteTerms),
    /// From `V95`, only by a passed vote: sets the senior notes' terms (`notes`).
    SetNoteTerms(NoteTerms),
    /// From `V121`, the counters the log starts from (`inputs`), which the node alone sequences; a log records them
    /// once.
    InitInputCounters(InputCountersInit),
    /// Records that the log accepts deposits only as custody receipts, from this command on. The node alone sequences
    /// it, under vault custody, right before the activation of `ProtocolVersion::DEPOSIT_RECEIPTS_FROM`. No vote
    /// carries it, and a log records it once (`deposits::receipts_required`).
    RequireDepositReceipts,
}

/// An admin command with the operator's signature, nonce, and expiry, as `engine admin` signs and
/// posts it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AdminRequest {
    pub command: AdminCommand,
    pub auth: RequestAuth,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct Sequenced {
    pub seq: u64,
    pub ts: Millis,
    pub cmd: Command,
}

/// A field present in the encoding, `null` included, as `Some`: a frontier's `named_turn`, whose `null`
/// says the registry names no turn and whose absence says the node did not read it.
/// Error cases:
/// - a value that is neither `null` nor milliseconds
fn present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Option<Millis>>, D::Error> {
    Option::<Millis>::deserialize(deserializer).map(Some)
}
