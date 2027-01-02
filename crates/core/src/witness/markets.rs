//! The markets a witness gives, apart from the engine's encoding: each market's leaf as its fields, its trailing-stop
//! peaks where the witness gives them, and the JSON its leaf's state hash covers (`MarketLeaf::rest_json`) with the
//! lengths of the spec's and the quotes' JSON that open it. A step hashes that JSON for the leaf and rebuilds the
//! market from it, keeping the spec and quotes as the JSON they were given in until a unit reads them (`Lazy`), so a
//! market a unit does not read costs a hash and the decoding of what follows its quotes.
//!
//! The given lengths cannot split the JSON so that a part a unit reads is not what the leaf commits. What follows the
//! quotes must decode, with an opening brace in place of the comma before it, as one object of every member that
//! follows them and nothing else, ending where the JSON ends: a split inside a member leaves that object unbalanced,
//! its closing braces more than its opening; one inside a string leaves it in a string at its end, as the quotes from
//! a string's last byte on pair off one short; and one at another member leaves out `open`, the first that follows the
//! quotes, or holds `quotes`. The spec and the quotes then each decode only when exactly what the leaf commits, as a
//! JSON value has one end. A unit that decodes one that does not ends the step with no claim.
//!
//! A unit may read some of a spec's members without decoding the rest. Each such read gives the spec's own member,
//! wherever the given length ends the spec, or ends the step. The unit therefore gives the honest claim or no claim
//! (`market/lazy/members.rs`).
//!
//! The bytes: a count, then for each market in increasing id its id, mark, FX mark, client quantity and cost, quote
//! currency, peaks, the lengths of its spec's and quotes' JSON and its JSON, the integers little-endian, an absent
//! mark or peaks a zero flag, and a length before the peaks' JSON and the market's.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::Arc;

use alloy_primitives::B256;
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::Fixed;
use crate::engine::{Engine, MarketState, StressState};
use crate::futures::FuturesState;
use crate::lazy::{Lazy, Shared};
use crate::levels::TrailPeaks;
use crate::market::{LazySpec, QuoteCurrency};
use crate::merkle::{MarketLeaf, REST_OPENING, REST_QUOTES, keccak, market_key};
use crate::pre_open::PreOpen;
use crate::price::Index;
use crate::protocol::ProtocolVersion;
use crate::types::{MarketId, Millis};
use crate::weekend::WeekendGap;
use crate::witness::WitnessError;

/// What a market's state hash covers after its spec and quotes in protocol version `V116` and later (`MarketTail`). Its
/// futures state is an `F`, which is `Futures` as the JSON gives it, or `FuturesState` once read.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, bound(deserialize = "F: Deserialize<'de>"))]
struct Tail<F> {
    open: bool,
    reduce_only: bool,
    stress: StressState,
    #[serde(default)]
    processed_index: Option<Index>,
    #[serde(default)]
    futures: Option<F>,
    #[serde(default)]
    corporate_action_blocked: bool,
    #[serde(default)]
    last_split_at: Option<Millis>,
    #[serde(default)]
    weekend: Option<WeekendGap>,
    #[serde(default)]
    trail_stops: u32,
    #[serde(default)]
    holders: u32,
    #[serde(default)]
    guaranteed_notional: Fixed,
    #[serde(default)]
    binary_yes_paid: Fixed,
    #[serde(default)]
    binary_no_paid: Fixed,
    #[serde(default)]
    pre_open: Option<PreOpen>,
}

/// A market's futures state as `FuturesState` decodes it, but for its next contract's quotes. It stores those quotes as
/// their JSON. They are then read without a JSON parser where they have the shape that `canonical::quotes` accepts.
#[derive(Deserialize)]
struct Futures<'a> {
    contract: String,
    adjustment: Fixed,
    #[serde(borrow)]
    next_quotes: &'a RawValue,
    #[serde(default)]
    gap: Option<Fixed>,
    #[serde(default)]
    front_unpriced_since: Option<Millis>,
}

impl Tail<Futures<'_>> {
    /// Returns the tail with its futures state read (`Futures::state`).
    /// Error cases:
    /// - next contract's quotes that do not decode
    fn read(self) -> Result<Tail<FuturesState>, WitnessError> {
        let Tail {
            open,
            reduce_only,
            stress,
            processed_index,
            futures,
            corporate_action_blocked,
            last_split_at,
            weekend,
            trail_stops,
            holders,
            guaranteed_notional,
            binary_yes_paid,
            binary_no_paid,
            pre_open,
        } = self;
        Ok(Tail {
            open,
            reduce_only,
            stress,
            processed_index,
            futures: futures.map(Futures::state).transpose()?,
            corporate_action_blocked,
            last_split_at,
            weekend,
            trail_stops,
            holders,
            guaranteed_notional,
            binary_yes_paid,
            binary_no_paid,
            pre_open,
        })
    }
}

