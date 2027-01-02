//! The margin and house exposure checks a fill that adds risk must pass, and from `V84`, while a grid
//! applies, the margin check a fill that only reduces passes when it leaves the initial requirement higher
//! (#913, D7).
//!
//! The parameters may contain an offset grid. The grid gives an offset group a credit against the margin of its
//! members' matched exposure (`portfolio`). In protocol version `V84` and later, while a grid applies, a fill that adds
//! risk is held to the portfolio requirement at initial bands, not to the per-position requirement. The initial
//! requirement gives a group no credit while a member that the account holds cannot trade.
//!
//! A fill that only reduces a position can still raise the portfolio requirement, because closing one leg of a hedge
//! gives up the group's credit. Such a fill is checked only when it raises the requirement (`check_close`). That test
//! keeps every group's credit, values a member that cannot trade at its last mark, and counts the premiums that the
//! account's guaranteed stops hold back. When the fill raises that figure, the account's equity must meet the initial
//! requirement after the fill, which credits no group with a member that cannot trade.
//!
//! The field `Exec::close_checked` records which fills that only reduce are checked in this way:
//!
//! - A client's market order is checked, including one that waited for its market's reopening.
//! - A close-all entry, a resting order that a price triggers, a take-profit or stop-loss level that fires, and a
//!   close-out are never checked.
//! - A leg of a multi-leg order is not checked alone. The order's margin is checked once, on what all its legs
//!   leave (`Engine::check_multi_margin`).
//!
//! This module does not check withdrawals. `Engine::withdrawable`, in `funds`, holds them to the same initial
//! requirement, which `Engine::equity_and_initial_requirement_at` computes.

use std::cell::OnceCell;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::account::{Account, Position};
use crate::engine::{Engine, MarketState};
use crate::event::Reject;
use crate::execution::validation::profit_fee;
use crate::execution::{Exec, Priced};
use crate::fixed::Rounding;
use crate::levels::PositionLevels;
use crate::portfolio::{Basis, PortfolioGrid};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId};
use crate::volume_tier::TierMargin;

/// The house totals a risk check reads. The NAV is taken at once, and the gross exposure on first
/// use, so a run of checks over one state computes each once.
pub(super) struct HouseTotals {
    nav: Fixed,
    gross: OnceCell<Fixed>,
}

/// What a fill leaves its account at, its market at the fill's index and every other at its mark: its
/// equity, its initial requirement with the weekend margins that apply now, and the close-out level of the
/// requirement its close-out reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MarginAfter {
    pub(crate) equity: Fixed,
    pub(crate) initial_margin: Fixed,
    pub(crate) maintenance_margin: Fixed,
}

/// What a booked leg of a multi-leg order leaves for the margin check: its market, the index and FX index
/// its fill priced at, and whether it grew the account's position there.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LegFill {
    pub(super) market: MarketId,
    pub(super) mid: Fixed,
    pub(super) fx: Option<Fixed>,
    pub(super) increases: bool,
}

impl LegFill {
    /// Whether this is a leg in `market` priced at an index within the input bound, and at an FX index within it
    /// exactly when the market `converts` at one.
    pub(crate) fn fits(&self, market: MarketId, converts: bool) -> bool {
        let fx_fits = match self.fx {
            Some(fx) => converts && fx.is_valid_input(),
            None => !converts,
        };
        self.market == market && self.mid.is_valid_input() && fx_fits
    }
}

impl HouseTotals {
    pub(super) fn of(engine: &Engine) -> Self {
        Self { nav: engine.house_nav(), gross: OnceCell::new() }
    }

    fn gross(&self, engine: &Engine) -> Fixed {
        *self.gross.get_or_init(|| engine.house_gross_exposure())
    }
}

