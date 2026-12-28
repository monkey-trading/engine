//! The market leaf: a market's mark, quote currency, FX mark and position totals, with the hash of
//! the rest of its state.

use std::borrow::Cow;

use alloy_primitives::B256;
use alloy_sol_types::SolValue;
use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::engine::{MarketState, StressState};
use crate::futures::FuturesState;
use crate::levels::TrailPeaks;
use crate::market::QuoteCurrency;
use crate::merkle::keccak;
use crate::merkle::leaf::typed;
use crate::pre_open::PreOpen;
use crate::price::Index;
use crate::protocol::ProtocolVersion;
use crate::types::Millis;
use crate::weekend::WeekendGap;

/// A market as its leaf holds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct MarketLeaf {
    /// The mark positions are valued at, once the market has been priced.
    pub mark: Option<Fixed>,
    /// The currency the market is quoted in, and the market whose index converts it to USD.
    pub quote_currency: QuoteCurrency,
    /// The index amounts convert to USD at, once that market has priced it.
    pub fx_mark: Option<Fixed>,
    pub client_qty: Fixed,
    pub client_cost: Fixed,
    /// keccak-256 of the JSON encoding of the market's spec, venue quotes, open and reduce-only
    /// flags, stress state, from `V12` the index it was last processed at, from `V21` any roll
    /// state, from `V60` any weekend gap, from `V112` any pre-open window, and from `V116` the trailing stops its
    /// peaks cover and the accounts holding a position in it, its peaks having a leaf of their own.
    pub state_hash: B256,
}

/// The JSON object a market's `state_hash` covers opens with its spec and its quotes, `{"spec":<spec>,"quotes":<quotes>,`,
/// and goes on with the members of `MarketTail`, which never leave all of them out (`MarketLeaf::rest_json`).
pub(crate) const REST_OPENING: &[u8] = b"{\"spec\":";
pub(crate) const REST_QUOTES: &[u8] = b",\"quotes\":";

/// What a market's `state_hash` covers, as one JSON object: its spec and quotes, then the rest (`MarketTail`).
#[cfg(test)]
#[derive(Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub(crate) struct MarketRest<'a> {
    pub(crate) spec: &'a crate::market::MarketSpec,
    pub(crate) quotes: &'a std::collections::BTreeMap<String, crate::price::SourceQuote>,
    #[serde(flatten)]
    pub(crate) tail: MarketTail<'a>,
}

/// What a market's `state_hash` covers after its spec and quotes.
#[derive(Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub(crate) struct MarketTail<'a> {
    open: bool,
    reduce_only: bool,
    stress: &'a StressState,
    /// Left out while `None`, as it is before `V12`, so earlier roots stand.
    #[serde(skip_serializing_if = "Option::is_none")]
    processed_index: &'a Option<Index>,
    /// Left out while `None`, as it is for every market before `V21`, so earlier roots stand.
    #[serde(skip_serializing_if = "Option::is_none")]
    futures: &'a Option<FuturesState>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    corporate_action_blocked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_split_at: &'a Option<Millis>,
    /// Left out while `None`, as it is for every market before `V60`, so earlier roots stand.
    #[serde(skip_serializing_if = "Option::is_none")]
    weekend: &'a Option<WeekendGap>,
    /// Left out while the market holds no trailing stop, as it does before `V96`, so earlier roots stand, and from
    /// `V116`, whose leaf of the market's peaks holds them (`merkle::peaks`).
    #[serde(skip_serializing_if = "Option::is_none")]
    trail_peaks: Option<&'a TrailPeaks>,
    /// From `V116`, the trailing stops the market's peaks cover. Left out while zero.
    #[serde(skip_serializing_if = "is_zero")]
    trail_stops: u32,
    /// From `V116`, the accounts holding a position in the market or, in a binary market, its contracts. Left out
    /// while zero.
    #[serde(skip_serializing_if = "is_zero")]
    holders: u32,
    /// Left out while zero, as it is before `V97`, so earlier roots stand.
    #[serde(skip_serializing_if = "Fixed::is_zero")]
    guaranteed_notional: Fixed,
    /// Left out while zero, as they are before `V107`, so earlier roots stand.
    #[serde(skip_serializing_if = "Fixed::is_zero")]
    binary_yes_paid: Fixed,
    #[serde(skip_serializing_if = "Fixed::is_zero")]
    binary_no_paid: Fixed,
    /// Left out while `None`, as it is for every market before `V112`, so earlier roots stand.
    #[serde(skip_serializing_if = "Option::is_none")]
    pre_open: &'a Option<PreOpen>,
}

/// The shape of the market leaf's JSON part, which its state hash commits, for the bounds test.
#[cfg(all(test, feature = "bounds"))]
pub(crate) fn market_rest_schema() -> schemars::Schema {
    schemars::schema_for!(MarketRest<'static>)
}

/// `json`, a value's JSON as given while unchanged, or else the JSON of the value `value` reads, which decodes it.
fn given_or<'a, T: Serialize + 'a>(json: Option<&'a [u8]>, value: impl FnOnce() -> &'a T) -> Cow<'a, [u8]> {
    // Engine state is maps, lists, strings, and integers, all of which serde_json encodes.
    json.map_or_else(|| serde_json::to_vec(value()).expect("engine state serialises").into(), Cow::Borrowed)
}

/// Whether a count is zero, for the encoding to leave it out.
fn is_zero(count: &u32) -> bool {
    *count == 0
}