impl Futures<'_> {
    /// Returns the futures state, with the next contract's quotes read from their JSON.
    /// Error cases:
    /// - quotes that do not decode
    fn state(self) -> Result<FuturesState, WitnessError> {
        let json = self.next_quotes.get().as_bytes();
        let next_quotes = crate::canonical::quotes(json)
            .map_or_else(|| serde_json::from_slice(json).map_err(|e| WitnessError::Malformed(e.to_string())), Ok)?;
        let Futures { contract, adjustment, gap, front_unpriced_since, .. } = self;
        Ok(FuturesState { contract, adjustment, next_quotes, gap, front_unpriced_since })
    }
}

/// The markets a witness gives and their leaves' value hashes, by key.
pub(super) struct GivenMarkets {
    pub(super) markets: BTreeMap<MarketId, MarketState>,
    pub(super) leaves: BTreeMap<B256, B256>,
}

/// Reads a section's parts in order.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    /// The next `N` bytes.
    /// Error cases:
    /// - fewer than `N` bytes left
    fn array<const N: usize>(&mut self) -> Result<[u8; N], WitnessError> {
        let bytes = self.take(N)?;
        Ok(bytes.try_into().expect("N bytes"))
    }

    /// The next `len` bytes.
    /// Error cases:
    /// - fewer than `len` bytes left
    fn take(&mut self, len: usize) -> Result<&'a [u8], WitnessError> {
        let end = self.at.checked_add(len).filter(|end| *end <= self.bytes.len());
        let end = end.ok_or_else(|| malformed("the markets end early"))?;
        let taken = &self.bytes[self.at..end];
        self.at = end;
        Ok(taken)
    }

    /// Moves past the next `len` bytes.
    /// Error cases:
    /// - fewer than `len` bytes left
    fn skip(&mut self, len: usize) -> Result<(), WitnessError> {
        self.take(len).map(drop)
    }

    /// The next little-endian `u64`.
    /// Error cases:
    /// - fewer than eight bytes left
    fn u64(&mut self) -> Result<u64, WitnessError> {
        self.array().map(u64::from_le_bytes)
    }

    /// The next amount, its raw little-endian `i128`.
    /// Error cases:
    /// - fewer than sixteen bytes left
    fn fixed(&mut self) -> Result<Fixed, WitnessError> {
        self.array().map(|raw| Fixed::from_raw(i128::from_le_bytes(raw)))
    }

    /// The next optional amount: a flag, then the amount, zero when absent.
    /// Error cases:
    /// - fewer than seventeen bytes left, a flag other than 0 or 1, or an absent amount that is not zero
    fn option(&mut self) -> Result<Option<Fixed>, WitnessError> {
        let [flag] = self.array()?;
        let value = self.fixed()?;
        match flag {
            0 if value == Fixed::ZERO => Ok(None),
            1 => Ok(Some(value)),
            _ => Err(malformed("an optional amount")),
        }
    }

    /// The next part: a little-endian `u64` length, then that many bytes.
    /// Error cases:
    /// - a length running past the bytes
    fn part(&mut self) -> Result<&'a [u8], WitnessError> {
        let len = usize::try_from(self.u64()?).map_err(|_| malformed("a part's length"))?;
        self.take(len)
    }
}

/// The markets of `engine` that `markets` names as a witness gives them, each with its peaks if `peaks` names it, and
/// otherwise the count of stops they cover.
pub(super) fn encode(engine: &Engine, markets: &BTreeSet<MarketId>, peaks: &BTreeSet<MarketId>) -> Vec<u8> {
    let given = markets.iter().filter_map(|id| (*engine.markets).get_key_value(id));
    encode_markets(given, engine.protocol_version, peaks)
}

/// `markets` as a witness gives them under `version`, each with its peaks if `peaks` names it.
pub(super) fn encode_markets<'a>(
    markets: impl IntoIterator<Item = (&'a MarketId, &'a MarketState)>,
    version: ProtocolVersion,
    peaks: &BTreeSet<MarketId>,
) -> Vec<u8> {
    let markets: Vec<_> = markets.into_iter().collect();
    let mut out = Vec::new();
    out.extend_from_slice(&(markets.len() as u64).to_le_bytes());
    for (id, market) in markets {
        let leaf = MarketLeaf::of(market, version);
        out.extend_from_slice(&id.to_le_bytes());
        for value in [leaf.mark, leaf.fx_mark] {
            out.push(u8::from(value.is_some()));
            out.extend_from_slice(&value.unwrap_or(Fixed::ZERO).raw().to_le_bytes());
        }
        out.extend_from_slice(&leaf.client_qty.raw().to_le_bytes());
        out.extend_from_slice(&leaf.client_cost.raw().to_le_bytes());
        let (tag, fx_market) = currency_parts(leaf.quote_currency);
        out.push(tag);
        out.extend_from_slice(&fx_market.to_le_bytes());
        if peaks.contains(id) {
            out.push(1);
            // Peaks are maps of integers and prices.
            put(&mut out, &serde_json::to_vec(&market.trail_peaks).expect("peaks encode"));
        } else {
            out.push(0);
        }
        let (json, spec, quotes) = MarketLeaf::rest_json(market, version);
        out.extend_from_slice(&(spec as u64).to_le_bytes());
        out.extend_from_slice(&(quotes as u64).to_le_bytes());
        put(&mut out, &json);
    }
    out
}