impl Engine {
    /// Checks a fill that adds risk against the account's initial requirement and the house's exposure
    /// caps, in USD: realised PnL converts rounded down, and exposure rounded up. `tier_margin` is the
    /// margin of the account's tier (`Engine::tier_margin_of`), its floor and discount, which set the rate each
    /// margin band of the initial requirement charges (`TierMargin::rate`). From `V84`, while a grid applies, the initial requirement is
    /// the portfolio requirement at initial bands (`Engine::equity_and_initial_requirement_at`).
    /// Error cases:
    /// - the account's equity after the fill would be below its initial requirement
    /// - from `V60`, below it with the weekend margins that apply now
    /// - the fill would push the house's net exposure past the market cap or the total cap
    pub(super) fn check_risk(
        &self,
        exec: &Exec,
        priced: &Priced,
        house: &HouseTotals,
        tier_margin: TierMargin,
    ) -> Result<(), Reject> {
        let sim = self.account_after(exec, priced);
        let price_of = fill_prices(exec.market, priced);
        // From `V97` the guaranteed stops the fill leaves hold their premiums back, and keep within the caps.
        let held = self.accounts[&exec.account].position(exec.market).qty;
        let guaranteed = self.guaranteed_stop_after(exec, held + priced.delta);
        self.check_guaranteed_growth(exec.account, exec.market, held + priced.delta, guaranteed)?;
        match self.initial_portfolio_rules() {
            Some(grid) => {
                let basis = Basis::Initial { tier_margin, weekend: true, shut_credited: false };
                let (equity, required) = self.equity_and_portfolio_requirement(&sim, grid, basis, &[], price_of);
                let required = required + self.guaranteed_reserve(&sim);
                self.check_portfolio_initial(&sim, grid, tier_margin, price_of, equity, required)?;
            }
            None => self.check_initial(&sim, tier_margin, price_of)?,
        }

        self.check_house(exec, priced, house)
    }

    /// What a multi-leg order's leg that adds risk is held to by itself: from `V97` the caps on the guaranteed stops
    /// it leaves, and the house's exposure caps. Its margin is the order's, checked once after the last leg.
    /// Error cases:
    /// - a cap on guaranteed stops (`check_guaranteed_growth`)
    /// - the fill would push the house's net exposure past the market cap or the total cap
    pub(super) fn check_leg_caps(&self, exec: &Exec, priced: &Priced, house: &HouseTotals) -> Result<(), Reject> {
        let after = self.accounts[&exec.account].position(exec.market).qty + priced.delta;
        self.check_guaranteed_growth(exec.account, exec.market, after, self.guaranteed_stop_after(exec, after))?;
        self.check_house(exec, priced, house)
    }

    /// Checks a fill that adds risk against the house's exposure caps, in USD, rounded up.
    /// Error cases:
    /// - the fill would push the house's net exposure past the market cap or the total cap
    pub(super) fn check_house(&self, exec: &Exec, priced: &Priced, house: &HouseTotals) -> Result<(), Reject> {
        let params = self.params.as_ref().expect("callers check params are set");
        let market = &self.markets[&exec.market];
        let usd = |amount, rounding| market.spec.quote_currency().to_usd(amount, priced.fx, rounding);
        let nav = house.nav;
        // From `V103` a knock-out market's fill counts in its underlying's exposure and against its cap.
        let root = self.exposure_root(exec.market);
        let (rooted, held) = (&self.markets[&root], self.exposure_group_qty(root));
        let before = usd(held.abs().mul(priced.mid), Rounding::Up);
        let after = usd((held + priced.delta).abs().mul(priced.mid), Rounding::Up);
        if after > before {
            // `house_gross_exposure` values this market at its marks; swap that term for `after`.
            let exposure = |mark: Fixed| rooted.usd_at_mark(held.abs().mul(mark), Rounding::Up);
            let at_mark = rooted.mark.map_or(Fixed::ZERO, exposure);
            let total_after = house.gross(self) - at_mark + after;
            if after > self.market_cap(&rooted.spec, nav) || total_after > self.total_cap(params, nav) {
                return Err(Reject::HouseCapacity);
            }
        }
        Ok(())
    }

