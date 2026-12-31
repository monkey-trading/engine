//! Checked cash transfers in USD at the same recorded FX marks used for financing valuation. A cash
//! dividend credits a long net of its withholding rate and debits a short gross, each amount rounded
//! down for the account.
//!
//! A dividend runs as a walk over its captured holders, in account order, one a unit: first it checks every
//! transfer, every balance it leaves and the running totals, paying nothing; then it pays each holder, taking the
//! holder's leaf as it does; then it records the entitled positions' value and applies. A dividend that fails any
//! check pays nothing and takes its holders' leaves with it, one a unit.

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::corporate::Adjustment;
use crate::engine::{Engine, MarketState};
use crate::event::{Event, Events};
use crate::fixed::Rounding;
use crate::machine::work::{Outcome, Step};
use crate::market::QuoteCurrency;
use crate::types::AccountId;

/// Dividend `id` under way at its ex-date open.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DividendWalk {
    pub(crate) id: String,
    pub(crate) stage: DividendStage,
    /// In the live path, the holdings it captured, taken once, and the next of them its stage takes.
    #[serde(skip)]
    held: Option<(Vec<(AccountId, Fixed)>, usize)>,
}

/// Where a dividend is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum DividendStage {
    /// Not yet begun.
    Begin,
    /// Checking each transfer: the last holder checked, house cash less the transfers so far, and the entitled
    /// positions' value so far before withholding, in the market's currency.
    Check {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<AccountId>,
        house: Fixed,
        gross: Fixed,
    },
    /// Paying each holder left, with the entitled positions' value to record once every holder is paid.
    Pay { gross: Fixed },
    /// Failed for `reason`: taking its holders' leaves, then the action.
    Forget { reason: String },
}

/// What a dividend pays each unit held, in what currency and at what FX mark.
struct Terms {
    gross: Fixed,
    withholding_rate: Fixed,
    currency: QuoteCurrency,
    fx: Option<Fixed>,
}

impl DividendWalk {
    /// Dividend `id`, not begun.
    pub(crate) fn new(id: String) -> Self {
        Self { id, stage: DividendStage::Begin, held: None }
    }
}

impl Engine {
    /// One step of a dividend: begun, failing at once on a blocked market, a missing snapshot or an unusable FX
    /// mark; the next holder's transfer checked, a unit's end, failing on the first that cannot be represented; the
    /// next holder paid, a unit's end; once all are paid, the value recorded, the action removed and applied; and
    /// once a failed one has taken its holders' leaves, the action removed and failed.
    pub(crate) fn step_dividend(&mut self, task: &mut DividendWalk, events: &mut Events, stepping: bool) -> Step {
        let Some(pending) = self.corporate_actions.get(&task.id) else { return Step::Return(Outcome::Done) };
        let market = pending.instruction.market;
        let terms = self.dividend_terms(&task.id);
        loop {
            match (&mut task.stage, &terms) {
                (DividendStage::Begin, Ok(_)) => {
                    task.stage = DividendStage::Check { after: None, house: self.house_cash, gross: Fixed::ZERO };
                    continue;
                }
                (DividendStage::Begin | DividendStage::Check { .. } | DividendStage::Pay { .. }, Err(reason)) => {
                    task.stage = DividendStage::Forget { reason: reason.clone() };
                    continue;
                }
                (DividendStage::Check { after, house, gross }, Ok(terms)) => {
                    let next = match task.held.as_mut().filter(|_| !stepping) {
                        Some((held, at)) => held.get(*at).copied().inspect(|_| *at += 1),
                        None if stepping => self.next_holding(&task.id, *after),
                        None => {
                            task.held = Some((self.captured_quantities(&task.id), 0));
                            continue;
                        }
                    };
                    let Some((account, quantity)) = next else {
                        task.stage = DividendStage::Pay { gross: *gross };
                        if let Some((_, at)) = task.held.as_mut() {
                            *at = 0;
                        }
                        continue;
                    };
                    match self.check_dividend_transfer(terms, account, quantity, *gross, *house) {
                        Ok((total, left)) => (*after, *gross, *house) = (Some(account), total, left),
                        Err(reason) => {
                            task.stage = DividendStage::Forget { reason };
                            continue;
                        }
                    }
                }
                (DividendStage::Pay { gross }, Ok(terms)) => {
                    let next = match task.held.as_mut().filter(|_| !stepping) {
                        Some((held, at)) => held.get(*at).copied().inspect(|_| *at += 1),
                        None => self.take_holding(&task.id),
                    };
                    let Some((account, quantity)) = next else {
                        self.note_unpriced_dividend(market, *gross);
                        self.forget_dividend(&task.id, task.held.take());
                        events.push(Event::CorporateActionApplied { id: task.id.clone(), market, at: self.now });
                        return Step::Return(Outcome::Done);
                    };
                    // Each transfer was checked against the state it pays from, which no unit since has moved.
                    let paid =
                        dividend_value(terms, quantity).and_then(|value| dividend_amount(terms, quantity, value));
                    if let (Ok(amount), Some(acct)) = (paid, self.accounts.get_mut(&account)) {
                        acct.balance = Fixed::from_raw(acct.balance.raw().saturating_add(amount.raw()));
                        self.house_cash = Fixed::from_raw(self.house_cash.raw().saturating_sub(amount.raw()));
                        let (id, fx_mark) = (task.id.clone(), terms.fx);
                        events.push(Event::CorporateDividend { id, market, account, quantity, amount, fx_mark });
                    }
                }
                (DividendStage::Forget { reason }, _) => {
                    if stepping && self.take_holding(&task.id).is_some() {
                        return Step::Yield;
                    }
                    let reason = std::mem::take(reason);
                    let held = if stepping {
                        None
                    } else {
                        task.held.take().or_else(|| Some((self.captured_quantities(&task.id), 0)))
                    };
                    self.forget_dividend(&task.id, held);
                    events.push(Event::CorporateActionFailed { id: task.id.clone(), market, at: self.now, reason });
                    return Step::Return(Outcome::Done);
                }
            }
            if stepping {
                return Step::Yield;
            }
        }
    }

