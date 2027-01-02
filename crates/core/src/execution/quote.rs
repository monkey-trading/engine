//! Read-only quotes: the price a fill would get, from the same pricing and risk checks a fill uses, and
//! an order's preview, which adds what the fill leaves the account at.

use std::cell::RefCell;
use std::collections::BTreeMap;

use serde::Serialize;

use crate::Fixed;
use crate::command::{OrderKind, OrderRequest};
use crate::engine::Engine;
use crate::event::Reject;
use crate::execution::multi::check_shape;
use crate::execution::risk::LegFill;
use crate::execution::{Exec, HouseTotals, PriceGuard, Priced};
use crate::guaranteed_stop::NamedStop;
use crate::knock_out::KnockOutPreview;
use crate::protocol::ProtocolVersion;
use crate::spread_tier::SpreadTier;
use crate::types::{AccountId, MarketId, Millis, Side};
use crate::volume_tier::{AccountBands, VolumeTier};

mod wait;
pub use wait::ReopeningWait;

/// What a market order of the quoted size would pay now, were it sequenced next with nothing moved.
#[derive(Clone, Debug, PartialEq)]
pub struct Quote {
    /// The average price per unit of the whole order, spread included.
    pub price: Fixed,
    /// The index mid the price is made from.
    pub mid: Fixed,
    /// The spread in the price, in whole basis points of the mid, truncated; `price` minus `mid` is
    /// exact.
    pub spread_bps: i64,
    /// Whether the order grows the account's absolute position in the market.
    pub increases: bool,
    /// Why a fill at this size would still be declined, once it passes pricing: not enough margin, or no
    /// house capacity, for the risk it adds; from `V84`, while a grid applies, not enough margin for the
    /// requirement an ordinary order that only reduces raises (#913, D7), which a close-all entry never
    /// meets. `None` when it would fill.
    pub declined: Option<Reject>,
}

/// What a market order of an exact size would do now, were it sequenced next with nothing moved: its fill,
/// what the fill leaves the account at, and why it would be refused.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OrderPreview {
    /// The fill, once the order prices; `None` when pricing refuses it (`refused` says why) or it waits.
    pub fill: Option<PreviewFill>,
    /// The account's equity after the fill, its market at the fill's index and every other at its mark;
    /// with no fill, at its marks now.
    pub equity: Fixed,
    /// The initial requirement after the fill (`MarginStanding::initial_margin`), valued as `equity` is.
    pub initial_margin: Fixed,
    /// The close-out level of the requirement its close-out reads after the fill, valued as `equity` is.
    pub maintenance_margin: Fixed,
    /// Why the order would be refused: by pricing, for margin or for house capacity; `None` when it would
    /// fill, or when it would wait for its market's reopening and be accepted.
    pub refused: Option<Reject>,
    /// From `V112`, set while the market's pre-open window takes the order to wait for its reopening price: there is
    /// no `fill`, and `equity` and the margins are the account's now. `refused` says whether the waiting order would
    /// be rejected. Absent when the order does not wait.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waits_for_reopening: Option<ReopeningWait>,
    /// From `V103`, a knock-out order's premium, margin and level; absent for any other order.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub knock_out: Option<KnockOutPreview>,
}

/// What a multi-leg order of exact legs would do now, were it sequenced next with nothing moved: each leg's
/// fill priced against the state as it stands, what all the fills leave the account at, and why the order
/// would be refused. A leg after the first is priced before the legs ahead of it have moved the market's
/// stress level or the house's exposure, which the order itself sees, so near a house cap or a slippage bound
/// the preview can pass a leg the order refuses, or refuse one the order fills, as when an earlier leg frees
/// the capacity a later one needs.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MultiPreview {
    /// The legs that price, in the order's list order, up to the leg that is refused.
    pub legs: Vec<MultiPreviewLeg>,
    /// The account's equity after every leg, each leg's market at its fill's index and every other at its
    /// mark; with a refused leg, at its marks now.
    pub equity: Fixed,
    /// The initial requirement after every leg, valued as `equity` is.
    pub initial_margin: Fixed,
    /// The close-out level of the requirement its close-out reads after every leg, valued as `equity` is.
    pub maintenance_margin: Fixed,
    /// Why the order would be refused, with the list index of the leg whose refusal it is, or `None` when it
    /// is the order's own (its shape, or the margin on what all the legs leave); `None` when it would fill.
    pub refused: Option<MultiRefusal>,
}

