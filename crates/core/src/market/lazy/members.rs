//! Finds the members of a spec's canonical JSON in one pass, so that a unit reading some of them decodes only those and
//! parses no other member of the spec.
//!
//! The pass (`Index::of`) walks the spec's object from its opening brace. It records where each member's name and value
//! lie, and it skips each value by its brackets and strings alone. It stops at the spec's sources or at the spec's own
//! closing brace, whichever comes first. `MarketSpec` writes its sources last, so every other member lies before the
//! place where the pass stops. A member the pass does not find is one the spec leaves out of its encoding.
//!
//! A witness gives a spec's JSON as the bytes after the market JSON's `{"spec":`, up to a `,"quotes":`. The market's
//! checks cannot tell that `,"quotes":` from the one that opens the quotes (`witness::markets`). There are three cases:
//! - The `,"quotes":` is the one after the spec. The JSON is then the spec's own.
//! - The `,"quotes":` is one inside the quotes. The JSON then continues into the quotes.
//! - The `,"quotes":` is one inside the spec, where a source maps a contract named `quotes`. This case arises in
//!   protocol version `V122` and later. The JSON then stops just after the previous contract's symbol.
//!
//! A spec's JSON contains `,"quotes":` only inside its sources. Only a source's map of contracts holds keys that are
//! not field names, and a string escapes every quotation mark in it. In the first two cases the pass finds the spec's
//! own members. It stops before the quotes, at the sources or at the spec's own closing brace. In the third case the
//! JSON ends with a contract's symbol, not a closing brace, so the pass finds nothing. The caller then decodes the
//! whole spec, which ends the step.
//!
//! A unit's reads may therefore accept a witness that decoding the whole spec would reject. Such a unit gives the honest
//! claim. The market's leaf hash fixes the JSON's bytes, and the witness chooses only where the spec ends. Each member
//! the pass finds is therefore the spec's own. A unit that decodes the whole spec ends the step on such a witness. So a
//! witness gives the honest claim or no claim, and never any other claim (`tests/witness/splits.rs`).
//!
//! The honest claim also needs the market's leaf to come out the same when a unit writes it again:
//! - `MarketLeaf::rest_json` joins the given JSON of an unchanged spec and of unchanged quotes.
//! - That join gives back the bytes the leaf committed, wherever the witness split them.
//! - A unit that writes a spec's restricted members writes them into the JSON at the places the pass found
//!   (`LazySpec::write_restricted`). It changes no byte outside those members. So the join gives back the bytes that
//!   encoding the market with the changed spec gives, wherever the witness split them.
//! - A unit that makes any other change to the spec, or changes or replaces the quotes, decodes the old value first.
//! - On a witness that splits the market's JSON anywhere but right after the spec, the spec and the quotes both fail
//!   to decode. A unit that makes such a change therefore ends the step with no claim.
//!
//! The pass skips values without checking them, so it relies on the JSON being canonical. The bytes a leaf commits are
//! what encoding the spec gave, and a member's value is decoded when a unit reads it.

use std::ops::Range;

use serde::de::DeserializeOwned;

/// The name of the member that `MarketSpec` writes last, which the pass stops at.
pub(super) const SOURCES: &[u8] = b"sources";
/// The text that opens a spec's house cap floor after the member before it.
const FLOOR: &[u8] = b",\"house_cap_floor\":";

/// The members of a spec's JSON before its sources: each member's name and value, as places in the JSON, in the order
/// the JSON writes them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Index {
    members: Vec<(Range<usize>, Range<usize>)>,
}

impl Index {
    /// Finds the members of the spec JSON `json`, up to its sources or its closing brace. Returns `None` in these cases:
    /// - `json` does not open and end with a brace;
    /// - a member's name is not a string followed by a colon;
    /// - a member's value is not one the pass can skip, or runs past the end of `json`;
    /// - a value is followed by anything but a comma or a closing brace.
    pub(super) fn of(json: &[u8]) -> Option<Index> {
        if json.first() != Some(&b'{') || json.last() != Some(&b'}') {
            return None;
        }
        let mut members = Vec::new();
        if json.get(1) == Some(&b'}') {
            return Some(Index { members });
        }
        let mut at = 1;
        loop {
            let name = string(json, at)?;
            at = name.end + 1;
            if json.get(at) != Some(&b':') {
                return None;
            }
            at += 1;
            if json[name.clone()] == *SOURCES {
                return Some(Index { members });
            }
            let end = value(json, at)?;
            members.push((name, at..end));
            at = end;
            match json.get(at)? {
                b',' => at += 1,
                b'}' => return Some(Index { members }),
                _ => return None,
            }
        }
    }

    /// Returns where the value of the member `name` lies in `json`, the JSON the index was found in, or `None` when the
    /// spec leaves the member out.
    pub(super) fn get(&self, json: &[u8], name: &str) -> Option<Range<usize>> {
        self.member(json, name).map(|(_, value)| value)
    }

    /// Returns where the member `name` lies in `json`, the JSON the index was found in: the characters of its name, then
    /// its value. Returns `None` when the spec leaves the member out.
    fn member(&self, json: &[u8], name: &str) -> Option<(Range<usize>, Range<usize>)> {
        self.members.iter().find(|(key, _)| json[key.clone()] == *name.as_bytes()).cloned()
    }

