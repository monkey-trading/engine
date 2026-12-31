//! Reads the members of a spec that the units reading every market need. Each function here parses only part of the
//! spec's canonical JSON and does not decode the rest of the spec.
//!
//! The anchor is the spec's own `min_order_notional` member. `LAST` lists, in order, the members that `MarketSpec`
//! writes from the anchor onwards. The members are found in one of three places:
//! - The schedule, the price rules, the margin bands, the house cap's share, the spread bands and the financing terms
//!   are read forward from the start of the JSON (`first`).
//! - The house cap's floor, the contracts, the knock-out link, the guaranteed-stop terms, the option series and the
//!   derived mark are read forward from the anchor (`last`).
//! - The binary is found at the last `,"binary":` after the anchor (`binary_member`). The binary's underlying is read
//!   from the start of the binary.
//!
//! A witness gives a spec's JSON as the bytes after the market JSON's `{"spec":`, up to a `,"quotes":`. The market's
//! checks cannot tell that `,"quotes":` from the one that opens the quotes (`witness::markets`). There are three cases:
//! - The `,"quotes":` is the one after the spec. The JSON is then the spec's own.
//! - The `,"quotes":` is one inside the quotes. The JSON then continues into the quotes.
//! - The `,"quotes":` is one inside the spec, where a source maps a contract named `quotes`. This case arises in
//!   protocol version `V122` and later. The JSON then stops just after the previous contract's symbol.
//!
//! Only the spec's own JSON both ends with a closing brace and contains no `,"quotes":`. No member before the anchor
//! contains a key that is not a field's name. A string escapes every quotation mark in it, so no string contains the
//! anchor's text. The first `,"min_order_notional":` is therefore the spec's own member.
//!
//! A member is read forward, from the start of the JSON (`first`) or from the anchor (`last`). Such a read needs JSON
//! that ends with a closing brace and contains the anchor (`anchor`). Each member read forward is written before the
//! sources. The read stops at the member it seeks, at the key of a member written after it, or at the spec's own
//! closing brace when the spec has no sources.
//!
//! A spec's JSON contains `,"quotes":` only inside its sources. A witness's split therefore falls inside the sources or
//! after the spec. JSON split inside the sources ends with a contract's symbol, not a closing brace, so no forward read
//! accepts it. When the JSON is the spec's own, or runs on into the quotes, each place a forward read stops comes
//! before the split. The read then gives the spec's own member.
//!
//! The search for the anchor stops at the anchor, and a forward read stops before the sources. Neither parses the
//! sources, which take most of a spec's JSON at its caps.
//!
//! The binary is found from the end of the JSON (`binary_member`). It is read only from JSON that ends with a closing
//! brace, contains the anchor and contains no `,"quotes":` (`alone`). Only the spec alone passes all three checks. The
//! last check reads the whole JSON.
//!
//! Each function parses only the members of the spec's own object. It returns the member that decoding the whole spec
//! returns, or nothing. When it returns nothing, or the JSON fails the check its read needs, the caller decodes the
//! whole spec. Decoding the whole spec rejects JSON that is not a spec.
//!
//! A unit's reads may accept a witness that decoding the whole spec would reject. Such a unit gives the honest claim.
//! The market's leaf hash fixes the JSON's bytes, and the witness chooses only where the spec ends. Each member read
//! forward is therefore the spec's own. A unit that decodes the whole spec, or reads the binary, ends the step on such
//! a witness. So a witness gives the honest claim or no claim, and never any other claim (`tests/witness/splits.rs`).
//!
//! The honest claim also needs the market's leaf to come out the same when a unit writes it again:
//! - `MarketLeaf::rest_json` joins the given JSON of an unchanged spec and of unchanged quotes.
//! - That join gives back the bytes the leaf committed, wherever the witness split them.
//! - A unit that changes or replaces the spec or the quotes decodes the old value first.
//! - On a witness that splits the market's JSON anywhere but right after the spec, the spec and the quotes both fail
//!   to decode. A unit that changes either one therefore ends the step with no claim.
//!
//! For example, a relisting reads the old listing's binary (`admin/listing.rs`), and a futures roll reads the old
//! quotes' index (`futures.rs`).
//!
//! The spec's JSON is its canonical encoding, so its members follow the field order of `MarketSpec`. The function
//! `last` therefore stops at the first member that `LAST` places after the one it seeks. It parses nothing after that
//! member.

use std::fmt;
use std::marker::PhantomData;

