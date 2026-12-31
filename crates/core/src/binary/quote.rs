//! The live quote of a binary, and the marks it gives its markets.

use std::collections::BTreeMap;

use super::maths::ExpiryPricing;
use super::{BinaryParams, BinaryQuote, BinarySpec, BinaryUnderlying, FrozenModel, VolLevel, quote};
use crate::Fixed;
use crate::engine::Engine;
use crate::protocol::ProtocolVersion;
use crate::types::{MarketId, Millis};

impl Engine {
    /// The binary parameters in force, from `V107`.
    pub(crate) fn binary_params(&self) -> Option<&BinaryParams> {
        self.params.as_ref()?.binaries.as_ref().filter(|_| self.protocol_version >= ProtocolVersion::V107)
    }

    /// `market`'s binary terms, from `V107`, `None` for a market that is not one.
    pub(crate) fn binary_spec(&self, market: MarketId) -> Option<&BinarySpec> {
        self.markets.get(&market)?.spec.binary().filter(|_| self.protocol_version >= ProtocolVersion::V107)
    }

    /// The volatility level of `underlying` as the operator last set it, whether or not it still prices.
    pub fn binary_vol(&self, underlying: MarketId) -> Option<&VolLevel> {
        self.binaries.levels.get(&underlying).map(|level| &**level)
    }

    /// The underlyings an operator has set a volatility level for, in id order: from `V114` only those the parameters
    /// or a listed series still name.
    pub fn binary_vol_markets(&self) -> impl Iterator<Item = MarketId> + '_ {
        self.binaries.levels.keys().copied()
    }

    /// The index mid `underlying`'s binaries price from: the index the market was last processed at, which it
    /// holds only while it can deal.
    pub(crate) fn binary_spot(&self, underlying: MarketId) -> Option<Fixed> {
        self.markets.get(&underlying)?.processed_index.map(|index| index.mid)
    }

    /// Whether any binary is listed on `underlying`.
    pub(crate) fn lists_binaries(&self, underlying: MarketId) -> bool {
        self.markets.values().any(|m| m.spec.binary_underlying() == Some(underlying))
    }

    /// The model `underlying`'s binaries are quoted under now: what the parameters hold, or while they name none, the
    /// newest model a listed series froze.
    pub fn binary_model(&self, underlying: MarketId) -> Option<&BinaryUnderlying> {
        let named = self.binary_params().and_then(|params| params.underlying(underlying));
        named.or_else(|| {
            let mut frozen = self.binaries.models.values().filter(|model| model.underlying.market == underlying);
            frozen.next_back().map(|model| &model.underlying)
        })
    }

    /// The model the series of binary `market` is quoted under, frozen at its listing, `None` for a market that is not
    /// a binary or whose model is gone.
    pub fn binary_series_model(&self, market: MarketId) -> Option<&BinaryUnderlying> {
        let spec = self.binary_spec(market)?;
        self.binaries.models.get(&spec.model).map(|model| &model.underlying)
    }

    /// The models kept: those listed series are quoted under, and the parameters' own once a series has frozen them.
    pub fn binary_models(&self) -> impl Iterator<Item = &FrozenModel> {
        self.binaries.models.values()
    }

    /// The least and most a set of `underlying`'s volatility level may take now, `None` while the parameters or a
    /// listed series name no model of it.
    pub fn binary_vol_range(&self, underlying: MarketId) -> Option<(i64, i64)> {
        let model = self.binary_model(underlying)?;
        Some(
            self.binaries
                .levels
                .get(&underlying)
                .map_or((model.atm_vol_floor_bps, model.atm_vol_ceiling_bps), |level| level.range(model, self.now)),
        )
    }

    /// The model `market` is quoted under, frozen at its listing, and the volatility level set for its underlying,
    /// whether or not it still prices.
    fn binary_inputs(&self, spec: &BinarySpec) -> Result<(&FrozenModel, &VolLevel), String> {
        let model = self.binaries.models.get(&spec.model).ok_or("the series' model is gone")?;
        let level = self.binaries.levels.get(&spec.underlying).ok_or("no volatility level has been set")?;
        Ok((model, level))
    }

    /// The live quote of the binary `market`, at the sequenced time and the underlying's index.
    /// Error cases:
    /// - a market that is not a binary
    /// - no volatility level, or a stale one
    /// - an underlying with no index it can deal at
    /// - a quote the maths refuses: out of its domain or with a spread past the expiry's largest
    pub fn binary_quote(&self, market: MarketId) -> Result<BinaryQuote, String> {
        let spec = self.binary_spec(market).ok_or("not a binary market")?;
        let (model, level) = self.binary_inputs(spec)?;
        if !level.fresh(&model.underlying, self.now) {
            return Err("the volatility level is stale".into());
        }
        let spot = self.binary_spot(spec.underlying).ok_or("the underlying has no index")?;
        quote(
            &model.underlying,
            &spec.terms,
            model.price_tick_bps,
            spot,
            spec.strike,
            level.level_bps,
            self.now,
            spec.expiry_ms,
        )
        .map_err(|refusal| format!("no quote: {refusal:?}"))
    }

    /// From `V107`, marks every binary on `underlying` at its yes mid from the underlying's new index, the last
    /// volatility level set (stale or not: a mark follows the index whether or not the binary can be quoted) and
    /// the sequenced time. A binary with no model, level, index or mid keeps its mark, and one whose mark is
    /// unchanged is not written. Strikes of one expiry share the inputs that do not read the strike. Called
    /// whenever the underlying is marked and when its level is set.
    pub(crate) fn mark_binaries(&mut self, underlying: MarketId) {
        let (Some(level), Some(spot)) = (self.binaries.levels.get(&underlying), self.binary_spot(underlying)) else {
            return;
        };
        let mut pricings: BTreeMap<(u32, Millis, Millis), Option<ExpiryPricing<'_>>> = BTreeMap::new();
        let mut marks: Vec<(MarketId, Fixed)> = Vec::new();
        for (id, market) in self.markets.iter() {
            // Each market's binary underlying is read without decoding its spec. Only the binaries on `underlying`
            // are decoded.
            if market.spec.binary_underlying() != Some(underlying) {
                continue;
            }
            let Some(spec) = market.spec.binary() else { continue };
            let key = (spec.model, spec.expiry_ms, spec.terms.settlement_window_ms);
            let pricing = pricings.entry(key).or_insert_with(|| {
                let model = self.binaries.models.get(&spec.model)?;
                ExpiryPricing::new(
                    &model.underlying,
                    &spec.terms,
                    model.price_tick_bps,
                    level.level_bps,
                    self.now,
                    spec.expiry_ms,
                )
                .ok()
            });
            let Some(mid) = pricing.as_ref().and_then(|pricing| pricing.mid(spot, spec.strike).ok()) else { continue };
            if market.mark != Some(mid) {
                marks.push((*id, mid));
            }
        }
        for (id, mark) in marks {
            self.markets.get_mut(&id).expect("found above").mark = Some(mark);
        }
    }
}
