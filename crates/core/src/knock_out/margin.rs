//! What a knock-out position can lose and what it would pay, and the quotes that price a market with its knock-outs.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::Fixed;
use crate::account::Account;
use crate::engine::Engine;
use crate::engine::MarketState;
use crate::event::{Event, Events};
use crate::execution::{Exec, Priced};
use crate::fixed::Rounding;
use crate::guaranteed_stop::NamedStop;
use crate::knock_out::KnockOutDirection;
use crate::price::SourceQuote;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId};

/// What a knock-out order would pay and hold back, as the trader sees it before placing it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct KnockOutPreview {
    /// The level the order names.
    pub level: Fixed,
    /// The premium the position the order leaves would pay if its level fired, in USD.
    pub premium: Fixed,
    /// The most the position can lose after the order, held back from free margin, in USD.
    pub margin: Fixed,
}

/// A knock-out position as its holder sees it: its level, what it pays if the level fires and what it can lose, in USD.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct KnockOutStanding {
    pub level: Fixed,
    /// The premium the position pays if its level fires, held back from free margin until then.
    pub premium: Fixed,
    pub margin: Fixed,
}

impl Engine {
    /// Stores a price command's `quotes` for `market` and, from `V103`, for each of its knock-out markets, which are
    /// priced by the same index, so the family's marks move in the one command, before any trigger or close-out acts
    /// on them: an account holding a market and its knock-out never sees one repriced while the other is stale.
    /// Returns the markets that stored them. A refusal is logged once, for `market`: its knock-out markets hold the
    /// same listing terms and sources, so they refuse what it does, and their refusals say nothing more.
    pub(crate) fn store_family_quotes(
        &mut self,
        market: MarketId,
        quotes: &[SourceQuote],
        events: &mut Events,
    ) -> Vec<MarketId> {
        if self.knock_out_spec(market).is_some() {
            let reason = "a knock-out market takes its underlying's quotes".into();
            events.push(Event::PricesRejected { market, reason });
            return Vec::new();
        }
        let mut stored = Vec::new();
        if self.store_sampled_quotes(market, quotes, events) {
            stored.push(market);
        }
        if self.protocol_version >= ProtocolVersion::V103 && !stored.is_empty() {
            let knock_outs: Vec<MarketId> = (self.markets.iter())
                .filter(|(_, m)| m.spec.knock_out().is_some_and(|k| k.underlying == market))
                .map(|(id, _)| *id)
                .collect();
            for id in knock_outs {
                if self.store_sampled_quotes(id, quotes, &mut Events::default()) {
                    stored.push(id);
                }
            }
        }
        stored
    }

    /// What a knock-out `exec`'s fill at `priced` would pay and hold back, for its preview: the premium the position
    /// it leaves would pay if its level fired and the most it can lose. `None` for an order that names no level or is
    /// not in a knock-out market.
    pub(crate) fn knock_out_preview(&self, exec: &Exec, priced: &Priced) -> Option<KnockOutPreview> {
        self.knock_out_spec(exec.market)?;
        let NamedStop { level, guaranteed: true } = exec.named_stop? else { return None };
        let sim = self.account_after(exec, priced);
        let qty = sim.positions.get(&exec.market)?.qty;
        // From `V102` the premium rate is recorded with the level: an add keeps the held one and a new level takes the
        // rate its distance sets, measured as the fill's write measures it.
        let held = self.accounts[&exec.account].levels.get(&exec.market).copied().unwrap_or_default();
        let rate = if held.guaranteed && held.stop_loss == Some(level) {
            held.premium_tenth_bps
        } else {
            let spec = self.markets[&exec.market].spec.guaranteed_stop()?;
            let (share, toxicity) = (self.best_price_share(exec.account), self.toxicity_add_on_bps(exec.account));
            let at = crate::account::Position { qty, entry: priced.price };
            let stress = self.markets[&exec.market].stress.level;
            let reference = self
                .closing_price_at(exec.account, exec.market, at, priced.mid, priced.fx, stress, share, toxicity)
                .ok()?;
            self.guaranteed_rate_tenth_bps(exec.market, spec, qty.is_positive(), level, reference)
        };
        let premium = self.guaranteed_premium(exec.market, qty, level, rate);
        Some(KnockOutPreview {
            level,
            premium,
            margin: self.knock_out_position_margin(&sim, exec.market).unwrap_or_default(),
        })
    }