/// The markets `bytes` give, each with its spec still encoded, and each one's leaf hash.
/// Error cases:
/// - bytes that are not a section's encoding, or that run past it
/// - markets out of increasing id order, a quote currency that does not decode, a market's JSON that does not split
///   at its spec and quotes or whose members after them do not decode, or given peaks that cover a count of stops
///   other than the one the market's JSON names; a spec or quotes that do not decode end the step only once a unit
///   reads them
pub(super) fn decode(section: &Shared) -> Result<GivenMarkets, WitnessError> {
    let (buffer, offset) = section.buffer();
    let mut reader = Reader { bytes: &section[..], at: 0 };
    let count = reader.u64()?;
    let (mut markets, mut leaves) = (BTreeMap::new(), BTreeMap::new());
    let mut last: Option<MarketId> = None;
    for _ in 0..count {
        let id = MarketId::from_le_bytes(reader.array()?);
        if last.is_some_and(|last| last >= id) {
            return Err(malformed("markets out of order"));
        }
        last = Some(id);
        let mark = reader.option()?;
        let fx_mark = reader.option()?;
        let client_qty = reader.fixed()?;
        let client_cost = reader.fixed()?;
        let [tag] = reader.array()?;
        let quote_currency = currency(tag, MarketId::from_le_bytes(reader.array()?))?;
        let peaks = match reader.array()? {
            [0] => None,
            [1] => Some(reader.part()?),
            _ => return Err(malformed("a peaks flag")),
        };
        let spec_len = usize::try_from(reader.u64()?).map_err(|_| malformed("a spec's length"))?;
        let quotes_len = usize::try_from(reader.u64()?).map_err(|_| malformed("the quotes' length"))?;
        let json = reader.part()?;
        let named = |e: WitnessError| match e {
            WitnessError::Malformed(reason) => WitnessError::Malformed(format!("market {id}: {reason}")),
            other => other,
        };
        let (spec, quotes, rest) = split(json, spec_len, quotes_len).map_err(named)?;
        // The spec and quotes store their JSON as ranges of the buffer that holds the section, which they share.
        let at = offset + reader.at - json.len();
        let (spec, quotes) = (at + spec.start..at + spec.end, at + quotes.start..at + quotes.end);
        let trail_peaks = match peaks {
            None => TrailPeaks::counting(rest.trail_stops),
            Some(peaks) => {
                let peaks: TrailPeaks =
                    serde_json::from_slice(peaks).map_err(|e| named(WitnessError::Malformed(e.to_string())))?;
                if peaks.held() != rest.trail_stops {
                    return Err(named(malformed("peaks covering other stops than the market's")));
                }
                peaks
            }
        };
        let leaf = MarketLeaf { mark, quote_currency, fx_mark, client_qty, client_cost, state_hash: keccak(&[json]) };
        leaves.insert(market_key(id), leaf.value_hash());
        let market = MarketState {
            spec: LazySpec::encoded(Arc::clone(buffer), spec, quote_currency),
            quotes: Lazy::encoded_read(Arc::clone(buffer), quotes, crate::canonical::quotes),
            open: rest.open,
            reduce_only: rest.reduce_only,
            mark,
            fx_mark,
            client_qty,
            client_cost,
            stress: rest.stress,
            // The step rebuilds the market's indexes from the accounts it gives (`Engine::rebuild_resting`).
            resting: BTreeMap::new(),
            processed_index: rest.processed_index,
            futures: rest.futures,
            corporate_action_blocked: rest.corporate_action_blocked,
            last_split_at: rest.last_split_at,
            weekend: rest.weekend,
            trail_peaks,
            guaranteed_notional: rest.guaranteed_notional,
            binary_yes_paid: rest.binary_yes_paid,
            binary_no_paid: rest.binary_no_paid,
            binary_holders: BTreeSet::new(),
            pre_open: rest.pre_open,
            holders: rest.holders,
        };
        markets.insert(id, market);
    }
    if reader.at != section.len() {
        return Err(malformed("bytes past the markets"));
    }
    Ok(GivenMarkets { markets, leaves })
}

