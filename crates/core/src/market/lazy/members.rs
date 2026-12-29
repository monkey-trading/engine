//! Reads the members of a spec that the units reading every market need, from the spec's canonical JSON, without
//! decoding the rest. The schedule, price rules and financing terms are read forward from the JSON's start. The futures
//! contracts, knock-out link and option series, and whether the spec names an option series or a binary, are read
//! forward from the spec's own `min_order_notional`. The binary's underlying is read from the binary, which is the last
//! member of a binary's spec.
//!
//! A witness gives a spec's JSON as a prefix of the market's JSON, and the prefix ends at a `,"quotes":` that the
//! market's checks cannot tell from the one that opens the quotes (`witness::markets`). That `,"quotes":` may be the one
//! after the spec, so the JSON is the spec's own. It may be one inside the quotes, so the JSON runs on into them. In
//! protocol version `V122` and later, it may also be one inside the spec, where a source maps a contract named
//! `quotes`, so the JSON is cut short just after the previous contract's symbol.
//!
//! Only the spec's own JSON both ends with a closing brace and holds no `,"quotes":`. Its first
//! `,"min_order_notional":` is its own member, the anchor, because no member before it holds a key that is not a field's
//! name, and a string escapes every quotation mark it holds. So a member is read only from JSON that ends with a closing
//! brace and holds the anchor and no `,"quotes":` (`alone`). Each read walks the members of the spec's own object. It
//! gives the member that the whole decode gives, or nothing. Where it gives nothing, or the JSON is not the spec's
//! alone, the reader decodes the whole spec, which rejects JSON that is not a spec. So a member read accepts and rejects
//! each witness as the whole decode does.
//!
//! The spec's JSON is its canonical encoding, whose members follow `MarketSpec`'s order. So a read from the anchor stops
//! at the first member written after the one it seeks (`LAST`), and passes over nothing that follows.
use std::fmt;
use std::marker::PhantomData;

use serde::de::{DeserializeOwned, DeserializeSeed, Deserializer, Error, IgnoredAny, MapAccess, Visitor};

/// Opens the member that every spec's JSON writes before its last members. No member before it holds this text.
const ANCHOR: &[u8] = b",\"min_order_notional\":";
/// Opens the quotes that the market's JSON writes after the spec. A spec's JSON holds this text only where a source maps
/// a contract named `quotes`.
const QUOTES: &[u8] = b",\"quotes\":";
/// Opens a spec's binary, the last member of a binary's spec, which names no sources.
pub(super) const BINARY_MEMBER: &[u8] = b",\"binary\":";

/// The members `MarketSpec` writes from `min_order_notional` on, in its order.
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

/// Says what a read of one of a spec's last members found.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Read<T> {
    /// The member's value.
    Found(T),
    /// No such member. The spec ends first (`None`), or first names a member that `MarketSpec` writes after it.
    Absent(Option<&'static str>),
    /// The JSON holds a member that is not a spec's, or a value that is not a `T`. The reader decodes the whole spec.
    Unread,
}

/// Returns where the anchor stands in the spec JSON `json`, if `json` is the spec's alone. That JSON ends with a closing
/// brace and holds the anchor and no opening of the quotes. Both open with a comma, so one pass over the commas finds
/// them.
pub(super) fn alone(json: &[u8]) -> Option<usize> {
    if json.last() != Some(&b'}') {
        return None;
    }
    let mut anchor = None;
    for at in commas(json) {
        let rest = &json[at..];
        if rest.starts_with(QUOTES) {
            return None;
        }
        if anchor.is_none() && rest.starts_with(ANCHOR) {
            anchor = Some(at);
        }
    }
    anchor
}

/// Returns where `pattern`, which opens with a comma, last stands in `json`, looking only at the commas.
pub(super) fn rfind(json: &[u8], pattern: &[u8]) -> Option<usize> {
    commas(json).rev().find(|at| json[*at..].starts_with(pattern))
}

/// Returns where `json` holds a comma.
fn commas(json: &[u8]) -> impl DoubleEndedIterator<Item = usize> + '_ {
    json.iter().enumerate().filter(|(_, byte)| **byte == b',').map(|(at, _)| at)
}

/// Returns the spec's member `name`, decoded from the start of its JSON `json`, passing over the members before it.
/// Returns `None` for JSON that holds no such member before it stops being an object.
pub(super) fn first<T: DeserializeOwned>(json: &[u8], name: &str) -> Option<T> {
    let mut found = None;
    let mut deserializer = serde_json::Deserializer::from_slice(json);
    // The reader stops at the member, which serde_json then reports as an error of the map left open.
    let _ = deserializer.deserialize_map(Member { name, found: &mut found, kind: PhantomData });
    found
}

/// Reads the last member `name` from the anchor at `anchor` in the spec's JSON `json`, which is the spec's alone.
pub(super) fn last<T: DeserializeOwned>(json: &[u8], anchor: usize, name: &'static str) -> Read<T> {
    let Some(rank) = LAST.iter().position(|member| *member == name) else { return Read::Unread };
    let mut members = json[anchor..].to_vec();
    members[0] = b'{';
    let mut read = Read::Unread;
    let mut deserializer = serde_json::Deserializer::from_slice(&members);
    let _ = deserializer.deserialize_map(Ranked { rank, read: &mut read, kind: PhantomData });
    read
}

/// Returns the JSON of the binary that the spec's JSON `json` names, or `None` where it names none. The JSON is the
/// spec's alone, with its anchor at `anchor`. The binary is the last member and follows the anchor. A spec that is not
/// a binary's may map a contract named `binary`. That contract's symbol, a string, then stands in the binary's place and
/// decodes as no binary.
pub(super) fn binary_member(json: &[u8], anchor: usize) -> Option<&[u8]> {
    let at = anchor + rfind(&json[anchor..], BINARY_MEMBER)?;
    json.get(at + BINARY_MEMBER.len()..json.len().checked_sub(1)?)
}

/// Takes the member `name` from an object, passing over those before it.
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
                // Stop here: what follows the member is no part of it.
                return Err(A::Error::custom("the member is read"));
            }
            map.next_value::<IgnoredAny>()?;
        }
        Ok(())
    }
}

/// Takes the last member of rank `rank` in `LAST` from the spec's last members, stopping at any written after it.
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
                    *self.read = map.next_value::<T>().map_or(Read::Unread, Read::Found);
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

/// Whether a key is `.0`, read without keeping it.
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

/// Reads a key's rank in `LAST` without keeping the key. A key that is not a last member has none.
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
