//! The committed custody indexes' leaves, from `V119` (`custody_indexes`), each valued the keccak-256 of its JSON
//! encoding:
//! - kind 58, with no id, the custody state: the coverage's running values, the withdrawal queue's head ticket, the
//!   exit terms' frontier as of the last change, and the activation's build while under way;
//! - kind 59, a live receipt above the finalised frontier (its reference's UTF-8 bytes), valued its vault deposit id
//!   and principal;
//! - kind 60, the live receipts above the frontier at a vault deposit id (`uint64`);
//! - kind 61, an unfinalised receipt (its reference's UTF-8 bytes), valued its reference;
//! - kind 62, a transaction-local deposit's terminal hold (its transaction reference's UTF-8 bytes);
//! - kind 63, a run of missing vault deposit ids (`uint64` start), valued its last id;
//! - kind 64, a missing id's last recorded principal (`uint64`);
//! - kind 65, a transaction's count of legacy credits awaiting their receipts (`bytes32` transaction hash);
//! - kind 66, a queued withdrawal's request seq (`uint64` ticket).
//!
//! The vault's exit reads none of them: the exit terms leaf (24) carries what it needs.

use alloy_primitives::B256;
use serde::Serialize;

use crate::custody_indexes::coverage::CoverageTotals;
use crate::custody_indexes::{BuildCursor, CustodyTouched, TermsFrontier};
use crate::engine::Engine;
use crate::merkle::{json_hash, keccak};

const CUSTODY_STATE: u8 = 58;
const ABOVE_FRONTIER: u8 = 59;
const RECEIPTS_AT_ID: u8 = 60;
const PENDING_RECEIPT: u8 = 61;
const TERMINAL_HOLD: u8 = 62;
const MISSING_RUN: u8 = 63;
const UNHELD_PRINCIPAL: u8 = 64;
const LEGACY_COUNT: u8 = 65;
const WITHDRAWAL_TICKET: u8 = 66;

/// What the custody state leaf hashes.
#[derive(Serialize)]
struct CustodyState<'a> {
    totals: &'a CoverageTotals,
    withdrawal_head: u64,
    terms: &'a TermsFrontier,
    #[serde(skip_serializing_if = "Option::is_none")]
    build: &'a Option<BuildCursor>,
}

impl Engine {
    /// The custody state leaf's value hash, from `V119`.
    pub(super) fn custody_state_hash(&self) -> Option<B256> {
        let custody = self.custody_indexes.as_ref()?;
        Some(json_hash(&CustodyState {
            totals: &custody.coverage.totals,
            withdrawal_head: custody.withdrawal_head,
            terms: &custody.terms,
            build: &custody.build,
        }))
    }

    /// The committed custody indexes' leaves of the keys `touched` names, by key, `None` for one removed.
    pub(super) fn custody_leaves(&self, touched: &CustodyTouched) -> Vec<(B256, Option<B256>)> {
        let Some(custody) = &self.custody_indexes else { return Vec::new() };
        let CustodyTouched { pending, holds, above, by_id, missing, unheld, legacy, tickets } = touched;
        let coverage = &custody.coverage;
        let mut leaves = Vec::new();
        leaves.extend(above.iter().map(|r| (text_key(ABOVE_FRONTIER, r), coverage.above.get(r).map(json_hash))));
        leaves.extend(by_id.iter().map(|id| (number_key(RECEIPTS_AT_ID, *id), coverage.by_id.get(id).map(json_hash))));
        leaves.extend(
            pending.iter().map(|r| (text_key(PENDING_RECEIPT, r), coverage.pending.contains(r).then(|| json_hash(r)))),
        );
        leaves.extend(holds.iter().map(|t| (text_key(TERMINAL_HOLD, t), coverage.holds.get(t).map(json_hash))));
        leaves.extend(
            missing.iter().map(|start| (number_key(MISSING_RUN, *start), coverage.missing.get(start).map(json_hash))),
        );
        leaves.extend(
            unheld.iter().map(|id| (number_key(UNHELD_PRINCIPAL, *id), coverage.unheld.get(id).map(json_hash))),
        );
        leaves.extend(
            legacy
                .iter()
                .map(|transaction| (legacy_count_key(transaction), custody.legacy.get(transaction).map(json_hash))),
        );
        leaves.extend(
            tickets
                .iter()
                .map(|ticket| (number_key(WITHDRAWAL_TICKET, *ticket), custody.tickets.get(ticket).map(json_hash))),
        );
        leaves
    }
}

/// The custody state leaf's key, `keccak256(abi.encodePacked(uint8(58)))`.
pub fn custody_state_key() -> B256 {
    keccak(&[&[CUSTODY_STATE]])
}

/// The key of the leaf a read of the custody index `collection` at `key`, the key's JSON as the read names it, is of:
/// `None` for another collection or a key of another kind.
pub fn custody_index_key(collection: &str, key: &str) -> Option<B256> {
    let text = || serde_json::from_str::<String>(key).ok();
    let number = || serde_json::from_str::<u64>(key).ok();
    Some(match collection {
        "custody_above" => text_key(ABOVE_FRONTIER, &text()?),
        "custody_by_id" => number_key(RECEIPTS_AT_ID, number()?),
        "custody_pending" => text_key(PENDING_RECEIPT, &text()?),
        "custody_holds" => text_key(TERMINAL_HOLD, &text()?),
        "custody_missing" => number_key(MISSING_RUN, number()?),
        "custody_unheld" => number_key(UNHELD_PRINCIPAL, number()?),
        "custody_legacy" => legacy_count_key(&serde_json::from_str::<B256>(key).ok()?),
        "custody_tickets" => number_key(WITHDRAWAL_TICKET, number()?),
        _ => return None,
    })
}

/// The key of a transaction's legacy count leaf.
fn legacy_count_key(transaction: &B256) -> B256 {
    keccak(&[&[LEGACY_COUNT], transaction.as_slice()])
}

/// The key of a reference's or transaction reference's leaf of `kind`.
fn text_key(kind: u8, text: &str) -> B256 {
    keccak(&[&[kind], text.as_bytes()])
}

/// The key of an id's, start's or ticket's leaf of `kind`.
fn number_key(kind: u8, number: u64) -> B256 {
    keccak(&[&[kind], &number.to_be_bytes()])
}