/// Where a market's spec and quotes lie in its JSON, and what follows them, decoded.
type Split = (Range<usize>, Range<usize>, Tail<FuturesState>);

/// A market's JSON as the places in it of its spec's, the `spec_len` bytes after `{"spec":`, and its quotes', the
/// `quotes_len` bytes after the spec's and `,"quotes":`, and what follows them, decoded.
/// Error cases:
/// - JSON that does not open with the spec and quotes, no comma where its quotes end, or what follows them does not
///   decode
fn split(json: &[u8], spec_len: usize, quotes_len: usize) -> Result<Split, WitnessError> {
    let spec_end = REST_OPENING.len().checked_add(spec_len);
    let quotes_at = spec_end.and_then(|end| end.checked_add(REST_QUOTES.len()));
    let after = quotes_at.and_then(|at| at.checked_add(quotes_len)).filter(|after| *after < json.len());
    let (Some(spec_end), Some(quotes_at), Some(after)) = (spec_end, quotes_at, after) else {
        return Err(malformed("a market's JSON shorter than its spec and quotes"));
    };
    if !json.starts_with(REST_OPENING) || &json[spec_end..quotes_at] != REST_QUOTES || json[after] != b',' {
        return Err(malformed("a market's JSON that does not open with its spec and quotes"));
    }
    let mut tail = json[after..].to_vec();
    tail[0] = b'{';
    let tail: Tail<Futures<'_>> = serde_json::from_slice(&tail).map_err(|e| WitnessError::Malformed(e.to_string()))?;
    Ok((REST_OPENING.len()..spec_end, quotes_at..after, tail.read()?))
}

/// The ids of the markets `bytes` give, for the tests that leave each one out.
pub(super) fn ids(bytes: &[u8]) -> Vec<MarketId> {
    spans(bytes).map(|spans| spans.into_iter().map(|(id, _)| id).collect()).unwrap_or_default()
}

/// The section `bytes` encode with the market `id` left out, or `None` when it gives no such market.
pub(super) fn without(bytes: &[u8], id: MarketId) -> Option<Vec<u8>> {
    let spans = spans(bytes)?;
    let kept: Vec<&(MarketId, Range<usize>)> = spans.iter().filter(|(held, _)| *held != id).collect();
    (kept.len() < spans.len()).then(|| {
        let mut out = (kept.len() as u64).to_le_bytes().to_vec();
        kept.iter().for_each(|(_, span)| out.extend_from_slice(&bytes[span.clone()]));
        out
    })
}

/// Each market's id and the span of its bytes, or `None` for bytes that are not a section's encoding.
fn spans(bytes: &[u8]) -> Option<Vec<(MarketId, Range<usize>)>> {
    let mut reader = Reader { bytes, at: 0 };
    let count = reader.u64().ok()?;
    let mut out = Vec::new();
    for _ in 0..count {
        let start = reader.at;
        let id = MarketId::from_le_bytes(reader.array().ok()?);
        // The mark and FX mark, each a flag and 16 bytes, the totals, and the quote currency.
        reader.skip(2 * 17 + 2 * 16 + 5).ok()?;
        if reader.array::<1>().ok()? == [1] {
            reader.part().ok()?;
        }
        reader.skip(16).ok()?;
        reader.part().ok()?;
        out.push((id, start..reader.at));
    }
    Some(out)
}

/// `quote_currency` as a tag and its FX market, as the market leaf hashes it.
fn currency_parts(quote_currency: QuoteCurrency) -> (u8, MarketId) {
    match quote_currency {
        QuoteCurrency::Usd => (0, 0),
        QuoteCurrency::Eur { fx_market } => (1, fx_market),
        QuoteCurrency::Gbp { fx_market } => (2, fx_market),
        QuoteCurrency::Jpy { fx_market } => (3, fx_market),
    }
}

/// The quote currency of a tag and FX market.
/// Error cases:
/// - a tag no currency has, or an FX market beside USD
fn currency(tag: u8, fx_market: MarketId) -> Result<QuoteCurrency, WitnessError> {
    Ok(match (tag, fx_market) {
        (0, 0) => QuoteCurrency::Usd,
        (1, fx_market) => QuoteCurrency::Eur { fx_market },
        (2, fx_market) => QuoteCurrency::Gbp { fx_market },
        (3, fx_market) => QuoteCurrency::Jpy { fx_market },
        _ => return Err(malformed("a quote currency")),
    })
}

/// Writes `part` after its length.
fn put(out: &mut Vec<u8>, part: &[u8]) {
    out.extend_from_slice(&(part.len() as u64).to_le_bytes());
    out.extend_from_slice(part);
}

/// A malformed section's refusal.
fn malformed(what: &str) -> WitnessError {
    WitnessError::Malformed(what.to_owned())
}

#[cfg(test)]
mod tests;
