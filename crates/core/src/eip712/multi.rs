//! The multi-leg order's signed types and digest (`Command::AccessMultiOrder`, from `V101`).

use alloy_primitives::Address;
use alloy_sol_types::{Eip712Domain, SolStruct};

use crate::command::{MultiLeg, MultiOrderRequest};
use crate::eip712::{B256, side_name};
use crate::types::Millis;

/// The structs clients sign, named apart from the engine's own types.
mod typed {
    use alloy_sol_types::sol;

    sol! {
        /// One leg of `Command::AccessMultiOrder`: the market, the side's JSON name, the quantity and the
        /// price the client saw.
        struct MultiLeg {
            uint32 market;
            string side;
            int128 qty;
            int128 quoted;
        }

        /// `Command::AccessMultiOrder`, from `V101`. The legs are signed in order; `hasMaxSlippage` is false
        /// when the legs take each market's own bound.
        struct MultiOrderRequest {
            address account;
            uint64 nonce;
            int64 expiresAt;
            MultiLeg[] legs;
            bool reduceOnly;
            bool hasMaxSlippage;
            int64 maxSlippageBps;
        }
    }
}

/// The digest a client signs for the multi-leg order `req` with `nonce`, until `expires_at`.
pub fn multi_order_hash(domain: &Eip712Domain, req: &MultiOrderRequest, nonce: u64, expires_at: Millis) -> B256 {
    // Every field is named, so a field added to `MultiOrderRequest` fails to compile until it is signed.
    let MultiOrderRequest { account, legs, reduce_only, max_slippage_bps, auth: _ } = req;
    typed::MultiOrderRequest {
        account: Address::from(account.0),
        nonce,
        expiresAt: expires_at,
        legs: legs
            .iter()
            .map(|MultiLeg { market, side, qty, quoted }| typed::MultiLeg {
                market: *market,
                side: side_name(*side).into(),
                qty: qty.raw(),
                quoted: quoted.raw(),
            })
            .collect(),
        reduceOnly: *reduce_only,
        hasMaxSlippage: max_slippage_bps.is_some(),
        maxSlippageBps: max_slippage_bps.unwrap_or(0),
    }
    .eip712_signing_hash(domain)
}
