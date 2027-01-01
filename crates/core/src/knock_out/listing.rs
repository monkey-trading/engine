//! A knock-out market's listing.

use crate::engine::Engine;
use crate::listing_bounds::ListingNotice;
use crate::lodged::Lodged;
use crate::market::{MarketSpec, Tier};
use crate::merkle::Relaid;
use crate::protocol::ProtocolVersion;
use crate::types::MarketId;

/// Whether `knock_out` takes `underlying`'s terms: its schedule, price rules, quote currency, financing, futures
/// contracts, spread bands, minimum level distance, guaranteed-stop spec, which must be set, and sources.
fn takes_terms_of(knock_out: &MarketSpec, underlying: &MarketSpec) -> bool {
    knock_out.guaranteed_stop.is_some()
        && knock_out.schedule == underlying.schedule
        && knock_out.price_rules == underlying.price_rules
        && knock_out.quote_currency == underlying.quote_currency
        && knock_out.financing == underlying.financing
        && knock_out.contracts == underlying.contracts
        && knock_out.spread_tiers == underlying.spread_tiers
        && knock_out.min_level_distance_bps == underlying.min_level_distance_bps
        && knock_out.guaranteed_stop == underlying.guaranteed_stop
        && knock_out.sources == underlying.sources
}

impl Engine {
    /// Checks a listing, among the `batch` of listings applied together with it (itself alone for one market), that
    /// names a market a knock-out, or changes the underlying of one. A listing before `V103` may name the terms for
    /// the activation to take up. A knock-out market takes its underlying's schedule, price rules, quote currency,
    /// financing, futures contracts, spread bands, minimum level distance, guaranteed-stop spec and sources, a single
    /// margin band of one basis point and no weekend margin, and stays what it was listed as; an underlying's terms
    /// move only together with those of every knock-out market of it, in one relisting of them all.
    /// Error cases:
    /// - a listed market's knock-out terms changed
    /// - an underlying that is not listed, is itself a knock-out market or an option series, or is the market
    /// - a term that differs from the underlying's as the batch leaves it, or no guaranteed-stop spec
    /// - an underlying whose terms would part from those of a knock-out market the batch leaves listed
    pub(crate) fn check_knock_out_listing(&self, spec: &MarketSpec, batch: &[MarketSpec]) -> Result<(), String> {
        let as_listed = |id: MarketId| {
            batch.iter().find(|other| other.id == id).or_else(|| self.markets.get(&id).map(|market| &*market.spec))
        };
        if let Some(listed) = self.markets.get(&spec.id)
            && listed.spec.knock_out() != spec.knock_out
        {
            return Err("a listed market keeps its knock-out terms".into());
        }
        let Some(knock_out) = spec.knock_out else {
            let dependents =
                self.markets.iter().filter(|(_, m)| m.spec.knock_out().is_some_and(|k| k.underlying == spec.id));
            for (id, _) in dependents {
                if !as_listed(*id).is_some_and(|dependent| takes_terms_of(dependent, spec)) {
                    return Err(format!(
                        "market {id} is a knock-out of market {}: relist them together, with the same terms",
                        spec.id
                    ));
                }
            }
            return Ok(());
        };
        if knock_out.underlying == spec.id {
            return Err("a knock-out market is not its own underlying".into());
        }
        let underlying = as_listed(knock_out.underlying).ok_or("a knock-out market's underlying is not listed")?;
        if underlying.knock_out.is_some() || underlying.option.is_some() {
            return Err("a knock-out market's underlying is neither a knock-out market nor an option series".into());
        }
        if underlying.binary.is_some() {
            return Err("a knock-out market's underlying is not a binary".into());
        }
        if !takes_terms_of(spec, underlying) {
            // From `V122` its terms name its sources too; the reason before it stays as the logs then carry it.
            let terms = if self.protocol_version >= ProtocolVersion::V122 {
                "minimum level distance, guaranteed-stop terms and sources"
            } else {
                "minimum level distance and guaranteed-stop terms"
            };
            return Err(format!(
                "a knock-out market takes its underlying's schedule, price rules, quote currency, financing, \
                 contracts, spread bands, {terms}"
            ));
        }
        if spec.margin_tiers != [Tier { up_to: None, bps: 1 }] || spec.weekend_margin_bps != 0 {
            return Err("a knock-out market has one margin band of 1 bp and no weekend margin".into());
        }
        Ok(())
    }