    /// What `acct`'s knock-outs hold back from its free margin: for each, the most the position can lose, its
    /// units times the distance from its entry to its level, in USD rounded up, at the market's FX mark. It joins the
    /// premium reserve of its guaranteed stops in the initial requirement (`Engine::guaranteed_reserve`).
    pub(crate) fn knock_out_margin(&self, acct: &Account) -> Fixed {
        acct.levels
            .keys()
            .filter_map(|market| self.knock_out_position_margin(acct, *market))
            .fold(Fixed::ZERO, |total, margin| total + margin)
    }

    /// The most `acct`'s knock-out position in `market` can lose, as `knock_out_margin` counts it; `None` when the
    /// market is not a knock-out or the account holds no guaranteed level in it.
    pub(crate) fn knock_out_position_margin(&self, acct: &Account, market: MarketId) -> Option<Fixed> {
        self.knock_out_spec(market)?;
        let levels = acct.levels.get(&market).filter(|levels| levels.guaranteed)?;
        let pos = acct.positions.get(&market)?;
        let distance = (pos.entry - levels.stop_loss?).abs();
        let loss = pos.qty.abs().mul_rounded(distance, Rounding::Up);
        Some(self.markets[&market].usd_at_mark(loss, Rounding::Up))
    }

    /// The most leverage a new position in knock-out market `id` reaches at a tier whose margin floor is `floor_bps`:
    /// its level lies at least the larger of that floor, the minimum level distance and the guaranteed-stop distance
    /// from the price, and it holds back that loss, the premium and its own band. `None` for any other market, or
    /// before parameters are set.
    pub(crate) fn knock_out_max_leverage(&self, id: MarketId, market: &MarketState, floor_bps: i64) -> Option<Fixed> {
        self.knock_out_spec(id)?;
        let spec = market.spec.guaranteed_stop()?;
        self.params.as_ref()?;
        let distance =
            self.guaranteed_min_distance_bps(id, spec).max(market.spec.min_level_distance_bps().unwrap_or(0));
        let away = distance.max(floor_bps);
        let bear = self.knock_out_spec(id)?.direction == KnockOutDirection::Bear;
        // No level is offered where the nearest is beyond the maximum distance or a bear's bound of twice the price.
        let over = |max| away > max;
        if spec.max_distance_bps.is_some_and(|max| floor_bps > max)
            || self.guaranteed_max_distance_bps(id, spec).is_some_and(over)
            || away >= 10_000
        {
            return Some(Fixed::ZERO);
        }
        // The rate a level that far away is set at, from `V102` rising with its distance, on the notional at the
        // level, which is smaller than the opening notional for a bull and larger for a bear.
        let level = Fixed::from_int(if bear { 10_000 + away } else { 10_000 - away.min(9_999) });
        let reference = Fixed::from_int(10_000);
        let rate = self.guaranteed_rate_tenth_bps(id, spec, !bear, level, reference).unwrap_or(spec.premium_tenth_bps);
        let at_level = level.raw() / Fixed::from_int(1).raw();
        let premium = (i128::from(rate) * at_level + 99_999) / 100_000;
        let band = market.spec.margin_tiers().last().map_or(0, |tier| tier.bps);
        let held = away + i64::try_from(premium).ok()? + band;
        Some(Fixed::from_int(10_000).div_rounded(Fixed::from_int(held), Rounding::Down))
    }

    /// `market`'s direction from `V103`, `None` for a market that is not a knock-out.
    pub fn knock_out_direction(&self, market: MarketId) -> Option<KnockOutDirection> {
        self.knock_out_spec(market).map(|spec| spec.direction)
    }

    /// Each knock-out position `account` holds: its level, what it would pay if the level fired and the most it can
    /// lose.
    pub fn knock_out_standing(&self, account: AccountId) -> BTreeMap<MarketId, KnockOutStanding> {
        let Some(acct) = self.accounts.get(&account) else { return BTreeMap::new() };
        acct.levels
            .iter()
            .filter_map(|(market, levels)| {
                let margin = self.knock_out_position_margin(acct, *market)?;
                let level = levels.stop_loss?;
                let qty = acct.positions.get(market)?.qty;
                let premium = self.guaranteed_premium(*market, qty, level, levels.premium_tenth_bps);
                Some((*market, KnockOutStanding { level, premium, margin }))
            })
            .collect()
    }
}