use serde::de::{DeserializeOwned, DeserializeSeed, Deserializer, Error, IgnoredAny, MapAccess, Visitor};

/// The text that opens `min_order_notional`, the first member in `LAST`. Every spec's JSON contains this text. No
/// member before `min_order_notional` contains this text.
const ANCHOR: &[u8] = b",\"min_order_notional\":";
/// The text that opens the quotes, which the market's JSON writes after the spec. A spec's JSON contains this text only
/// where a source maps a contract named `quotes`.
const QUOTES: &[u8] = b",\"quotes\":";
/// The text that opens a spec's binary. The binary is the last member of a binary's spec, because a binary's spec lists
/// no sources.
pub(super) const BINARY_MEMBER: &[u8] = b",\"binary\":";

/// How many bytes from the anchor `last` copies first. The 4,096 bytes hold the members from the anchor to the sources
/// in a spec with a few futures contracts, so most reads copy once.
const FIRST_COPY: usize = 4_096;

/// The members that `MarketSpec` writes from `min_order_notional` onwards, in the order it writes them.
pub(super) const LAST: [&str; 11] = [
    "min_order_notional",
    "house_cap_floor",
    "contracts",
    "markout_floor_bps",
    "weekend_margin_bps",
    "min_level_distance_bps",
    "guaranteed_stop",
    "knock_out",
    "option",
    "binary",
    "sources",
];

/// Says what `last` found when it looked for one of a spec's last members.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Read<T> {
    /// The member's value.
    Found(T),
    /// The spec does not contain the member. The value is `None` when the spec ends first. Otherwise the value is the
    /// name of the first member found that `MarketSpec` writes after the one sought.
    Absent(Option<&'static str>),
    /// The JSON contains a member that is not a spec's, or a value that is not a `T`. The caller then decodes the whole
    /// spec.
    Unread,
}

/// Returns the position of the anchor, the first `ANCHOR`, in the spec JSON `json`, if `json` ends with a closing brace
/// and contains it. The search stops at the anchor, so it reads only the members written before it.
pub(super) fn anchor(json: &[u8]) -> Option<usize> {
    if json.last() != Some(&b'}') {
        return None;
    }
    commas(json).find(|at| json[*at..].starts_with(ANCHOR))
}

/// Returns whether the spec JSON `json` contains no `QUOTES`. JSON that also has an anchor (`anchor`) is the spec
/// alone. The check reads every comma of the JSON.
pub(super) fn alone(json: &[u8]) -> bool {
    !commas(json).any(|at| json[at..].starts_with(QUOTES))
}

/// Returns the last position of `pattern` in `json`. The pattern starts with a comma, so only the commas are checked.
pub(super) fn rfind(json: &[u8], pattern: &[u8]) -> Option<usize> {
    commas(json).rev().find(|at| json[*at..].starts_with(pattern))
}

/// Returns the position of each comma in `json`.
fn commas(json: &[u8]) -> impl DoubleEndedIterator<Item = usize> + '_ {
    json.iter().enumerate().filter(|(_, byte)| **byte == b',').map(|(at, _)| at)
}

/// Returns the member `name`, decoded from the start of the spec JSON `json`. The members before it are skipped.
/// Returns `None` when the JSON stops being an object before it contains the member.
pub(super) fn first<T: DeserializeOwned>(json: &[u8], name: &str) -> Option<T> {
    let mut found = None;
    let mut deserializer = serde_json::Deserializer::from_slice(json);
    // The visitor stops at the member by returning an error. `first` ignores that error, because the member is already
    // stored in `found`.
    let _ = deserializer.deserialize_map(Member { name, found: &mut found, kind: PhantomData });
    found
}

/// Reads the member `name`, one of `LAST`, from the anchor at `anchor` in the spec JSON `json`.
///
/// The parser needs an opening brace in place of the anchor's comma, so the read copies the members from the anchor.
/// It copies `FIRST_COPY` bytes first, or the rest of the JSON when that is shorter. Each time the read runs past the
/// copy's end, it copies twice as many bytes. The last copy is therefore at most `FIRST_COPY` bytes or twice what the
/// read parses, whichever is larger. The read never parses the sources, but its copy may hold part of them.
pub(super) fn last<T: DeserializeOwned>(json: &[u8], anchor: usize, name: &'static str) -> Read<T> {
    copying(json, anchor, name).0
}

