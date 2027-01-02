//! The structs clients sign, named apart from the engine's own types.

use alloy_sol_types::sol;

sol! {
    /// `Command::PlaceOrder`. `price` is a market order's quoted price, or a limit or stop
    /// order's trigger price. `hasMaxSlippage` is false when the order takes the market's bound.
    struct OrderRequest {
        address account;
        uint64 nonce;
        int64 expiresAt;
        uint64 clientId;
        uint32 market;
        string side;
        int128 qty;
        string kind;
        int128 price;
        bool hasMaxSlippage;
        int64 maxSlippageBps;
        bool reduceOnly;
    }

    /// `Command::PlaceOrder` naming a take profit or a stop loss, from `V79`: `OrderRequest`'s
    /// fields, then each level with whether it is named. An order naming neither signs
    /// `OrderRequest`.
    struct OrderWithLevels {
        address account;
        uint64 nonce;
        int64 expiresAt;
        uint64 clientId;
        uint32 market;
        string side;
        int128 qty;
        string kind;
        int128 price;
        bool hasMaxSlippage;
        int64 maxSlippageBps;
        bool reduceOnly;
        bool hasTakeProfit;
        int128 takeProfit;
        bool hasStopLoss;
        int128 stopLoss;
    }

    /// `Command::PlaceOrder` naming a trailing stop, from `V96`: `OrderWithLevels`' fields, then the trail's
    /// bps. An order naming no trail signs `OrderRequest` or `OrderWithLevels`.
    struct OrderWithTrail {
        address account;
        uint64 nonce;
        int64 expiresAt;
        uint64 clientId;
        uint32 market;
        string side;
        int128 qty;
        string kind;
        int128 price;
        bool hasMaxSlippage;
        int64 maxSlippageBps;
        bool reduceOnly;
        bool hasTakeProfit;
        int128 takeProfit;
        bool hasStopLoss;
        int128 stopLoss;
        int64 trailBps;
    }

    /// `Command::AccessSetPositionLevels` naming a trailing stop, from `V96`: `SetPositionLevels`' fields,
    /// then the trail's bps.
    struct SetPositionTrail {
        address account;
        uint64 nonce;
        int64 expiresAt;
        uint32 market;
        bool hasTakeProfit;
        int128 takeProfit;
        bool hasStopLoss;
        int128 stopLoss;
        int64 trailBps;
    }

    /// `Command::PlaceOrder` flagging its stop loss guaranteed, from `V97`: `OrderWithLevels`' fields.
    /// An order that does not flag one signs the earlier struct.
    struct OrderWithGuaranteedStop {
        address account;
        uint64 nonce;
        int64 expiresAt;
        uint64 clientId;
        uint32 market;
        string side;
        int128 qty;
        string kind;
        int128 price;
        bool hasMaxSlippage;
        int64 maxSlippageBps;
        bool reduceOnly;
        bool hasTakeProfit;
        int128 takeProfit;
        bool hasStopLoss;
        int128 stopLoss;
        bool guaranteedStop;
    }

    /// `Command::AccessSetPositionLevels` flagging its stop loss guaranteed, from `V97`:
    /// `SetPositionLevels`' fields. A request that does not flag one signs the earlier struct.
    struct SetPositionLevelsGuaranteed {
        address account;
        uint64 nonce;
        int64 expiresAt;
        uint32 market;
        bool hasTakeProfit;
        int128 takeProfit;
        bool hasStopLoss;
        int128 stopLoss;
        bool guaranteedStop;
    }

    /// `Command::AccessSetPositionLevels`, from `V79`: the levels the position in `market` takes,
    /// each with whether it is named; a level not named is removed.
    struct SetPositionLevels {
        address account;
        uint64 nonce;
        int64 expiresAt;
        uint32 market;
        bool hasTakeProfit;
        int128 takeProfit;
        bool hasStopLoss;
        int128 stopLoss;
    }

    /// One leg of `Command::AccessPlaceOco`, from `V99`: the order it rests as. `price` is the limit or stop
    /// price.
    struct OcoLeg {
        uint64 clientId;
        uint32 market;
        string side;
        int128 qty;
        string kind;
        int128 price;
        bool reduceOnly;
    }

    /// `Command::AccessPlaceOco`, from `V99`. The legs are signed in the order they rest in.
    struct OcoRequest {
        address account;
        uint64 nonce;
        int64 expiresAt;
        OcoLeg[2] legs;
    }

    /// `Command::CancelOrder`.
    struct CancelRequest {
        address account;
        uint64 nonce;
        int64 expiresAt;
        uint64 orderId;
    }

    /// `Command::CancelAll`.
    struct CancelAllRequest {
        address account;
        uint64 nonce;
        int64 expiresAt;
    }

    /// One entry of `Command::AccessCloseAll`: the market and the price the client saw.
    struct CloseEntry {
        uint32 market;
        int128 quoted;
    }

    /// `Command::AccessCloseAll`. The list is signed in order; `hasMaxSlippage` is false when the
    /// closes take each market's own bound.
    struct CloseAllRequest {
        address account;
        uint64 nonce;
        int64 expiresAt;
        CloseEntry[] closes;
        bool hasMaxSlippage;
        int64 maxSlippageBps;
    }

    /// `Command::Withdraw`.
    struct WithdrawalRequest {
        address account;
        uint64 nonce;
        int64 expiresAt;
        int128 amount;
    }

    /// `Command::SignedAdmin`. `command` is the admin command's JSON as the engine encodes it,
    /// so a wallet shows the operator exactly what it signs.
    struct AdminRequest {
        uint64 nonce;
        int64 expiresAt;
        string command;
    }

    /// `Command::RegisterSessionKey`. `sessionExpiresAt` caps how long the key may trade;
    /// `expiresAt` bounds this request as any signed request's does.
    struct RegisterSessionKey {
        address account;
        uint64 nonce;
        int64 expiresAt;
        address sessionKey;
        int64 sessionExpiresAt;
    }

    /// `Command::RevokeSessionKey`.
    struct RevokeSessionKey {
        address account;
        uint64 nonce;
        int64 expiresAt;
        address sessionKey;
    }

    /// The statement names only the eligibility class the client declares.
    struct EligibilityRequest {
        address account;
        uint64 nonce;
        int64 expiresAt;
        string statement;
    }

    /// The configured screening authority signs its canonical public decision.
    struct AccessScreening {
        string decision;
    }

    /// `Command::AccessSubscribeNotes`, from `V95`: `amount` of cash to move into the senior notes.
    struct SubscribeNotes {
        address account;
        uint64 nonce;
        int64 expiresAt;
        int128 amount;
    }

    /// `Command::AccessRedeemNotes`, from `V95`: `amount` of the claim to redeem, or with `whole` all of it.
    struct RedeemNotes {
        address account;
        uint64 nonce;
        int64 expiresAt;
        int128 amount;
        bool whole;
    }

    /// A payout reissue request (`request_limits::reissue`): the approval's payout nonce, and the expiry, in Unix
    /// seconds, of the authorization that the request replaces, or zero for an approval that was never signed.
    struct ReissueRequest {
        address account;
        uint64 payoutNonce;
        uint64 replacesExpiresAt;
    }
}
