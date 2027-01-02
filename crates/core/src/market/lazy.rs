//! Stores a listed market's spec as its state holds it (`Lazy`), and stores the spec's quote currency separately. A
//! valuation reads every market's quote currency, so the valuation decodes no spec.
//!
//! The units that read every market read only some members of each spec. So do an order and its margin and house cap
//! checks. So do the take-profit, stop-loss and guaranteed-stop levels that a price command fires, and a close-out. A
//! witness's check reads whether each market that a given account has a position in is a binary. While the spec is
//! encoded, each such member is read from the spec's JSON alone. One pass over the JSON finds where each member lies
//! (`members`). Among these units, only a price command reads sources. It decodes the whole specs of its market and of
//! that market's knock-outs to read them.

mod margin;
mod members;

use std::fmt;
use std::ops::{Deref, DerefMut, Range};
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::Fixed;
use crate::binary::BinarySpec;
use crate::canonical;
use crate::futures::FuturesContract;
use crate::guaranteed_stop::GuaranteedStopSpec;
use crate::knock_out::KnockOutSpec;
use crate::lazy::Lazy;
use crate::market::lazy::members::{Index, with_restricted};
use crate::market::{FinancingSpec, MarketSpec, PriceRules, QuoteCurrency, Tier};
use crate::options::OptionSpec;
use crate::session::Schedule;
use crate::spread_tier::SpreadTier;
use crate::types::{AssetClass, MarketId};