    /// Returns the member `name` decoded from `json`, the JSON the index was found in. Returns `Some(None)` when the
    /// spec leaves the member out, and `None` when its value does not decode as a `T`.
    pub(super) fn decode<T: DeserializeOwned>(&self, json: &[u8], name: &str) -> Option<Option<T>> {
        match self.get(json, name) {
            None => Some(None),
            Some(value) => serde_json::from_slice(&json[value]).ok().map(Some),
        }
    }

    /// Returns the member `name` decoded from `json`, the JSON the index was found in. Returns `None` when the spec
    /// leaves the member out. Also returns `None` when the member's value does not decode as a `T`.
    pub(super) fn required<T: DeserializeOwned>(&self, json: &[u8], name: &str) -> Option<T> {
        self.decode(json, name).flatten()
    }
}

/// Returns the spec JSON `json` with its restricted members replaced by the JSON given. `index` holds where the members
/// of `json` lie. `tiers` is the margin bands' JSON and `cap` the house cap's. `floor` is the house cap floor's JSON,
/// or `None` for a floor of zero, which a spec does not write.
///
/// For JSON that ends at the spec's closing brace, the result is the JSON that encoding the changed spec gives. JSON
/// that runs on into the market's quotes keeps those bytes after the spec's. Every byte outside the three members is as
/// the JSON held it. `MarketSpec` writes the floor right after `min_order_notional`, which it always writes.
///
/// Returns `None` when the index does not hold the margin bands, the house cap and `min_order_notional`.
pub(super) fn with_restricted(
    json: &[u8],
    index: &Index,
    tiers: &[u8],
    cap: &[u8],
    floor: Option<&[u8]>,
) -> Option<Vec<u8>> {
    let mut edits: Vec<(Range<usize>, Vec<u8>)> =
        vec![(index.get(json, "margin_tiers")?, tiers.to_vec()), (index.get(json, "house_cap_bps")?, cap.to_vec())];
    let notional = index.get(json, "min_order_notional")?;
    match (index.member(json, "house_cap_floor"), floor) {
        (Some((_, value)), Some(floor)) => edits.push((value, floor.to_vec())),
        // The member opens with the comma and the quotation mark before its name.
        (Some((name, value)), None) => edits.push((name.start.checked_sub(2)?..value.end, Vec::new())),
        (None, Some(floor)) => edits.push((notional.end..notional.end, [FLOOR, floor].concat())),
        (None, None) => {}
    }
    let mut out = Vec::with_capacity(json.len() + tiers.len() + FLOOR.len() + floor.map_or(0, <[u8]>::len));
    let mut copied = 0;
    for (range, bytes) in edits {
        // The index finds the members in the JSON's order, and `MarketSpec` writes these in the order of the edits.
        if range.start < copied {
            return None;
        }
        out.extend_from_slice(&json[copied..range.start]);
        out.extend_from_slice(&bytes);
        copied = range.end;
    }
    out.extend_from_slice(&json[copied..]);
    Some(out)
}

/// Returns where the characters of the string that opens at `at` lie, between its quotation marks.
fn string(json: &[u8], at: usize) -> Option<Range<usize>> {
    if json.get(at) != Some(&b'"') {
        return None;
    }
    Some(at + 1..string_end(json, at + 1)?)
}

/// Returns the place of the closing quotation mark of the string whose characters start at `from`.
fn string_end(json: &[u8], from: usize) -> Option<usize> {
    let mut next = from;
    while let Some(byte) = json.get(next) {
        match byte {
            b'"' => return Some(next),
            // An escape takes the byte after the backslash with it, so an escaped quotation mark ends no string.
            b'\\' => next += 2,
            _ => next += 1,
        }
    }
    None
}

/// Returns where the value that starts at `at` ends. A string ends after its closing quotation mark. An object or an
/// array ends after its closing brace or bracket. A number, `true`, `false` or `null` ends at the comma, closing brace
/// or closing bracket after it.
///
/// Returns `None` when `at` is past the end of `json`, or when a string, an object or an array runs past its end.
/// Also returns `None` for a number or literal that is empty, that runs to the end of `json`, or that is followed by a
/// quotation mark or an opening brace or bracket.
fn value(json: &[u8], at: usize) -> Option<usize> {
    match *json.get(at)? {
        b'"' => Some(string_end(json, at + 1)? + 1),
        b'{' | b'[' => {
            let (mut depth, mut next) = (0usize, at);
            while let Some(byte) = json.get(next) {
                match byte {
                    b'"' => next = string_end(json, next + 1)?,
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(next + 1);
                        }
                    }
                    _ => {}
                }
                next += 1;
            }
            None
        }
        _ => {
            let length = json[at..].iter().position(|byte| matches!(byte, b',' | b'}' | b']' | b'"' | b'{' | b'['))?;
            (length > 0 && matches!(json[at + length], b',' | b'}' | b']')).then_some(at + length)
        }
    }
}

#[cfg(test)]
mod tests;