/// Does what `last` does, and also returns how many bytes its last copy holds.
fn copying<T: DeserializeOwned>(json: &[u8], anchor: usize, name: &'static str) -> (Read<T>, usize) {
    let Some(rank) = LAST.iter().position(|member| *member == name) else { return (Read::Unread, 0) };
    let members = &json[anchor..];
    let mut copied = FIRST_COPY.min(members.len());
    loop {
        let mut copy = members[..copied].to_vec();
        copy[0] = b'{';
        let mut read = Read::Unread;
        let mut deserializer = serde_json::Deserializer::from_slice(&copy);
        let ended = deserializer.deserialize_map(Ranked { rank, read: &mut read, kind: PhantomData });
        let past_the_copy = matches!(&ended, Err(error) if error.is_eof()) && copied < members.len();
        if !past_the_copy {
            return (read, copied);
        }
        copied = (copied * 2).min(members.len());
    }
}

/// Returns the JSON of the binary in the spec JSON `json`, or `None` when the spec contains no binary. The JSON must be
/// the spec alone, with its anchor at `anchor`. A binary's spec ends with its binary, so the search starts from the end
/// of the JSON. A spec that is not a binary's may map a contract named `binary`. The returned JSON then starts with
/// that contract's symbol. That JSON does not decode as a binary, so the caller decodes the whole spec.
pub(super) fn binary_member(json: &[u8], anchor: usize) -> Option<&[u8]> {
    let at = anchor + rfind(&json[anchor..], BINARY_MEMBER)?;
    json.get(at + BINARY_MEMBER.len()..json.len().checked_sub(1)?)
}

/// Reads the member `name` from an object and skips the members before it.
struct Member<'a, T> {
    name: &'a str,
    found: &'a mut Option<T>,
    kind: PhantomData<T>,
}

impl<'de, T: DeserializeOwned> Visitor<'de> for Member<'_, T> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a spec holding {}", self.name)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(named) = map.next_key_seed(KeyIs(self.name))? {
            if named {
                *self.found = Some(map.next_value::<T>()?);
                // Parsing stops here, because the bytes after the member do not change it.
                return Err(A::Error::custom("the member is read"));
            }
            map.next_value::<IgnoredAny>()?;
        }
        Ok(())
    }
}

/// Reads the member at position `rank` in `LAST` from the spec's last members. It stops at any member that is written
/// after that one.
struct Ranked<'a, T> {
    rank: usize,
    read: &'a mut Read<T>,
    kind: PhantomData<T>,
}

impl<'de, T: DeserializeOwned> Visitor<'de> for Ranked<'_, T> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a spec's last members holding {}", LAST[self.rank])
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(rank) = map.next_key_seed(Rank)? {
            match rank {
                Some(rank) if rank == self.rank => {
                    // A value that does not parse leaves the read as nothing, and its error says whether the JSON
                    // ended first.
                    let value = map.next_value::<T>()?;
                    // A number cut at the copy's end still parses, as a shorter number. The next key, or the object's
                    // end, shows that the value ended inside the copy.
                    map.next_key_seed(Rank)?;
                    *self.read = Read::Found(value);
                    return Err(A::Error::custom("the member is read"));
                }
                Some(rank) if rank > self.rank => {
                    *self.read = Read::Absent(Some(LAST[rank]));
                    return Err(A::Error::custom("a later member is reached"));
                }
                Some(_) => drop(map.next_value::<IgnoredAny>()?),
                None => return Err(A::Error::custom("no member of a spec")),
            }
        }
        *self.read = Read::Absent(None);
        Ok(())
    }
}

/// Reads whether a key equals `.0`, without storing the key.
struct KeyIs<'a>(&'a str);

impl<'de> DeserializeSeed<'de> for KeyIs<'_> {
    type Value = bool;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<bool, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for KeyIs<'_> {
    type Value = bool;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a member's name")
    }

    fn visit_str<E: Error>(self, key: &str) -> Result<bool, E> {
        Ok(key == self.0)
    }
}

/// Reads a key's position in `LAST` without storing the key. A key that is not in `LAST` has no position.
struct Rank;

impl<'de> DeserializeSeed<'de> for Rank {
    type Value = Option<usize>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Option<usize>, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for Rank {
    type Value = Option<usize>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a member's name")
    }

    fn visit_str<E: Error>(self, key: &str) -> Result<Option<usize>, E> {
        Ok(LAST.iter().position(|member| *member == key))
    }
}

#[cfg(test)]
mod tests;