    /// From `V84`, while a grid applies, checks a fill that only reduces, as new risk is, when it leaves its
    /// account's initial requirement higher than before it, both with the fill's market at its index and
    /// every other at its mark (#913, D7): closing one leg of a hedge gives up the group's credit, and can
    /// raise the requirement past the equity. Whether the fill raises it is judged with every group's
    /// credit kept, a member that cannot trade valued at its last mark, so a group whose initial credit a
    /// shut member has suspended (D10) is not closed down to a lone leg the account cannot carry; the
    /// equity is then held to the initial requirement after the fill, which credits no such group. A close
    /// the check passes can still leave the account below its close-out level, which the check after the
    /// command's fills closes out (`check_filled_accounts`).
    /// Error cases:
    /// - the account's equity after the fill would be below the initial requirement, where the fill raises
    ///   the requirement
    /// - below it with the weekend margins that apply now
    pub(super) fn check_close(&self, exec: &Exec, priced: &Priced, tier_margin: TierMargin) -> Result<(), Reject> {
        let Some(grid) = self.initial_portfolio_rules() else { return Ok(()) };
        let price_of = fill_prices(exec.market, priced);
        let kept = Basis::Initial { tier_margin, weekend: true, shut_credited: true };
        let acct = &self.accounts[&exec.account];
        let (_, before) = self.equity_and_portfolio_requirement(acct, grid, kept, &[], price_of);
        let sim = self.account_after(exec, priced);
        let (_, raised) = self.equity_and_portfolio_requirement(&sim, grid, kept, &[], price_of);
        // From `V97` the premiums its guaranteed stops hold back count in the requirement.
        let reserve = self.guaranteed_reserve(&sim);
        if raised + reserve <= before + self.guaranteed_reserve(acct) {
            return Ok(());
        }
        let basis = Basis::Initial { tier_margin, weekend: true, shut_credited: false };
        let (equity, required) = self.equity_and_portfolio_requirement(&sim, grid, basis, &[], price_of);
        let required = required + reserve;
        self.check_portfolio_initial(&sim, grid, tier_margin, price_of, equity, required)
    }

    /// From `V101`, checks the margin of a multi-leg order once, on what all its legs left `account` at, in
    /// `after`, the account as it stands with every leg booked, each leg's market valued at the index its fill
    /// priced at and every other at its mark: the rules a single fill is held to, applied to the sum of the
    /// legs. Where any leg grew its position the initial requirement must be met; where none did, and a
    /// grid applies, only when the legs raised the requirement past what `before` held (`check_close`).
    /// Error cases:
    /// - the account's equity would be below its initial requirement
    /// - from `V60`, below it with the weekend margins that apply now
    pub(super) fn check_multi_margin(
        &self,
        after: &Account,
        before: &Account,
        legs: &[LegFill],
        tier_margin: TierMargin,
    ) -> Result<(), Reject> {
        let price_of =
            |id: MarketId, market: &MarketState, pos: &Position| match legs.iter().find(|leg| leg.market == id) {
                Some(leg) => (leg.mid, leg.fx),
                None => (market.mark.unwrap_or(pos.entry), market.fx_mark),
            };
        let grows = legs.iter().any(|leg| leg.increases);
        let Some(grid) = self.initial_portfolio_rules() else {
            return if grows { self.check_initial(after, tier_margin, price_of) } else { Ok(()) };
        };
        if !grows {
            let kept = Basis::Initial { tier_margin, weekend: true, shut_credited: true };
            let (_, held) = self.equity_and_portfolio_requirement(before, grid, kept, &[], price_of);
            let (_, raised) = self.equity_and_portfolio_requirement(after, grid, kept, &[], price_of);
            // From `V97` the premiums the account's guaranteed stops hold back count in the requirement.
            if raised + self.guaranteed_reserve(after) <= held + self.guaranteed_reserve(before) {
                return Ok(());
            }
        }
        let basis = Basis::Initial { tier_margin, weekend: true, shut_credited: false };
        let (equity, required) = self.equity_and_portfolio_requirement(after, grid, basis, &[], price_of);
        let required = required + self.guaranteed_reserve(after);
        self.check_portfolio_initial(after, grid, tier_margin, price_of, equity, required)
    }

    /// What `exec`'s fill at `priced` leaves its account at (`MarginAfter`), with `tier_margin` its tier's
    /// margin, floor and discount: a fill that leaves the account flat with a negative balance leaves it at none, which
    /// the house writes off (`Engine::settle_bad_debt`).
    pub(super) fn margin_after(&self, exec: &Exec, priced: &Priced, tier_margin: TierMargin) -> MarginAfter {
        let sim = self.account_after(exec, priced);
        self.margin_of(&sim, tier_margin, fill_prices(exec.market, priced))
    }

