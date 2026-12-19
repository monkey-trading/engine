//! The book's encoding, assembled as text: an account's key and one `"key":value` entry at a time.

use engine_core::Fixed;
use engine_core::types::AccountId;
use serde_json::{Value, json};

use crate::common::f;
use crate::common::launch_book::mix::Mix;

/// What each holder of a book with `Mix::note_holders` holds of the senior notes, in whole USD.
pub const NOTE_CLAIM_USD: i64 = 1_000;

/// The price of `mark` plus `micro` millionths.
pub(super) fn price(mark: i64, micro: i64) -> Fixed {
    f(&format!("{}.{:06}", mark + micro.div_euclid(1_000_000), micro.rem_euclid(1_000_000)))
}

/// The address of the `index`th account under `prefix`.
pub(super) fn address(prefix: u8, index: u64) -> AccountId {
    let mut bytes = [prefix; 20];
    bytes[12..].copy_from_slice(&index.to_be_bytes());
    AccountId(bytes)
}

/// An account's key in the encoding's maps.
pub(super) fn key_of(account: AccountId) -> String {
    serde_json::to_string(&account).expect("an address encodes")
}

/// Appends `"key":value` to a JSON object under construction.
pub(super) fn entry(out: &mut String, key: &str, value: &str) {
    if out.len() > 1 {
        out.push(',');
    }
    out.push_str(key);
    out.push(':');
    out.push_str(value);
}

/// With `Mix::note_holders`, appends a holding of `NOTE_CLAIM_USD` accrued to the book's clock under `key`.
pub(super) fn note_holding(out: &mut String, mix: &Mix, key: &str) {
    if mix.note_holders {
        entry(out, key, &json!({ "claim": Fixed::from_int(NOTE_CLAIM_USD), "accrued_to": mix.at }).to_string());
    }
}

/// With `Mix::note_holders`, the notes' state with `fillers` holders' claims (`holdings`, a JSON object, in place of
/// a placeholder in `placeholders`) summed into their total, and a coupon of 5% a year with a 20% boost at every tier
/// past the first, which the genesis leaves unset.
pub(super) fn notes_state(
    state: &mut Value,
    placeholders: &mut Vec<(String, String)>,
    mix: &Mix,
    holdings: String,
    fillers: usize,
) {
    if !mix.note_holders {
        return;
    }
    state["notes"]["claims"] = json!(Fixed::from_int(NOTE_CLAIM_USD * fillers as i64));
    state["notes"]["holdings"] = json!("@note_holdings@");
    state["notes"]["terms"]["coupon_bps"] = json!(500);
    state["notes"]["terms"]["tier_boosts_bps"] = json!([0, 2_000]);
    placeholders.push(("\"@note_holdings@\"".to_owned(), holdings));
}
