//! A listed market's spec as its state holds it (`Lazy`), with its quote currency kept apart so a valuation, which
//! every market's reads, decodes nothing, and whether it is a binary read from its JSON's last member, as a witness's
//! check of where each position stands reads it of every market a given account holds. The units that read every
//! market read only some members of each spec. While the spec is encoded, each of those members is read from the
//! spec's JSON alone (`members`).

mod members;

use std::fmt;
use std::ops::{Deref, DerefMut, Range};
use std::sync::{Arc, OnceLock};

use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::binary::BinarySpec;
use crate::futures::FuturesContract;
use crate::guaranteed_stop::GuaranteedStopSpec;
use crate::knock_out::KnockOutSpec;
use crate::lazy::Lazy;
use crate::market::lazy::members::{BINARY_MEMBER, Read, alone, binary_member, first, last, rfind};
use crate::market::{FinancingSpec, MarketSpec, PriceRules, QuoteCurrency};
use crate::options::OptionSpec;
use crate::session::Schedule;
use crate::spread_tier::SpreadTier;
use crate::types::MarketId;

#[cfg(test)]
thread_local! {
    /// The markets whose spec a read on this thread has decoded whole, for the tests of what a step decodes.
    pub(crate) static DECODED: std::cell::RefCell<Vec<MarketId>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A market's spec, decoded or as its canonical JSON until a reader needs it (`Lazy`), and its quote currency. It has
/// no `Clone`, so `spec.clone()` clones the spec; `MarketState` copies it with `duplicate`.
pub struct LazySpec {
    spec: Lazy<MarketSpec>,
    /// The spec's quote currency while it is encoded, which the market's leaf commits beside it.
    quote_currency: QuoteCurrency,
    /// Whether the spec, while encoded, names a binary, once read, or `None` for JSON that is no spec's.
    binary: OnceLock<Option<bool>>,
    /// The members read from the spec's JSON while it is encoded. Each is read at most once and then stored.
    members: Members,
}

/// Stores the members of an encoded spec read from its JSON (`members`), and where its JSON's anchor stands. The anchor
/// is `None` for JSON that is not the spec's alone. Each member is read at most once and then stored.
#[derive(Clone, Default)]
struct Members {
    alone: OnceLock<Option<usize>>,
    schedule: OnceLock<Schedule>,
    price_rules: OnceLock<PriceRules>,
    spread_tiers: OnceLock<Vec<SpreadTier>>,
    financing: OnceLock<FinancingSpec>,
    contracts: OnceLock<Vec<FuturesContract>>,
    knock_out: OnceLock<Option<KnockOutSpec>>,
    derived_mark: OnceLock<bool>,
    option: OnceLock<Option<OptionSpec>>,
    guaranteed_stop: OnceLock<Option<GuaranteedStopSpec>>,
    binary_underlying: OnceLock<Option<MarketId>>,
    binary: OnceLock<Option<BinarySpec>>,
}

impl Deref for LazySpec {
    type Target = MarketSpec;

    /// The spec, decoded the first time it is read.
    fn deref(&self) -> &MarketSpec {
        #[cfg(test)]
        let fresh = self.spec.get().is_none();
        let spec = &*self.spec;
        #[cfg(test)]
        if fresh {
            decoded_whole(spec.id);
        }
        spec
    }
}

impl DerefMut for LazySpec {
    /// The spec for change, which drops its JSON.
    fn deref_mut(&mut self) -> &mut MarketSpec {
        #[cfg(test)]
        let fresh = self.spec.get().is_none();
        let spec = &mut *self.spec;
        #[cfg(test)]
        if fresh {
            decoded_whole(spec.id);
        }
        spec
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
        fmt::Debug::fmt(self.whole(), f)
    }
}

impl Serialize for LazySpec {
    /// Encodes as the spec.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.whole().serialize(serializer)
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
        Self { spec: Lazy::new(spec), quote_currency, binary: OnceLock::new(), members: Members::default() }
    }

    /// A spec as its canonical JSON, which a root commits, the bytes `range` spans in `bytes`, with the quote currency
    /// the market's leaf commits beside it.
    pub(crate) fn encoded(bytes: Arc<[u8]>, range: Range<usize>, quote_currency: QuoteCurrency) -> Self {
        Self { spec: Lazy::encoded(bytes, range), quote_currency, binary: OnceLock::new(), members: Members::default() }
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
                ends_with_binary(json).or_else(|| {
                    let spec = serde_json::from_slice::<MarketSpec>(json).ok()?;
                    #[cfg(test)]
                    decoded_whole(spec.id);
                    Some(spec.binary.is_some())
                })
            }),
            _ => Some(self.spec.binary.is_some()),
        }
    }

    /// Returns the spec's schedule (`MarketSpec::schedule`). While the spec is encoded, it reads that member alone.
    pub fn schedule(&self) -> &Schedule {
        self.member(&self.members.schedule, |json, _| first(json, "schedule")).unwrap_or_else(|| &self.whole().schedule)
    }

    /// Returns the spec's price rules (`MarketSpec::price_rules`). While the spec is encoded, it reads that member alone.
    pub fn price_rules(&self) -> &PriceRules {
        let read = |json: &[u8], _| first(json, "price_rules");
        self.member(&self.members.price_rules, read).unwrap_or_else(|| &self.whole().price_rules)
    }

    /// Returns the spec's spread bands (`MarketSpec::spread_tiers`). While the spec is encoded, it reads that member
    /// alone.
    pub fn spread_tiers(&self) -> &[SpreadTier] {
        let read = |json: &[u8], _| first(json, "spread_tiers");
        self.member(&self.members.spread_tiers, read).unwrap_or_else(|| &self.whole().spread_tiers)
    }

    /// Returns the spec's financing terms (`MarketSpec::financing`). While the spec is encoded, it reads that member
    /// alone.
    pub fn financing(&self) -> &FinancingSpec {
        let read = |json: &[u8], _| first(json, "financing");
        self.member(&self.members.financing, read).unwrap_or_else(|| &self.whole().financing)
    }

    /// Returns the futures contracts the spec lists (`MarketSpec::contracts`). While the spec is encoded, it reads that
    /// member alone.
    pub fn contracts(&self) -> &[FuturesContract] {
        let read = |json: &[u8], anchor| match last(json, anchor, "contracts") {
            Read::Found(contracts) => Some(contracts),
            Read::Absent(_) => Some(Vec::new()),
            Read::Unread => None,
        };
        self.member(&self.members.contracts, read).unwrap_or_else(|| &self.whole().contracts)
    }

    /// Returns the knock-out link the spec names (`MarketSpec::knock_out`). While the spec is encoded, it reads that
    /// member alone.
    pub fn knock_out(&self) -> Option<KnockOutSpec> {
        let read = |json: &[u8], anchor| match last(json, anchor, "knock_out") {
            Read::Found(knock_out) => Some(Some(knock_out)),
            Read::Absent(_) => Some(None),
            Read::Unread => None,
        };
        self.member(&self.members.knock_out, read).map_or_else(|| self.whole().knock_out, |knock_out| *knock_out)
    }

    /// Returns the guaranteed stops the spec offers (`MarketSpec::guaranteed_stop`). While the spec is encoded, it reads
    /// that member alone.
    pub fn guaranteed_stop(&self) -> Option<GuaranteedStopSpec> {
        let read = |json: &[u8], anchor| match last(json, anchor, "guaranteed_stop") {
            Read::Found(stop) => Some(Some(stop)),
            Read::Absent(_) => Some(None),
            Read::Unread => None,
        };
        self.member(&self.members.guaranteed_stop, read).map_or_else(|| self.whole().guaranteed_stop, |stop| *stop)
    }

    /// Returns the option series the spec names (`MarketSpec::option`). While the spec is encoded, it reads that
    /// member alone.
    pub fn option(&self) -> Option<&OptionSpec> {
        let read = |json: &[u8], anchor| match last(json, anchor, "option") {
            Read::Found(option) => Some(Some(option)),
            Read::Absent(_) => Some(None),
            Read::Unread => None,
        };
        self.member(&self.members.option, read).map_or_else(|| self.whole().option.as_ref(), Option::as_ref)
    }

    /// Returns whether the market's mark is derived (`MarketSpec::derived_mark`), which holds when the spec names an
    /// option series or a binary. While the spec is encoded, it reads up to the binary's name and not the binary.
    pub fn derived_mark(&self) -> bool {
        let read = |json: &[u8], anchor| match last::<IgnoredAny>(json, anchor, "option") {
            Read::Found(_) | Read::Absent(Some("binary")) => Some(true),
            Read::Absent(_) => Some(false),
            Read::Unread => None,
        };
        self.member(&self.members.derived_mark, read).map_or_else(|| self.whole().derived_mark(), |derived| *derived)
    }

    /// Returns the underlying of the binary the spec names (`BinarySpec::underlying`). While the spec is encoded, it
    /// reads the binary's first field alone.
    pub fn binary_underlying(&self) -> Option<MarketId> {
        let read = |json: &[u8], anchor| {
            binary_member(json, anchor).map_or(Some(None), |binary| first(binary, "underlying").map(Some))
        };
        self.member(&self.members.binary_underlying, read)
            .map_or_else(|| self.whole().binary.as_ref().map(|binary| binary.underlying), |underlying| *underlying)
    }

    /// Returns the binary the spec names (`MarketSpec::binary`). While the spec is encoded, it decodes that member
    /// alone.
    pub fn binary(&self) -> Option<&BinarySpec> {
        let decode = |binary: &[u8]| serde_json::from_slice::<BinarySpec>(binary).ok().map(Some);
        let read = |json: &[u8], anchor| binary_member(json, anchor).map_or(Some(None), decode);
        self.member(&self.members.binary, read).map_or_else(|| self.whole().binary.as_ref(), Option::as_ref)
    }

    /// Returns the whole spec, decoding it the first time, as `Deref` does.
    fn whole(&self) -> &MarketSpec {
        self
    }

    /// Returns a member that `read` takes from the spec's JSON and its anchor's place, and keeps it in `cell`. It reads
    /// only while the spec is encoded and the JSON is the spec's alone (`members::alone`). Otherwise, or where `read`
    /// gives nothing, it returns `None`. The reader then decodes the whole spec, which rejects JSON that is not a spec.
    fn member<'a, T>(&'a self, cell: &'a OnceLock<T>, read: impl FnOnce(&[u8], usize) -> Option<T>) -> Option<&'a T> {
        let json = self.spec.json().filter(|_| self.spec.get().is_none())?;
        let anchor = (*self.members.alone.get_or_init(|| alone(json)))?;
        if cell.get().is_none() {
            let _ = cell.set(read(json, anchor)?);
        }
        cell.get()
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
        Self {
            spec: self.spec.duplicate(),
            quote_currency: self.quote_currency,
            binary: self.binary.clone(),
            members: self.members.clone(),
        }
    }
}

/// Notes that `id`'s spec was decoded whole, for the tests of what a step decodes.
#[cfg(test)]
fn decoded_whole(id: MarketId) {
    DECODED.with(|decoded| decoded.borrow_mut().push(id));
}

/// Whether the canonical JSON of a spec, `json`, names a binary, or `None` where its end does not say: it does not when
/// `binary` is no member of it, and it does when its last member is `binary`, a binary's JSON followed by the closing
/// brace, which a `"binary"` member of anything the spec holds is not, as that would close more than one object.
fn ends_with_binary(json: &[u8]) -> Option<bool> {
    let Some(at) = rfind(json, BINARY_MEMBER) else {
        return Some(false);
    };
    let tail = &json[at + BINARY_MEMBER.len()..];
    let mut binaries = serde_json::Deserializer::from_slice(tail).into_iter::<BinarySpec>();
    binaries.next()?.ok()?;
    (tail[binaries.byte_offset()..] == *b"}").then_some(true)
}

#[cfg(test)]
mod steps;
#[cfg(test)]
mod tests;