    /// `sim`'s equity, initial requirement and close-out level valued at `price_of`'s prices, as `margin_after`
    /// reads them: a flat account with a negative balance is at none, which the house writes off.
    fn margin_of(
        &self,
        sim: &Account,
        tier_margin: TierMargin,
        price_of: impl Fn(MarketId, &MarketState, &Position) -> (Fixed, Option<Fixed>) + Copy,
    ) -> MarginAfter {
        let (equity, initial_margin) = self.equity_and_initial_requirement_at(sim, tier_margin, price_of);
        let flat = sim.positions.values().all(|pos| pos.qty.is_zero());
        let equity = if flat { equity.max(Fixed::ZERO) } else { equity };
        let (_, requirement) = match self.portfolio_rules() {
            Some(grid) => self.equity_and_portfolio_requirement(sim, grid, Basis::Market, &[], price_of),
            None => self.equity_and_margin_at(sim, price_of),
        };
        let maintenance_margin = match &self.params {
            Some(params) => requirement.mul_bps_rounded(params.closeout_level_bps, self.charge_rounding()),
            None => requirement,
        };
        MarginAfter { equity, initial_margin, maintenance_margin }
    }

    /// The account `exec`'s fill at `priced` leaves, as margin reads it: its cash, with what the fill
    /// realises less its profit fee, and its positions; the resting orders are not copied.
    pub(crate) fn account_after(&self, exec: &Exec, priced: &Priced) -> Account {
        let mut sim = self.margin_account(exec.account);
        self.apply_fill(&mut sim, exec, priced);
        sim
    }

    /// `account` as margin reads it before a fill: its cash, its positions and, from `V97`, the guaranteed
    /// stops that hold their premiums back; the resting orders are not copied.
    fn margin_account(&self, account: AccountId) -> Account {
        let acct = &self.accounts[&account];
        let levels = acct.levels.iter().filter(|(_, levels)| levels.guaranteed).map(|(id, l)| (*id, *l)).collect();
        Account { balance: acct.balance, positions: acct.positions.clone(), levels, ..Account::default() }
    }

    /// Applies `exec`'s fill at `priced` to `sim`, an account as margin reads it: its position and its cash,
    /// with what the fill realises less its profit fee.
    fn apply_fill(&self, sim: &mut Account, exec: &Exec, priced: &Priced) {
        let market = &self.markets[&exec.market];
        let version = self.protocol_version;
        let realised = sim.positions.entry(exec.market).or_default().apply(priced.delta, priced.price, version);
        // From `V97` the account's guaranteed stops, as the fill leaves them, hold their premiums back.
        sim.levels.remove(&exec.market);
        if let Some(level) = self.guaranteed_stop_after(exec, sim.position(exec.market).qty) {
            let held = self.accounts[&exec.account]
                .levels
                .get(&exec.market)
                .filter(|l| l.guaranteed && l.stop_loss == Some(level));
            let premium_tenth_bps = match held {
                Some(held) => held.premium_tenth_bps,
                None => self.order_stop_rate(exec, priced, sim.position(exec.market), level),
            };
            sim.levels.insert(
                exec.market,
                PositionLevels { stop_loss: Some(level), guaranteed: true, premium_tenth_bps, ..Default::default() },
            );
        }
        let realised = market.spec.quote_currency().to_usd(realised, priced.fx, Rounding::Down);
        // From `V55` the fee is the closing slice's, at its hold.
        let (_, fee_bps) = self.close_fee_terms(exec.account, exec.market);
        sim.balance += realised - profit_fee(realised, fee_bps, version);
    }

    /// What a multi-leg order's `legs`, filled in order at their priced fills, leave `sim`, the account they
    /// leave (`account_after_legs`), at (`MarginAfter`), each leg's market at its fill's index and every other at its mark, as `margin_after`
    /// values one fill's.
    pub(super) fn margin_after_legs(
        &self,
        sim: &Account,
        legs: &[(Exec, Priced)],
        tier_margin: TierMargin,
    ) -> MarginAfter {
        self.margin_of(sim, tier_margin, leg_prices(legs))
    }