/// A leg of a multi-leg order's preview that prices.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MultiPreviewLeg {
    pub market: MarketId,
    pub side: Side,
    pub fill: PreviewFill,
}

/// Why a multi-leg order would be refused.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MultiRefusal {
    /// The list index of the leg refused; `None` for the order as a whole.
    pub leg: Option<u32>,
    pub reason: Reject,
}

/// The fill an order preview prices.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PreviewFill {
    /// The quantity that fills: the order's, or for a reduce-only order at most the position's.
    pub qty: Fixed,
    /// The average price per unit, spread included.
    pub price: Fixed,
    /// The index mid the price is made from.
    pub mid: Fixed,
    /// The spread in the price, in whole basis points of the mid, truncated.
    pub spread_bps: i64,
    /// Whether the order grows the account's absolute position in the market.
    pub increases: bool,
}

impl PreviewFill {
    /// The fill a preview shows for the priced fill `priced`.
    fn of(priced: &Priced) -> Self {
        Self {
            qty: priced.qty,
            price: priced.price,
            mid: priced.mid,
            spread_bps: priced.spread_bps,
            increases: priced.increases,
        }
    }
}

/// Quotes over one state of the engine, which compute the house totals once however many orders
/// they price, and each account's volume tier once however many of its orders.
pub struct Quoter<'a> {
    engine: &'a Engine,
    house: HouseTotals,
    tiers: RefCell<BTreeMap<AccountId, Option<&'a VolumeTier>>>,
}

impl Engine {
    /// The time each `Event::Fill` of the last command was booked at, in the events' order: the command's stamp, or,
    /// for a fill booked while the engine walks a boundary the command is later than (a rollover, a weekend gap's
    /// start, a corporate action), that boundary's time, from which the engine schedules the fill's markout. Derived
    /// output, which the log does not carry and no root covers.
    pub fn fill_times(&self) -> &[Millis] {
        &self.fill_times
    }

    /// A [`Quoter`] over the engine as it is now.
    pub fn quoter(&self) -> Quoter<'_> {
        Quoter { engine: self, house: HouseTotals::of(self), tiers: RefCell::new(BTreeMap::new()) }
    }

    /// `Quoter::quote` over the engine as it is now, for a single order.
    pub fn quote(&self, account: AccountId, market: MarketId, side: Side, qty: Fixed) -> Result<Quote, Reject> {
        self.quoter().quote(account, market, side, qty)
    }

    /// `Quoter::preview` over the engine as it is now, for a single order.
    pub fn preview_order(
        &self,
        account: AccountId,
        market: MarketId,
        side: Side,
        qty: Fixed,
        reduce_only: bool,
    ) -> Option<OrderPreview> {
        self.quoter().preview(account, market, side, qty, reduce_only)
    }

    /// `Quoter::preview_at` over the engine as it is now, for a knock-out order naming `level`.
    pub fn preview_knock_out(
        &self,
        account: AccountId,
        market: MarketId,
        side: Side,
        qty: Fixed,
        level: Option<Fixed>,
    ) -> Option<OrderPreview> {
        self.quoter().preview_at(account, market, side, qty, false, level)
    }
}

impl Engine {
    /// `Quoter::preview_multi` over the engine as it is now, for one multi-leg order.
    pub fn preview_multi_order(
        &self,
        account: AccountId,
        legs: &[(MarketId, Side, Fixed)],
        reduce_only: bool,
    ) -> Option<MultiPreview> {
        self.quoter().preview_multi(account, legs, reduce_only)
    }
}

