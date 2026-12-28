//! A listed market's spec as its state holds it (`Lazy`), with its quote currency kept apart so a valuation, which
//! every market's reads, decodes nothing, and whether it is a binary read from its JSON's last member, as a witness's
//! check of where each position stands reads it of every market a given account holds.

use std::fmt;
use std::ops::{Deref, DerefMut, Range};
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::binary::BinarySpec;
use crate::lazy::Lazy;
use crate::market::{MarketSpec, QuoteCurrency};

/// How a spec's JSON names its binary: its last member, as `MarketSpec` orders its fields.
const BINARY_MEMBER: &[u8] = b",\"binary\":";

/// A market's spec, decoded or as its canonical JSON until a reader needs it (`Lazy`), and its quote currency. It has
/// no `Clone`, so `spec.clone()` clones the spec; `MarketState` copies it with `duplicate`.
pub struct LazySpec {
    spec: Lazy<MarketSpec>,
    /// The spec's quote currency while it is encoded, which the market's leaf commits beside it.
    quote_currency: QuoteCurrency,
    /// Whether the spec, while encoded, names a binary, once read, or `None` for JSON that is no spec's.
    binary: OnceLock<Option<bool>>,
}

impl Deref for LazySpec {
    type Target = MarketSpec;

    /// The spec, decoded the first time it is read.
    fn deref(&self) -> &MarketSpec {
        &self.spec
    }
}

impl DerefMut for LazySpec {
    /// The spec for change, which drops its JSON.
    fn deref_mut(&mut self) -> &mut MarketSpec {
        &mut self.spec
    }
}

impl From<MarketSpec> for LazySpec {
    fn from(spec: MarketSpec) -> Self {
        Self::new(spec)
    }
}

impl PartialEq for LazySpec {
    /// Whether the two specs are one.
    fn eq(&self, other: &LazySpec) -> bool {
        **self == **other
    }
}

impl PartialEq<MarketSpec> for LazySpec {
    /// Whether the spec is `other`.
    fn eq(&self, other: &MarketSpec) -> bool {
        **self == *other
    }
}

impl PartialEq<LazySpec> for MarketSpec {
    /// Whether this is the spec `other` holds.
    fn eq(&self, other: &LazySpec) -> bool {
        *self == **other
    }
}

impl fmt::Debug for LazySpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.spec, f)
    }
}

impl Serialize for LazySpec {
    /// Encodes as the spec.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.spec.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for LazySpec {
    /// Decodes as the spec.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        MarketSpec::deserialize(deserializer).map(Self::new)
    }
}

impl LazySpec {
    /// A decoded spec.
    pub fn new(spec: MarketSpec) -> Self {
        let quote_currency = spec.quote_currency;
        Self { spec: Lazy::new(spec), quote_currency, binary: OnceLock::new() }
    }

    /// A spec as its canonical JSON, which a root commits, the bytes `range` spans in `bytes`, with the quote currency
    /// the market's leaf commits beside it.
    pub(crate) fn encoded(bytes: Arc<[u8]>, range: Range<usize>, quote_currency: QuoteCurrency) -> Self {
        Self { spec: Lazy::encoded(bytes, range), quote_currency, binary: OnceLock::new() }
    }

    /// The spec's quote currency, without decoding it.
    pub fn quote_currency(&self) -> QuoteCurrency {
        self.spec.get().map_or(self.quote_currency, |spec| spec.quote_currency)
    }

    /// Whether the spec names a binary (`MarketSpec::binary`), read from its JSON's end while it is encoded, so a spec
    /// whose JSON ends with its binary decodes only that; `None` where that end does not say and the JSON is no spec's,
    /// as a witness that splits a market's JSON after a quotes source named `quotes` leaves it (`witness::markets`).
    pub fn is_binary(&self) -> Option<bool> {
        match (self.spec.get(), self.spec.json()) {
            (None, Some(json)) => *self.binary.get_or_init(|| {
                ends_with_binary(json)
                    .or_else(|| serde_json::from_slice::<MarketSpec>(json).ok().map(|spec| spec.binary.is_some()))
            }),
            _ => Some(self.spec.binary.is_some()),
        }
    }

    /// The spec's canonical JSON, while it is unchanged since it was given so.
    pub(crate) fn json(&self) -> Option<&[u8]> {
        self.spec.json()
    }

    /// Whether the spec has been decoded, for the tests of what a step decodes.
    #[cfg(test)]
    pub(crate) fn is_decoded(&self) -> bool {
        self.spec.is_decoded()
    }

    /// A copy, still encoded while this one is.
    pub(crate) fn duplicate(&self) -> Self {
        Self { spec: self.spec.duplicate(), quote_currency: self.quote_currency, binary: self.binary.clone() }
    }
}

/// Whether the canonical JSON of a spec, `json`, names a binary, or `None` where its end does not say: it does not when
/// `binary` is no member of it, and it does when its last member is `binary`, a binary's JSON followed by the closing
/// brace, which a `"binary"` member of anything the spec holds is not, as that would close more than one object.
fn ends_with_binary(json: &[u8]) -> Option<bool> {
    let Some(at) = json.windows(BINARY_MEMBER.len()).rposition(|window| window == BINARY_MEMBER) else {
        return Some(false);
    };
    let tail = &json[at + BINARY_MEMBER.len()..];
    let mut binaries = serde_json::Deserializer::from_slice(tail).into_iter::<BinarySpec>();
    binaries.next()?.ok()?;
    (tail[binaries.byte_offset()..] == *b"}").then_some(true)
}

#[cfg(test)]
mod tests;