#[cfg(test)]
thread_local! {
    /// The markets whose spec has been decoded whole on this thread, for the tests of what a step decodes.
    pub(crate) static DECODED: std::cell::RefCell<Vec<MarketId>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A market's spec, decoded or as its canonical JSON until a reader needs it (`Lazy`), and its quote currency. It has
/// no `Clone`, so `spec.clone()` clones the spec; `MarketState` copies it with `duplicate`.
pub struct LazySpec {
    spec: Lazy<MarketSpec>,
    /// The spec's quote currency while it is encoded, which the market's leaf commits beside it.
    quote_currency: QuoteCurrency,
    /// Whether the spec, while encoded, contains a binary, once read, or `None` for JSON that is no spec's.
    binary: OnceLock<Option<bool>>,
    /// The members read from the spec's JSON while it is encoded. Each is read at most once and then stored.
    members: Members,
}

/// Stores the members of an encoded spec that were read from its JSON, and where the pass over the JSON found each
/// member (`members::Index`). The index is `None` for JSON the pass cannot walk. Each is read at most once and then
/// stored.
#[derive(Clone, Default)]
struct Members {
    index: OnceLock<Option<Index>>,
    id: OnceLock<MarketId>,
    asset_class: OnceLock<AssetClass>,
    max_slippage_bps: OnceLock<i64>,
    min_order_notional: OnceLock<Fixed>,
    markout_floor_bps: OnceLock<Option<Fixed>>,
    weekend_margin_bps: OnceLock<i64>,
    min_level_distance_bps: OnceLock<Option<i64>>,
    schedule: OnceLock<Schedule>,
    margin_tiers: OnceLock<Vec<Tier>>,
    house_cap_bps: OnceLock<i64>,
    house_cap_floor: OnceLock<Fixed>,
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
    pub(crate) fn encoded(bytes: Arc<Vec<u8>>, range: Range<usize>, quote_currency: QuoteCurrency) -> Self {
        Self { spec: Lazy::encoded(bytes, range), quote_currency, binary: OnceLock::new(), members: Members::default() }
    }

    /// The spec's quote currency, without decoding it.
    pub fn quote_currency(&self) -> QuoteCurrency {
        self.spec.get().map_or(self.quote_currency, |spec| spec.quote_currency)
    }

    /// Returns whether the spec contains a binary (`MarketSpec::binary`). While the spec is encoded, it reads whether its
    /// JSON holds that member.
    ///
    /// It returns `None` for JSON that the pass over its members cannot walk and that does not decode as a spec. A
    /// witness leaves such JSON when it ends a market's spec inside the spec's sources, at a contract coded `quotes`
    /// (`witness::markets`).
    pub fn is_binary(&self) -> Option<bool> {
        match (self.spec.get(), self.spec.json()) {
            (None, Some(json)) => *self.binary.get_or_init(|| match self.index(json) {
                Some(index) => Some(index.get(json, "binary").is_some()),
                None => {
                    let spec = serde_json::from_slice::<MarketSpec>(json).ok()?;
                    #[cfg(test)]
                    decoded_whole(spec.id);
                    Some(spec.binary.is_some())
                }
            }),
            _ => Some(self.spec.binary.is_some()),
        }
    }

    /// Returns the spec's market id (`MarketSpec::id`). While the spec is encoded, it reads that member alone.
    pub fn id(&self) -> MarketId {
        let read = |json: &[u8], index: &Index| index.required(json, "id");
        self.member(&self.members.id, read).map_or_else(|| self.whole().id, |id| *id)
    }

    /// Returns the spec's asset class (`MarketSpec::asset_class`). While the spec is encoded, it reads that member
    /// alone.
    pub fn asset_class(&self) -> AssetClass {
        let read = |json: &[u8], index: &Index| index.required(json, "asset_class");
        self.member(&self.members.asset_class, read).map_or_else(|| self.whole().asset_class, |class| *class)
    }

    /// Returns the maximum slippage of a market order in the market, in basis points (`MarketSpec::max_slippage_bps`).
    /// While the spec is encoded, it reads that member alone.
    pub fn max_slippage_bps(&self) -> i64 {
        let read = |json: &[u8], index: &Index| index.required(json, "max_slippage_bps");
        self.member(&self.members.max_slippage_bps, read).map_or_else(|| self.whole().max_slippage_bps, |bps| *bps)
    }

    /// Returns the least notional of an order that adds risk in the market, in USD (`MarketSpec::min_order_notional`).
    /// While the spec is encoded, it reads that member alone.
    pub fn min_order_notional(&self) -> Fixed {
        let read = |json: &[u8], index: &Index| index.required(json, "min_order_notional");
        self.member(&self.members.min_order_notional, read)
            .map_or_else(|| self.whole().min_order_notional, |notional| *notional)
    }

    /// Returns the least markout spread of the market, in basis points of the index (`MarketSpec::markout_floor_bps`).
    /// Returns `None` for a spec that sets none. While the spec is encoded, it reads that member alone.
    pub fn markout_floor_bps(&self) -> Option<Fixed> {
        let read = |json: &[u8], index: &Index| index.decode(json, "markout_floor_bps");
        self.member(&self.members.markout_floor_bps, read).map_or_else(|| self.whole().markout_floor_bps, |bps| *bps)
    }

    /// Returns the least rate each margin band charges over the market's weekend gap, in basis points
    /// (`MarketSpec::weekend_margin_bps`). Returns zero when the spec writes none. While the spec is encoded, it reads
    /// that member alone.
    pub fn weekend_margin_bps(&self) -> i64 {
        let read = |json: &[u8], index: &Index| index.decode(json, "weekend_margin_bps").map(Option::unwrap_or_default);
        self.member(&self.members.weekend_margin_bps, read).map_or_else(|| self.whole().weekend_margin_bps, |bps| *bps)
    }

    /// Returns how far from its reference price a take profit or stop loss must be, in basis points
    /// (`MarketSpec::min_level_distance_bps`). Returns `None` for a spec that sets none. While the spec is encoded, it
    /// reads that member alone.
    pub fn min_level_distance_bps(&self) -> Option<i64> {
        let read = |json: &[u8], index: &Index| index.decode(json, "min_level_distance_bps");
        self.member(&self.members.min_level_distance_bps, read)
            .map_or_else(|| self.whole().min_level_distance_bps, |bps| *bps)
    }

    /// Returns the spec's schedule (`MarketSpec::schedule`). While the spec is encoded, it reads that member alone. It
    /// reads the member without a JSON parser when the member has the form that the encoder writes (`canonical`).
    pub fn schedule(&self) -> &Schedule {
        let read = |json: &[u8], index: &Index| {
            let value = &json[index.get(json, "schedule")?];
            canonical::schedule(value).or_else(|| serde_json::from_slice(value).ok())
        };
        self.member(&self.members.schedule, read).unwrap_or_else(|| &self.whole().schedule)
    }

    /// Returns the spec's price rules (`MarketSpec::price_rules`). While the spec is encoded, it reads that member
    /// alone.
    pub fn price_rules(&self) -> &PriceRules {
        let read = |json: &[u8], index: &Index| index.required(json, "price_rules");
        self.member(&self.members.price_rules, read).unwrap_or_else(|| &self.whole().price_rules)
    }

    /// Returns the spec's margin bands (`MarketSpec::margin_tiers`). While the spec is encoded, it reads that member
    /// alone.
    pub fn margin_tiers(&self) -> &[Tier] {
        let read = |json: &[u8], index: &Index| index.required(json, "margin_tiers");
        self.member(&self.members.margin_tiers, read).unwrap_or_else(|| &self.whole().margin_tiers)
    }

    /// Returns the spec's house cap (`MarketSpec::house_cap_bps`). While the spec is encoded, it reads that member
    /// alone.
    pub fn house_cap_bps(&self) -> i64 {
        let read = |json: &[u8], index: &Index| index.required(json, "house_cap_bps");
        self.member(&self.members.house_cap_bps, read).map_or_else(|| self.whole().house_cap_bps, |cap| *cap)
    }

    /// Returns the spec's house cap floor (`MarketSpec::house_cap_floor`), zero when the spec writes none. While the
    /// spec is encoded, it reads that member alone.
    pub fn house_cap_floor(&self) -> Fixed {
        let read = |json: &[u8], index: &Index| index.decode(json, "house_cap_floor").map(Option::unwrap_or_default);
        self.member(&self.members.house_cap_floor, read).map_or_else(|| self.whole().house_cap_floor, |floor| *floor)
    }

    /// Returns the spec's spread bands (`MarketSpec::spread_tiers`). While the spec is encoded, it reads that member
    /// alone.
    pub fn spread_tiers(&self) -> &[SpreadTier] {
        let read = |json: &[u8], index: &Index| index.required(json, "spread_tiers");
        self.member(&self.members.spread_tiers, read).unwrap_or_else(|| &self.whole().spread_tiers)
    }

    /// Returns the spec's financing terms (`MarketSpec::financing`). While the spec is encoded, it reads that member
    /// alone.
    pub fn financing(&self) -> &FinancingSpec {
        let read = |json: &[u8], index: &Index| index.required(json, "financing");
        self.member(&self.members.financing, read).unwrap_or_else(|| &self.whole().financing)
    }

    /// Returns the futures contracts in the spec (`MarketSpec::contracts`). While the spec is encoded, it reads that
    /// member alone. It reads the member without a JSON parser when the member has the form that the encoder writes
    /// (`canonical`).
    pub fn contracts(&self) -> &[FuturesContract] {
        let read = |json: &[u8], index: &Index| match index.get(json, "contracts") {
            None => Some(Vec::new()),
            Some(value) => {
                canonical::contracts(&json[value.clone()]).or_else(|| serde_json::from_slice(&json[value]).ok())
            }
        };
        self.member(&self.members.contracts, read).unwrap_or_else(|| &self.whole().contracts)
    }

    /// Returns the spec's knock-out link (`MarketSpec::knock_out`). While the spec is encoded, it reads that member
    /// alone.
    pub fn knock_out(&self) -> Option<KnockOutSpec> {
        let read = |json: &[u8], index: &Index| index.decode(json, "knock_out");
        self.member(&self.members.knock_out, read).map_or_else(|| self.whole().knock_out, |knock_out| *knock_out)
    }

    /// Returns the spec's guaranteed-stop terms (`MarketSpec::guaranteed_stop`). While the spec is encoded, it reads
    /// that member alone.
    pub fn guaranteed_stop(&self) -> Option<GuaranteedStopSpec> {
        let read = |json: &[u8], index: &Index| index.decode(json, "guaranteed_stop");
        self.member(&self.members.guaranteed_stop, read).map_or_else(|| self.whole().guaranteed_stop, |stop| *stop)
    }

    /// Returns the spec's option series (`MarketSpec::option`). While the spec is encoded, it reads that member alone.
    pub fn option(&self) -> Option<&OptionSpec> {
        let read = |json: &[u8], index: &Index| index.decode(json, "option");
        self.member(&self.members.option, read).map_or_else(|| self.whole().option.as_ref(), Option::as_ref)
    }

    /// Returns whether the market's mark is derived (`MarketSpec::derived_mark`). A mark is derived when the spec
    /// contains an option series or a binary. While the spec is encoded, it reads whether the JSON holds either member,
    /// and decodes neither.
    pub fn derived_mark(&self) -> bool {
        let read = |json: &[u8], index: &Index| {
            Some(index.get(json, "option").is_some() || index.get(json, "binary").is_some())
        };
        self.member(&self.members.derived_mark, read).map_or_else(|| self.whole().derived_mark(), |derived| *derived)
    }

    /// Returns whether the market is not an option series, a binary or a knock-out (`MarketSpec::is_plain`). While the
    /// spec is encoded, it reads whether the JSON holds any of those members.
    pub fn is_plain(&self) -> bool {
        !self.derived_mark() && self.knock_out().is_none()
    }

    /// Returns the underlying of the spec's binary (`BinarySpec::underlying`). While the spec is encoded, it reads the
    /// binary's first field alone.
    pub fn binary_underlying(&self) -> Option<MarketId> {
        let read = |json: &[u8], index: &Index| match index.get(json, "binary") {
            None => Some(None),
            Some(binary) => {
                let binary = &json[binary];
                Index::of(binary).and_then(|members| members.required(binary, "underlying")).map(Some)
            }
        };
        self.member(&self.members.binary_underlying, read)
            .map_or_else(|| self.whole().binary.as_ref().map(|binary| binary.underlying), |underlying| *underlying)
    }

    /// Returns the spec's binary (`MarketSpec::binary`). While the spec is encoded, it decodes that member alone.
    pub fn binary(&self) -> Option<&BinarySpec> {
        let read = |json: &[u8], index: &Index| index.decode(json, "binary");
        self.member(&self.members.binary, read).map_or_else(|| self.whole().binary.as_ref(), Option::as_ref)
    }

    /// Returns the whole spec, decoding it the first time, in the same way as `Deref`.
    fn whole(&self) -> &MarketSpec {
        self
    }

    /// Returns a member that `read` reads from the spec's JSON at the places the pass over it found (`members::Index`),
    /// and stores it in `cell`. It reads only while the spec is encoded. It also reads only when the pass could walk the
    /// spec's JSON. In any other case it returns `None`, and it returns `None` when `read` returns nothing. The caller
    /// then decodes the whole spec, which rejects JSON that is not a spec. The pass stops before the spec's sources, so
    /// any member it finds is the spec's own, wherever a witness ends the JSON (`members`).
    fn member<'a, T>(&'a self, cell: &'a OnceLock<T>, read: impl FnOnce(&[u8], &Index) -> Option<T>) -> Option<&'a T> {
        let json = self.spec.json().filter(|_| self.spec.get().is_none())?;
        let index = self.index(json)?;
        if cell.get().is_none() {
            let _ = cell.set(read(json, index)?);
        }
        cell.get()
    }

    /// Returns where the members of the spec's JSON `json` lie, found once and then stored. Returns `None` for JSON the
    /// pass cannot walk (`members::Index`). Every spec writes `min_order_notional`, and the index is also `None` for JSON
    /// without that member. So JSON such as `{}` has no member read as one the spec leaves out.
    fn index(&self, json: &[u8]) -> Option<&Index> {
        let index = || Index::of(json).filter(|index| index.get(json, "min_order_notional").is_some());
        self.members.index.get_or_init(index).as_ref()
    }

    /// Writes the restricted members (`governance::MarketBaseline`) into the spec: its margin bands, its house cap and
    /// its house cap floor. While the spec is encoded, it writes them into the JSON at the places the pass found, and
    /// decodes nothing (`members::with_restricted`). It does so only when the pass could walk the JSON. In any other
    /// case it decodes the spec and changes it.
    pub(crate) fn write_restricted(&mut self, margin_tiers: &[Tier], house_cap_bps: i64, house_cap_floor: Fixed) {
        if let Some(written) = self.with_restricted(margin_tiers, house_cap_bps, house_cap_floor) {
            *self = written;
            return;
        }
        let spec: &mut MarketSpec = self;
        spec.margin_tiers = margin_tiers.to_vec();
        spec.house_cap_bps = house_cap_bps;
        spec.house_cap_floor = house_cap_floor;
    }

    /// Returns the encoded spec with the restricted members written into its JSON. Returns `None` when the spec is not
    /// encoded, or when the pass cannot walk its JSON. The spec keeps every other member it has read. The places of the
    /// members are found again from the new JSON.
    fn with_restricted(&self, margin_tiers: &[Tier], house_cap_bps: i64, house_cap_floor: Fixed) -> Option<LazySpec> {
        let json = self.spec.json().filter(|_| self.spec.get().is_none())?;
        let index = self.index(json)?;
        // Bands, integers and amounts encode as numbers and strings, which serde_json always encodes.
        let tiers = serde_json::to_vec(margin_tiers).expect("margin bands encode");
        let cap = serde_json::to_vec(&house_cap_bps).expect("an integer encodes");
        let floor =
            (!house_cap_floor.is_zero()).then(|| serde_json::to_vec(&house_cap_floor).expect("an amount encodes"));
        let json = with_restricted(json, index, &tiers, &cap, floor.as_deref())?;
        let len = json.len();
        let members = Members {
            index: OnceLock::new(),
            margin_tiers: OnceLock::from(margin_tiers.to_vec()),
            house_cap_bps: OnceLock::from(house_cap_bps),
            house_cap_floor: OnceLock::from(house_cap_floor),
            ..self.members.clone()
        };
        let spec = Lazy::encoded(Arc::new(json), 0..len);
        Some(LazySpec { spec, quote_currency: self.quote_currency, binary: self.binary.clone(), members })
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

#[cfg(test)]
mod steps;
#[cfg(test)]
mod tests;
