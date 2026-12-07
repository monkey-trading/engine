//! `GET /v1/accounts/{address}/binary-payouts/{seq}`: from `V107`, an account's payout at each binary strike the
//! command at `seq` paid holders of, with the path from its leaf to the root that command's `binary_settled` for the
//! strike logs, so a client checks the `binary_payout` rows its history lists against the public log without the
//! other holders' rows. The node answers from the derived rows as the financing read does (`financing::derived_view`).

use axum::Json;
use axum::extract::{Path, State};
use engine_core::binary::BinaryPayoutProof;
use engine_core::eip712::B256;
use engine_core::types::{AccountId, MarketId};
use serde::Serialize;
use tracing::Span;
use tracing::field::display;

use crate::api::financing::derived_view;
use crate::api::{ApiError, ApiResult, ApiState};
use crate::history::derived::Derived;
use crate::log::Offset;

/// An account's payouts at the strikes one command paid holders of.
#[derive(Debug, Serialize)]
pub struct BinaryPayoutsView {
    pub seq: u64,
    pub settlements: Vec<SettlementView>,
}

/// One strike's root, as its `binary_settled` logs it, and the account's place under it.
#[derive(Debug, Serialize)]
pub struct SettlementView {
    /// Where the strike's `binary_settled` sits in the log, `<seq>:<index>`.
    pub event: Offset,
    pub market: MarketId,
    pub root: B256,
    /// The account's payout at the strike and its path to `root`; none when it held no contract of the strike.
    pub proof: Option<BinaryPayoutProof>,
}

/// `address`'s payout at each strike the command at `seq` paid holders of, with its proofs.
/// Error cases:
/// - the address is malformed
/// - the command is not durable, paid no holder, or its rows are neither kept nor stored as the log holds them
pub async fn binary_payouts(
    State(s): State<ApiState>,
    Path((address, seq)): Path<(String, u64)>,
) -> ApiResult<BinaryPayoutsView> {
    let account: AccountId = address.parse().map_err(|e| ApiError::BadRequest(format!("{e}")))?;
    Span::current().record("id", display(account));
    let view = derived_view(&s, seq, move |derived| {
        derived.settlements.iter().any(|settlement| settlement.holders > 0).then(|| view(seq, derived, account))
    })
    .await?;
    Ok(Json(view.ok_or(ApiError::NotFound)?))
}

/// `account`'s payout at each strike of `derived`, the command at `seq`'s rows.
fn view(seq: u64, derived: &Derived, account: AccountId) -> BinaryPayoutsView {
    let settlements = derived
        .settlements
        .iter()
        .zip(derived.payout_trees())
        .map(|(settlement, tree)| SettlementView {
            event: Offset { seq, index: settlement.index },
            market: settlement.market,
            root: settlement.root,
            proof: tree.proof(derived.payouts_of(settlement), account),
        })
        .collect();
    BinaryPayoutsView { seq, settlements }
}

#[cfg(test)]
mod tests;