    /// On an activation carrying the log to `V103` from before it, which walks every listed market: gives market `id`,
    /// if it is a knock-out market listed before it, its underlying's futures state and quotes, as a knock-out listed
    /// after it starts with, since before it no quote reached the knock-out market and its underlying may have rolled
    /// since it was listed.
    pub(crate) fn start_knock_out(&mut self, id: MarketId) {
        let Some(underlying) = self.markets[&id].spec.knock_out().map(|knock_out| knock_out.underlying) else { return };
        let Some((futures, quotes, mark, stress)) = (self.markets.get(&underlying))
            .map(|market| (market.futures.clone(), market.quotes.clone(), market.mark, market.stress.clone()))
        else {
            return;
        };
        let market = self.markets.get_mut(&id).expect("the walk takes a listed market");
        // Its operator floor stays its own; the underlying's reaches it by `floor_held_for`.
        let own = (market.stress.floor, market.stress.floor_set_at);
        (market.futures, market.quotes, market.mark, market.stress) = (futures, quotes.into(), mark, stress);
        (market.stress.floor, market.stress.floor_set_at) = own;
    }

    /// The knock-out markets listed of `underlying`, from `V103`.
    pub(crate) fn knock_outs_of(&self, underlying: MarketId) -> Vec<MarketId> {
        if self.protocol_version < ProtocolVersion::V103 {
            return Vec::new();
        }
        let of =
            |market: &crate::engine::MarketState| market.spec.knock_out().is_some_and(|k| k.underlying == underlying);
        self.markets.iter().filter(|(_, market)| of(market)).map(|(id, _)| *id).collect()
    }

    /// Records the notice pending for `market` for each knock-out market of it too, without the margin bands and
    /// weekend margin a knock-out market keeps its own: an operator's notice for an underlying moves its knock-out
    /// markets' terms with it (`Engine::knock_out_family`).
    pub(crate) fn copy_notice_to_knock_outs(&mut self, market: MarketId) {
        let Some(notice) = self.operator_bounds.markups.get(&market).map(|notice| (**notice).clone()) else { return };
        for id in self.knock_outs_of(market) {
            let copy = ListingNotice { margin_tiers: None, weekend_margin_bps: None, ..notice.clone() };
            if !copy.names_nothing() {
                self.operator_bounds.markups.insert(id, Lodged::new(copy));
                self.record_relaid(Relaid::MarketBounds(id));
            }
        }
    }

    /// `spec`, an underlying's relisting, with each of its listed knock-out markets as its terms leave them, when
    /// they differ from what is listed: the listings to apply together, `spec` first. `None` when `spec` is no
    /// underlying of a listed knock-out market or leaves them as they are.
    pub(crate) fn knock_out_family(&self, spec: &MarketSpec) -> Option<Vec<MarketSpec>> {
        if spec.knock_out.is_some() {
            return None;
        }
        let moved: Vec<MarketSpec> = self
            .knock_outs_of(spec.id)
            .into_iter()
            .map(|id| {
                let listed = &self.markets[&id].spec;
                MarketSpec {
                    schedule: spec.schedule.clone(),
                    price_rules: spec.price_rules,
                    quote_currency: spec.quote_currency,
                    financing: spec.financing.clone(),
                    contracts: spec.contracts.clone(),
                    spread_tiers: spec.spread_tiers.clone(),
                    min_level_distance_bps: spec.min_level_distance_bps,
                    guaranteed_stop: spec.guaranteed_stop,
                    sources: spec.sources.clone(),
                    ..(**listed).clone()
                }
            })
            .filter(|moved| *moved != *self.markets[&moved.id].spec)
            .collect();
        (!moved.is_empty()).then(|| std::iter::once(spec.clone()).chain(moved).collect())
    }
}