impl MarketLeaf {
    /// The leaf of `market` under `version`: from `V116` its trailing-stop peaks are in a leaf of their own and its
    /// leaf counts its stops and holders.
    pub(crate) fn of(market: &MarketState, version: ProtocolVersion) -> Self {
        MarketLeaf {
            mark: market.mark,
            quote_currency: market.spec.quote_currency(),
            fx_mark: market.fx_mark,
            client_qty: market.client_qty,
            client_cost: market.client_cost,
            state_hash: keccak(&[&Self::rest_json(market, version).0]),
        }
    }

    /// The JSON of what `market`'s state hash covers under `version`, which a micro-step's witness gives in its place:
    /// its spec's and quotes' JSON, each as given while unchanged (`Lazy::json`), then the rest (`MarketTail`), with
    /// the lengths of the spec's and the quotes' JSON.
    pub(crate) fn rest_json(market: &MarketState, version: ProtocolVersion) -> (Vec<u8>, usize, usize) {
        // Engine state is maps, lists, strings, and integers, all of which serde_json encodes.
        let tail = serde_json::to_vec(&Self::tail(market, version)).expect("engine state serialises");
        let (spec, quotes) =
            (given_or(market.spec.json(), || &*market.spec), given_or(market.quotes.json(), || &*market.quotes));
        // The tail's members follow the quotes in the one object: its opening brace gives way to a comma.
        let json = [REST_OPENING, &spec, REST_QUOTES, &quotes, b",", &tail[1..]].concat();
        (json, spec.len(), quotes.len())
    }

    /// What `market`'s state hash covers after its spec under `version`.
    fn tail(market: &MarketState, version: ProtocolVersion) -> MarketTail<'_> {
        // `resting` indexes orders the order leaves hold, and the leaf holds the spec, quotes, mark and totals itself.
        let MarketState {
            spec: _,
            quotes: _,
            open,
            reduce_only,
            mark: _,
            fx_mark: _,
            client_qty: _,
            client_cost: _,
            stress,
            resting: _,
            processed_index,
            futures,
            corporate_action_blocked,
            last_split_at,
            weekend,
            trail_peaks,
            guaranteed_notional,
            binary_yes_paid,
            binary_no_paid,
            // The accounts the account leaves hold it, as the resting orders the order leaves do.
            binary_holders: _,
            pre_open,
            holders,
        } = market;
        let own_peaks = version >= ProtocolVersion::V116;
        MarketTail {
            open: *open,
            reduce_only: *reduce_only,
            stress,
            processed_index,
            futures,
            corporate_action_blocked: *corporate_action_blocked,
            last_split_at,
            weekend,
            trail_peaks: (!own_peaks && !trail_peaks.is_empty()).then_some(trail_peaks),
            trail_stops: if own_peaks { trail_peaks.held() } else { 0 },
            holders: if own_peaks { *holders } else { 0 },
            guaranteed_notional: *guaranteed_notional,
            binary_yes_paid: *binary_yes_paid,
            binary_no_paid: *binary_no_paid,
            pre_open,
        }
    }

    /// The leaf's value hash.
    pub fn value_hash(&self) -> B256 {
        let (quote_currency, fx_market) = match self.quote_currency {
            QuoteCurrency::Usd => (0, 0),
            QuoteCurrency::Eur { fx_market } => (1, fx_market),
            QuoteCurrency::Gbp { fx_market } => (2, fx_market),
            QuoteCurrency::Jpy { fx_market } => (3, fx_market),
        };
        let leaf = typed::MarketLeaf {
            marked: self.mark.is_some(),
            mark: self.mark.unwrap_or(Fixed::ZERO).raw(),
            quoteCurrency: quote_currency,
            fxMarket: fx_market,
            fxMarked: self.fx_mark.is_some(),
            fxMark: self.fx_mark.unwrap_or(Fixed::ZERO).raw(),
            clientQty: self.client_qty.raw(),
            clientCost: self.client_cost.raw(),
            stateHash: self.state_hash,
        };
        keccak(&[&leaf.abi_encode()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::Harness;

    /// `value`'s JSON.
    fn to_vec(value: &impl Serialize) -> Vec<u8> {
        serde_json::to_vec(value).expect("encodes")
    }

    #[test]
    fn the_spec_and_the_rest_spliced_are_the_json_of_the_two_as_one_object() {
        let h = Harness::fx();
        for version in [ProtocolVersion::V7, ProtocolVersion::LATEST] {
            for market in h.engine.markets.values() {
                let tail = MarketLeaf::tail(market, version);
                let whole = MarketRest { spec: &market.spec, quotes: &market.quotes, tail };
                let expected = serde_json::to_vec(&whole).expect("encodes");
                let (spec, quotes) = (to_vec(&*market.spec), to_vec(&*market.quotes));
                assert_eq!(MarketLeaf::rest_json(market, version), (expected.clone(), spec.len(), quotes.len()));
                let mut encoded = market.clone();
                let (spec_len, quotes_len) = (spec.len(), quotes.len());
                encoded.spec = crate::market::LazySpec::encoded(spec.into(), 0..spec_len, market.spec.quote_currency());
                encoded.quotes = crate::lazy::Lazy::encoded(quotes.into(), 0..quotes_len);
                assert_eq!(MarketLeaf::rest_json(&encoded, version).0, expected, "market {}", market.spec.id);
                assert!(!encoded.spec.is_decoded() && !encoded.quotes.is_decoded(), "the given JSON is spliced in");
            }
        }
    }
}