    /// Removes dividend `id` once it has paid or failed: in a micro-step its holders' leaves are gone already, and in
    /// the live path `held`, the holdings it took once, go with it.
    fn forget_dividend(&mut self, id: &str, held: Option<(Vec<(AccountId, Fixed)>, usize)>) {
        let relaid = self.corporate_actions.remove(&id.to_owned()).is_some_and(|pending| pending.holders.is_some());
        for (account, _) in held.filter(|_| relaid).map(|(held, _)| held).unwrap_or_default() {
            self.corporate_holdings.remove(&(id.to_owned(), account));
        }
    }

    /// Checks `account`'s transfer, holding `quantity` at the capture, against the totals so far, `gross` the entitled
    /// positions' value and `house` house cash less the transfers, as the payment will make it, and returns both
    /// totals after it.
    /// Error cases:
    /// - the amount, its conversion, the value, the account's balance or house cash cannot be represented, or the
    ///   account is missing
    fn check_dividend_transfer(
        &self,
        terms: &Terms,
        account: AccountId,
        quantity: Fixed,
        gross: Fixed,
        house: Fixed,
    ) -> Result<(Fixed, Fixed), String> {
        let value = dividend_value(terms, quantity)?;
        let total = gross.raw().checked_add(value.raw()).ok_or("dividend gross value overflows")?;
        let amount = dividend_amount(terms, quantity, value)?;
        let balance = self.accounts.get(&account).ok_or("entitled account is missing")?.balance;
        balance.raw().checked_add(amount.raw()).ok_or("dividend account balance overflows")?;
        let left = house.raw().checked_sub(amount.raw()).ok_or("dividend house balance overflows")?;
        Ok((Fixed::from_raw(total), Fixed::from_raw(left)))
    }

    /// What dividend `id` pays each unit held, for its transfers.
    /// Error cases:
    /// - its market is blocked by a failed split, it has no previous-close snapshot, or its market has no usable FX
    ///   valuation mark
    fn dividend_terms(&self, id: &str) -> Result<Terms, String> {
        let pending = self.corporate_actions.get(id).ok_or("the dividend is not pending")?;
        let action = &pending.instruction;
        let Adjustment::Dividend { gross_per_unit: gross, withholding_rate } = action.adjustment else {
            return Err("the action is not a dividend".into());
        };
        let market = self.markets.get(&action.market).ok_or("unknown corporate action market")?;
        if market.corporate_action_blocked {
            return Err("a failed split has blocked this market".into());
        }
        if !pending.captured() {
            return Err("dividend has no previous-close snapshot".into());
        }
        let fx = valuation_fx(market).map_err(|reason| format!("dividend {reason}"))?;
        Ok(Terms { gross, withholding_rate, currency: market.spec.quote_currency(), fx })
    }
}

/// The entitled position's value before withholding, `quantity` units held at the capture, in the market's currency,
/// rounded down for the account: a credit toward zero and a debit away from it.
/// Error cases:
/// - the value cannot be represented
fn dividend_value(terms: &Terms, quantity: Fixed) -> Result<Fixed, String> {
    quantity
        .checked_mul_div(terms.gross, Fixed::ONE, Rounding::Down)
        .ok_or_else(|| "dividend gross amount overflows".into())
}

/// The signed USD amount a holder of `quantity` units whose position's value is `value` is paid: a long's net of its
/// withholding, a short's gross, each step and the final conversion rounded down for the account.
/// Error cases:
/// - the net amount or its conversion cannot be represented
fn dividend_amount(terms: &Terms, quantity: Fixed, value: Fixed) -> Result<Fixed, String> {
    let amount = if quantity.is_positive() {
        value
            .checked_mul_div(Fixed::ONE - terms.withholding_rate, Fixed::ONE, Rounding::Down)
            .ok_or("dividend net amount overflows")?
    } else {
        value
    };
    usd_down(terms.currency, amount, terms.fx)
}

/// The market's recorded FX valuation mark, the one financing values at, or `None` for USD.
/// Error cases:
/// - a non-USD market without a positive recorded mark it converts at
pub(super) fn valuation_fx(market: &MarketState) -> Result<Option<Fixed>, String> {
    let currency = market.spec.quote_currency();
    match market.fx_mark {
        _ if currency.is_usd() => Ok(None),
        Some(fx) if fx.is_positive() && currency.converts_at(fx) => Ok(Some(fx)),
        _ => Err("requires a recorded usable FX valuation mark".into()),
    }
}

/// A signed quote-currency amount in USD at `fx` from [`valuation_fx`], rounded down: a credit
/// toward zero and a debit away from it.
/// Error cases:
/// - a non-USD amount has no FX mark, or the converted amount is unrepresentable
pub(super) fn usd_down(currency: QuoteCurrency, amount: Fixed, fx: Option<Fixed>) -> Result<Fixed, String> {
    match currency {
        QuoteCurrency::Usd => Some(amount),
        QuoteCurrency::Eur { .. } | QuoteCurrency::Gbp { .. } => {
            fx.and_then(|fx| amount.checked_mul_div(fx, Fixed::ONE, Rounding::Down))
        }
        QuoteCurrency::Jpy { .. } => fx.and_then(|fx| amount.checked_mul_div(Fixed::ONE, fx, Rounding::Down)),
    }
    .ok_or_else(|| "corporate USD conversion has no FX mark or overflows".into())
}
