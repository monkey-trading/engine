//! Why a command was refused, as events carry it.

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::access::AccessReject;
use crate::price::PriceError;
use crate::types::{MarketId, Millis};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reject {
    Access {
        reason: AccessReject,
    },
    /// The node cannot yet pay an on-chain withdrawal; no collateral is debited.
    PayoutUnavailable,
    UnknownMarket,
    UnknownOrder,
    InvalidOrder {
        reason: String,
    },
    MarketClosed,
    ReduceOnly,
    /// The market has no index price. `error` is nested because `PriceError` carries its own `kind`
    /// tag.
    NoPrice {
        error: PriceError,
    },
    /// The market is quoted in another currency than USD, and its FX market has no price to convert
    /// at.
    NoFxPrice {
        fx_market: MarketId,
    },
    /// The live price is further from the client's quote than allowed.
    Slippage {
        quoted: Fixed,
        live: Fixed,
        slippage_bps: i64,
    },
    /// A fill that adds risk and would leave the account's equity below `required`: its margin
    /// requirement, from `V64` its initial requirement at its volume tier's margin floor.
    InsufficientMargin {
        equity: Fixed,
        required: Fixed,
    },
    /// From `V60`, a fill that adds risk and would leave the account's equity below its margin
    /// requirement with the weekend margins that apply now: from two hours before each market's weekend
    /// gap starts until it reopens.
    WeekendMargin {
        equity: Fixed,
        required: Fixed,
    },
    InsufficientFunds {
        available: Fixed,
    },
    /// From `V34`, a withdrawal of whole USDC below `minimum`.
    BelowMinimumWithdrawal {
        minimum: Fixed,
    },
    HouseCapacity,
    /// From `V40`, a reversal whose blended spread would exceed the market's close-spread ceiling.
    /// The pure close stays within the ceiling: a refused trader can close reduce-only and reopen.
    CloseSpreadCeiling {
        ceiling_bps: i64,
    },
    /// A limit or stop order from an account that already rests `max`, the parameters' cap, or from
    /// `V79` a position's first level with no slot free.
    TooManyOrders {
        max: usize,
    },
    /// From `V66`, a limit or stop order from an account that already rests `max`, the resting-order
    /// limit of its volume tier `tier`, or from `V79` a position's first level with no slot free.
    TierOrderLimit {
        tier: usize,
        max: usize,
    },
    /// An amount at or below zero, or above `Fixed::MAX_INPUT`.
    InvalidAmount,
    /// A custody reference that was already credited.
    DuplicateReference,
    /// From `V25`, a stake or unstake before the staking config is initialised.
    StakingNotInitialised,
    /// From `V25`, an unstake of more MONKEY than the account has staked.
    InsufficientStake,
    /// A slash mirrored before `V110` activated.
    SlashUnsupported,
    /// From `V92`, a stake or unstake mirrored from a block at or below `through`, the carried staking
    /// frontier (`Staking::carried_through`).
    CarriedFrontier {
        through: u64,
    },
    /// EVM credits under receipt finality require an exact custody receipt.
    CustodyReceiptRequired,
    /// An unsigned request, where the rules in force require a signature.
    MissingSignature,
    /// A signature that is not the account's over this request, or one the rules in force cannot
    /// check.
    InvalidSignature,
    /// A nonce other than the account's next: already used, or ahead of it.
    InvalidNonce {
        expected: u64,
    },
    /// A signed request sequenced after its expiry.
    Expired {
        expires_at: Millis,
    },
    /// A signed request whose expiry lies more than `MAX_EXPIRY_AHEAD_MS` past the sequenced time.
    ExpiryTooFar {
        latest: Millis,
    },
    /// From `V41`, a registration naming a key that cannot be a session key: the account's own, from `V94`
    /// a sub-account's owner's, the recorded operator's, or, for a revocation, a key the account never
    /// registered.
    InvalidSessionKey,
    /// From `V41`, a request signed by a session key the account revoked.
    SessionKeyRevoked,
    /// From `V41`, a request signed by a session key past its registration's expiry.
    SessionKeyExpired {
        expires_at: Millis,
    },
    /// From `V41`, a funds request signed by a live session key: session keys place and cancel
    /// orders only, and can never move collateral.
    SessionKeyScope,
    /// From `V41`, a registration or revocation sequenced before `V41` activated.
    SessionKeyUnsupported,
    /// From `V41`, a registration that would hold more than `max` live session keys, or, with `max`
    /// the introduction budget's capacity, introduce a new address with the account's budget
    /// empty (the lifetime cap before `V42`); a registration prunes the account's expired and
    /// revoked keys first.
    TooManySessionKeys {
        max: usize,
    },
    /// A batch request (cancel-all or close-all) sequenced before `V44` activated.
    BatchUnsupported,
    /// From `V79`, a take profit or stop loss less than `min_distance_bps`, its market's minimum
    /// distance, beyond `reference`, the closing price it triggers on or an entry order's price, on its
    /// own side, or on the other side of it.
    LevelTooClose {
        level: Fixed,
        min_distance_bps: i64,
        reference: Fixed,
    },
    /// A take profit or stop loss named before `V79` activated.
    LevelsUnsupported,
    /// A sub-account request before `V94` activated, or with no sub-account factory recorded.
    SubAccountsUnavailable,
    /// From `V94`, a request a sub-account cannot make: opening a sub-account, or an on-chain withdrawal,
    /// which leaves through its owner's main account.
    SubAccountRefused,
    /// An open request from an account never credited, in protocol version `V94` and later. In protocol version `V126`
    /// and later, it is also any signed request from such an account but a declaration or a session-key request
    /// (`request_limits`).
    NotCredited,
    /// From `V94`, an open request from an owner that already has `max` sub-accounts.
    TooManySubAccounts {
        max: u8,
    },
    /// From `V94`, an open request naming another index than the owner's next, `expected`.
    SubAccountIndex {
        expected: u8,
    },
    /// From `V94`, a transfer to its source, or to an account of another owner.
    TransferTarget,
    /// From `V94`, a transfer of less than `minimum`.
    BelowMinimumTransfer {
        minimum: Fixed,
    },
    /// From `V95`, a senior notes request the notes' rules refuse (`notes`).
    NotesRefused {
        reason: String,
    },
    /// A trailing stop named before `V96` activated.
    TrailsUnsupported,
    /// From `V96`, a trailing stop of `bps`, outside `min_bps`, its market's minimum level distance, to
    /// `max_bps`.
    TrailOutOfRange {
        bps: i64,
        min_bps: i64,
        max_bps: i64,
    },
    /// From `V96`, a trailing stop on a market already holding `max` of them.
    TooManyTrails {
        max: u32,
    },
    /// From `V97`, a guaranteed stop the rules do not offer: before `V97`, in a market whose listing names no
    /// guaranteed-stop spec, with no stop loss, on an order that is not a market order, or
    /// with the market shut or unpriced, set or moved nearer.
    GuaranteedStopUnavailable {
        reason: String,
    },
    /// From `V97`, a guaranteed stop less than `min_distance_bps`, its market's minimum distance at the stress
    /// level it is checked at, beyond `reference`, the closing price it triggers on.
    GuaranteedStopTooClose {
        level: Fixed,
        min_distance_bps: i64,
        reference: Fixed,
    },
    /// From `V102`, a guaranteed stop further than `max_distance_bps`, its market's maximum distance, from
    /// `reference`, the closing price it triggers on.
    GuaranteedStopTooFar {
        level: Fixed,
        max_distance_bps: i64,
        reference: Fixed,
    },
    /// From `V97`, a guaranteed stop, or a fill that grows one, that would take the worst-case shortfall of the
    /// house's guaranteed stops past the cap of its market or the total cap.
    GuaranteedStopCap {
        scope: GuaranteedStopCapScope,
    },
    /// A one-cancels-other pair sequenced before `V99` activated.
    OcoUnsupported,
    /// From `V103`, an order or request a knock-out market does not take: an order that is not a market order, a
    /// buy that names no guaranteed level, a sell that opens, an add at another level, or a change of the level.
    KnockOutUnavailable {
        reason: String,
    },
    /// From `V107`, an order or request a binary market does not take: one that is not a whole number of contracts,
    /// one past the cut-off or while the volatility level is stale, one that crosses zero or passes a cap, or the
    /// quote moved past the client's bound.
    BinaryUnavailable {
        reason: String,
    },
    /// A signed request on its next nonce whose account's request bucket contains no token, in protocol version `V126`
    /// and later (`request_limits`). `per_second` is the bucket's rate. The account's volume tier `tier` sets it when
    /// the tier sets a rate.
    RateLimited {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tier: Option<usize>,
        per_second: u32,
    },
    /// A never-credited account's declaration or session-key request while the setup budget that such accounts share
    /// contains no token, in protocol version `V126` and later (`request_limits`).
    SetupBudget,
    /// A never-credited account's session-key request before it has declared, in protocol version `V126` and later
    /// (`request_limits`).
    NotDeclared,
    /// A payout reissue request naming an approval that the engine does not hold for its account, in protocol version
    /// `V128` and later (`request_limits::reissue`).
    UnknownPayout,
    /// A payout reissue request that replaces an authorization other than the approval's latest, in protocol version
    /// `V128` and later (`request_limits::reissue`). `current` is the latest authorization's expiry, in Unix seconds,
    /// or zero for an approval that was never signed.
    ReissueStale {
        current: u64,
    },
    /// A payout reissue request whose approval's latest authorization has not expired, in protocol version `V128` and
    /// later (`request_limits::reissue`). `expires_at` is that authorization's expiry, in Unix seconds.
    AuthorizationUsable {
        expires_at: u64,
    },
}

/// Which cap a guaranteed stop would have passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum GuaranteedStopCapScope {
    Market,
    Total,
}