    /// The account a multi-leg order's `legs` leave `account`, as margin reads it, filled in order.
    pub(super) fn account_after_legs(&self, account: AccountId, legs: &[(Exec, Priced)]) -> Account {
        let mut sim = self.margin_account(account);
        for (exec, priced) in legs {
            self.apply_fill(&mut sim, exec, priced);
        }
        sim
    }

    /// Checks `sim`, an account after a fill valued at `price_of`'s prices, against its initial requirement
    /// with each band at the rate `tier_margin` sets, and from `V60` with the weekend margins that apply now.
    /// Error cases:
    /// - equity below the initial requirement
    /// - from `V60`, below it with the weekend margins that apply now
    fn check_initial(
        &self,
        sim: &Account,
        tier_margin: TierMargin,
        price_of: impl Fn(MarketId, &MarketState, &Position) -> (Fixed, Option<Fixed>) + Copy,
    ) -> Result<(), Reject> {
        let (equity, required) = self.equity_and_requirement_at(sim, tier_margin, price_of);
        let required = required + self.guaranteed_reserve(sim);
        if equity < required {
            return Err(Reject::InsufficientMargin { equity, required });
        }
        // From `V60`, risk added in any market meets the weekend margin of each market whose window
        // covers now.
        if self.protocol_version >= ProtocolVersion::V60 {
            let required = required + self.weekend_margin_extra(sim, self.now, tier_margin, price_of);
            if equity < required {
                return Err(Reject::WeekendMargin { equity, required });
            }
        }
        Ok(())
    }

    /// Checks `equity` against `required`, `sim`'s portfolio requirement under `grid` at initial bands with
    /// the weekend margins that apply now, each position valued at `price_of`'s prices; a refusal names the
    /// requirement without the weekend margins when equity is below that too.
    /// Error cases:
    /// - equity below the requirement without the weekend margins
    /// - equity below `required` alone
    fn check_portfolio_initial(
        &self,
        sim: &Account,
        grid: &PortfolioGrid,
        tier_margin: TierMargin,
        price_of: impl Fn(MarketId, &MarketState, &Position) -> (Fixed, Option<Fixed>) + Copy,
        equity: Fixed,
        required: Fixed,
    ) -> Result<(), Reject> {
        if equity >= required {
            return Ok(());
        }
        let plain = Basis::Initial { tier_margin, weekend: false, shut_credited: false };
        let (_, without_weekend) = self.equity_and_portfolio_requirement(sim, grid, plain, &[], price_of);
        let without_weekend = without_weekend + self.guaranteed_reserve(sim);
        if equity < without_weekend {
            return Err(Reject::InsufficientMargin { equity, required: without_weekend });
        }
        Err(Reject::WeekendMargin { equity, required })
    }
}

/// The prices a multi-leg order's checks value its account at: each leg's market at the index and FX index
/// its fill priced at, and every other at its mark and FX mark, or its entry before the market is marked.
fn leg_prices(legs: &[(Exec, Priced)]) -> impl Fn(MarketId, &MarketState, &Position) -> (Fixed, Option<Fixed>) + Copy {
    move |id: MarketId, market: &MarketState, pos: &Position| match legs.iter().find(|(exec, _)| exec.market == id) {
        Some((_, priced)) => (priced.mid, priced.fx),
        None => (market.mark.unwrap_or(pos.entry), market.fx_mark),
    }
}

/// The prices a fill's checks value its account at: its own market at the fill's index and FX index, and
/// every other at its mark and FX mark, or its entry before the market is marked.
fn fill_prices(
    filled: MarketId,
    priced: &Priced,
) -> impl Fn(MarketId, &MarketState, &Position) -> (Fixed, Option<Fixed>) + Copy {
    let (mid, fx) = (priced.mid, priced.fx);
    move |id: MarketId, market: &MarketState, pos: &Position| {
        if id == filled { (mid, fx) } else { (market.mark.unwrap_or(pos.entry), market.fx_mark) }
    }
}