impl Quoter<'_> {
    /// `tiers`, a market's spread bands, as `account` pays them: from `V59` with the first band ending
    /// at its tier's share of the first bound, read once per quoter, and as listed before it.
    pub fn account_bands<'b>(&self, account: AccountId, tiers: &'b [SpreadTier]) -> AccountBands<'b> {
        AccountBands::at(tiers, self.tier(account).map(|tier| tier.best_price_share_bps))
    }

    /// The tier of the table in force `account` trades at, read once per quoter.
    fn tier(&self, account: AccountId) -> Option<&VolumeTier> {
        *self.tiers.borrow_mut().entry(account).or_insert_with(|| self.engine.tier_in_force(account))
    }

    /// Prices a market order for `account` as `execute` would, without changing anything: the same
    /// `price` and, for an order that adds risk, the same margin and house exposure checks, and from `V84`
    /// for one that only reduces the check of the requirement it raises (`Engine::check_close`), with no
    /// slippage guard. It reads the market's stored open flag and stress level, which every sequenced
    /// command leaves current, so a fill after more time has passed can only pay the same or less
    /// stress, and no more than this price unless the index, house exposure, or the account moved.
    /// Access screening is not part of it. A fill's cost rounds up to a unit before it is divided by
    /// the order's size, so within a spread tier a smaller order can price up to a unit of cost per
    /// unit of size above a larger one; at an order of a cent's notional that is about a thousandth of
    /// a basis point, and a slippage bound of a basis point covers it.
    /// Error cases:
    /// - protocol parameters are not set yet, or the market is unknown
    /// - `qty` at or below zero or above `Fixed::MAX_INPUT`
    /// - the account has never been credited
    /// - the market is closed, or has no valid index, or its FX market has no price
    /// - new risk in a reduce-only market, or below the market's minimum order notional
    /// - a spread at this size that reaches the price itself
    pub fn quote(&self, account: AccountId, market: MarketId, side: Side, qty: Fixed) -> Result<Quote, Reject> {
        let side = engine_side(self.engine, market, side);
        let (mut exec, priced) = self.priced(account, market, side, qty, false, None)?;
        // A knock-out's buy has no level yet: it is checked at the nearest one the rules allow, so a size it could
        // not afford at any level is declined, and one it can afford at that level is not claimed for another.
        let level = self.nearest_knock_out_level(account, market, &priced);
        exec.named_stop = level.as_ref().ok().copied().flatten();
        Ok(Quote {
            price: priced.price,
            mid: priced.mid,
            spread_bps: priced.spread_bps,
            increases: priced.increases,
            declined: level.err().or_else(|| self.declined(&exec, &priced)),
        })
    }

    /// Previews a market order for `account` as `execute` would fill it, without changing anything: the
    /// same pricing and checks as `quote`, for a reduce-only order too, with what the fill leaves the
    /// account at. A refusal of the order's form or its pricing leaves no fill and the account as it is.
    /// `None` for an account never credited.
    pub fn preview(
        &self,
        account: AccountId,
        market: MarketId,
        side: Side,
        qty: Fixed,
        reduce_only: bool,
    ) -> Option<OrderPreview> {
        self.preview_at(account, market, side, qty, reduce_only, None)
    }

    /// `preview`, for a knock-out market's order the trader's own: `side` is the trader's, a sell only reduces, and
    /// a buy names `level`, its guaranteed stop, which the preview holds to the rules an order does. Any other
    /// market's order ignores `level`.
    pub fn preview_at(
        &self,
        account: AccountId,
        market: MarketId,
        side: Side,
        qty: Fixed,
        reduce_only: bool,
        level: Option<Fixed>,
    ) -> Option<OrderPreview> {
        let engine = self.engine;
        engine.accounts.get(&account)?;
        let tier_margin = engine.tier_margin_of(self.tier(account));
        let order = self.knock_out_form(account, market, side, qty, reduce_only, level);
        let turned = order.as_ref().ok().and_then(Option::as_ref).cloned();
        let (side, reduce_only, named) = match &order {
            Ok(Some(turned)) => {
                (turned.side, turned.reduce_only, turned.stop_loss.map(|level| NamedStop { level, guaranteed: true }))
            }
            _ => (side, reduce_only, None),
        };
        if order.is_ok()
            && let Some(waiting) = self.waiting(account, market, qty, turned.as_ref())
        {
            return Some(waiting);
        }
        Some(match order.and_then(|_| self.priced(account, market, side, qty, reduce_only, named)) {
            Ok((exec, priced)) => {
                let after = engine.margin_after(&exec, &priced, tier_margin);
                let refused = self
                    .declined(&exec, &priced)
                    .or_else(|| turned.as_ref().and_then(|turned| self.knock_out_levels_refusal(turned, &priced)));
                OrderPreview {
                    fill: Some(PreviewFill::of(&priced)),
                    equity: after.equity,
                    initial_margin: after.initial_margin,
                    maintenance_margin: after.maintenance_margin,
                    refused,
                    waits_for_reopening: None,
                    knock_out: engine.knock_out_preview(&exec, &priced),
                }
            }
            Err(reason) => self.unchanged(account, Some(reason), None),
        })
    }

    /// Previews a multi-leg order of `legs`, each a market, a side and a quantity, for `account` as `multi_order`
    /// would fill it, without changing anything (`MultiPreview`): each leg priced as `preview` prices one and
    /// checked against the house's caps, then the margin once on what every leg leaves the account at, as the
    /// order checks it. Access screening and each leg's quoted price are not part of it. `None` for an account
    /// never credited.
    pub fn preview_multi(
        &self,
        account: AccountId,
        legs: &[(MarketId, Side, Fixed)],
        reduce_only: bool,
    ) -> Option<MultiPreview> {
        let engine = self.engine;
        engine.accounts.get(&account)?;
        let tier_margin = engine.tier_margin_of(self.tier(account));
        let refused = |leg, reason, priced: Vec<MultiPreviewLeg>| {
            let standing = engine.margin_standing(account).expect("credited");
            let (equity, _) = engine.equity_and_margin(&engine.accounts[&account], None);
            MultiPreview {
                legs: priced,
                equity,
                initial_margin: standing.initial_margin,
                maintenance_margin: standing.maintenance_margin,
                refused: Some(MultiRefusal { leg, reason }),
            }
        };
        if engine.protocol_version() < ProtocolVersion::V101 {
            return Some(refused(None, Reject::BatchUnsupported, Vec::new()));
        }
        let markets: Vec<MarketId> = legs.iter().map(|(market, _, _)| *market).collect();
        if let Err(reason) = check_shape(&markets).and_then(|()| engine.refuse_single_order_markets(&markets)) {
            return Some(refused(None, reason, Vec::new()));
        }
        let (mut shown, mut priced_legs) = (Vec::new(), Vec::new());
        for (index, (market, side, qty)) in legs.iter().enumerate() {
            let leg = u32::try_from(index).expect("a checked order has at most MAX_MULTI_LEGS legs");
            let (exec, priced) = match self.priced(account, *market, *side, *qty, reduce_only, None) {
                Ok(done) => done,
                Err(reason) => return Some(refused(Some(leg), reason, shown)),
            };
            if priced.increases
                && let Err(reason) = engine.check_leg_caps(&exec, &priced, &self.house)
            {
                return Some(refused(Some(leg), reason, shown));
            }
            shown.push(MultiPreviewLeg { market: *market, side: *side, fill: PreviewFill::of(&priced) });
            priced_legs.push((exec, priced));
        }
        let sim = engine.account_after_legs(account, &priced_legs);
        let after = engine.margin_after_legs(&sim, &priced_legs, tier_margin);
        let fills: Vec<LegFill> = (priced_legs.iter())
            .map(|(exec, priced)| LegFill {
                market: exec.market,
                mid: priced.mid,
                fx: priced.fx,
                increases: priced.increases,
            })
            .collect();
        let margin = engine.check_multi_margin(&sim, &engine.accounts[&account], &fills, tier_margin);
        Some(MultiPreview {
            legs: shown,
            equity: after.equity,
            initial_margin: after.initial_margin,
            maintenance_margin: after.maintenance_margin,
            refused: margin.err().map(|reason| MultiRefusal { leg: None, reason }),
        })
    }

    /// The order a trader's `side`, `qty` and `level` make in a knock-out market, in the underlying's direction:
    /// `None` for any other market.
    /// Error cases:
    /// - the form `Engine::knock_out_order` refuses
    fn knock_out_form(
        &self,
        account: AccountId,
        market: MarketId,
        side: Side,
        qty: Fixed,
        reduce_only: bool,
        level: Option<Fixed>,
    ) -> Result<Option<OrderRequest>, Reject> {
        if self.engine.knock_out_spec(market).is_none() {
            return Ok(None);
        }
        let named = side == Side::Buy;
        let request = OrderRequest {
            account,
            client_id: 0,
            market,
            side,
            qty,
            kind: OrderKind::Market { quoted: Fixed::ZERO, max_slippage_bps: None },
            reduce_only,
            take_profit: None,
            stop_loss: level.filter(|_| named),
            trail_bps: None,
            guaranteed_stop: named && level.is_some(),
            auth: None,
        };
        let turned = self.engine.knock_out_order(&request)?;
        if let Some(turned) = &turned {
            self.engine.check_named_levels(turned)?;
        }
        Ok(turned)
    }

    /// Why a knock-out order's level would be refused against its priced fill: the rules an order's level meets.
    fn knock_out_levels_refusal(&self, turned: &OrderRequest, priced: &Priced) -> Option<Reject> {
        let share = self.tier(turned.account).map(|tier| tier.best_price_share_bps);
        self.engine.check_order_levels(turned, priced, share).err()
    }

    /// The guaranteed stop a knock-out buy of `account`'s is checked at when it names no level: the level held, for
    /// an add, else the nearest an order may name, with a resting-order slot free for it. `None` for any other order.
    fn nearest_knock_out_level(
        &self,
        account: AccountId,
        market: MarketId,
        priced: &Priced,
    ) -> Result<Option<NamedStop>, Reject> {
        let engine = self.engine;
        let (Some(_), true) = (engine.knock_out_spec(market), priced.increases) else { return Ok(None) };
        let held = engine.accounts[&account].levels.get(&market).filter(|levels| levels.guaranteed);
        let none = || Reject::KnockOutUnavailable { reason: "no level the rules admit at this price".into() };
        let spec = engine.markets[&market].spec.guaranteed_stop().ok_or_else(none)?;
        let qty = engine.accounts[&account].position(market).qty + priced.delta;
        let left = crate::account::Position { qty, entry: priced.price };
        let share = self.tier(account).map(|tier| tier.best_price_share_bps);
        let toxicity = engine.toxicity_add_on_bps(account);
        let stress = engine.markets[&market].stress.level;
        let reference =
            engine.closing_price_at(account, market, left, priced.mid, priced.fx, stress, share, toxicity)?;
        let long = priced.delta.is_positive();
        if let Some(level) = held.and_then(|levels| levels.stop_loss) {
            engine.check_knock_out_add(account, market, long, level, reference, priced.price)?;
            return Ok(Some(NamedStop { level, guaranteed: true }));
        }
        engine.check_order_slot(account)?;
        let level = engine.nearest_knock_out_level_to(account, market, spec, long, reference, priced.price);
        engine.check_knock_out_level(account, market, long, level, reference, priced.price)?;
        match level.is_positive() && level.is_valid_input() {
            true => Ok(Some(NamedStop { level, guaranteed: true })),
            false => Err(none()),
        }
    }

    /// The market order `quote` and `preview` price for `account`, and its price at the account's tier.
    /// Error cases:
    /// - as `quote`
    /// - a reduce-only order with no opposite position
    fn priced(
        &self,
        account: AccountId,
        market: MarketId,
        side: Side,
        qty: Fixed,
        reduce_only: bool,
        named_stop: Option<NamedStop>,
    ) -> Result<(Exec, Priced), Reject> {
        let engine = self.engine;
        engine.orderable(account, market, qty, None)?;
        let exec = Exec {
            account,
            order_id: 0,
            market,
            side,
            qty,
            reduce_only,
            guard: PriceGuard::None,
            liquidation: false,
            close_checked: true,
            named_stop,
        };
        let priced = engine.price(&exec, self.tier(account).map(|tier| tier.best_price_share_bps))?;
        Ok((exec, priced))
    }

    /// Why `exec`'s fill at `priced` would be declined once it has priced: the risk check of a fill that
    /// adds risk, and from `V84` the check of one that only reduces (`Engine::check_close`).
    fn declined(&self, exec: &Exec, priced: &Priced) -> Option<Reject> {
        let (engine, tier_margin) = (self.engine, self.engine.tier_margin_of(self.tier(exec.account)));
        if priced.increases {
            engine.check_risk(exec, priced, &self.house, tier_margin).err()
        } else {
            engine.check_close(exec, priced, tier_margin).err()
        }
    }
}

/// The side the engine trades `market` on for a trader's `side`: the underlying's direction in a knock-out market.
fn engine_side(engine: &Engine, market: MarketId, side: Side) -> Side {
    engine.knock_out_spec(market).map_or(side, |spec| spec.direction.underlying_side(side))
}
