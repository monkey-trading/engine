//! One account's executable quotes in one market, read from the engine with `Engine::quote`: the
//! same pricing and risk checks a fill uses.
//!
//! Some of the ladder's steps fall where the account's position, after the order, would reach the upper limit of one
//! of the spread bands that the account pays. `Quoter::account_bands` gives those bands. In protocol version `V59`
//! and later, the account's volume tier sets where the first band ends, as `AccountBands::new` describes. A side can
//! also have steps that a search finds, at sizes that are not band limits, as the documentation of `steps`
//! describes.
//!
//! Each step's `declined` is the verdict on an order of exactly its size; an order of any other size has its
//! own (`GET /v1/accounts/{address}/preview`).
//! In a knock-out market the ladder is the trader's (`api::trader_view`): its position positive whichever way the engine
//! holds it, a buy opening and a sell only reducing, with no reversal quoted.
//!
//! A bet on a binary option is not a CFD fill that the ladder could step through. A binary option's strike
//! therefore has no ladder. The quote's `ask` and `bid` lists are empty, and its `close` field is unset. The quote's
//! `unavailable` field is `BinaryUnavailable`, whose reason refers the client to `GET /v1/binaries`.

use engine_core::event::Reject;
use engine_core::fixed::Rounding;
use engine_core::knock_out::KnockOutDirection;
use engine_core::types::{AccountId, MarketId, Side};
use engine_core::{Engine, Fixed, Quoter};
use serde::Serialize;

/// Halvings of the gap between the largest size known to fill and the smallest known to be declined.
const BISECTIONS: usize = 10;
/// Halvings of a declined size while looking for one the account can open: enough to go from the
/// largest order (`Fixed::MAX_INPUT`) to the smallest (one unit), so the floor is always reached.
const HALVINGS: usize = 64;
/// Doublings from the least size while looking for a size the account cannot open: enough to pass
/// the largest order.
const DOUBLINGS: usize = 64;

/// A market's quotes for one account. A buy pays `ask` and a sell receives `bid`; an order takes
/// the price of the first step whose `qty` is at least its own. That price is the worst average of
/// the step's size and the steps before it, which is at least that of any smaller order but for the
/// rounding of a fill's cost up to a unit (`Engine::quote`), so an order quoted at it fills within
/// its slippage bound while nothing moves, unless it is declined. A step's `declined` covers an order of
/// exactly its size, and no other: where the parameters name an offset grid, from `V84`, admission can
/// depend on size either way, so between two steps a smaller hedging order can be declined where a larger
/// one fills, or an order fill where both steps are declined, and only an order's own preview says. A whole
/// position's close is priced exactly by `close`, not by the step at its size.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename = "quote")]
pub(super) struct MarketQuote {
    pub account: AccountId,
    pub market: MarketId,
    pub open: bool,
    /// Whether the market takes no new risk: its own flag, or every market's.
    pub reduce_only: bool,
    pub stress_level: usize,
    /// The spread the account's toxicity adds to every price here, in bps.
    pub toxicity_bps: i64,
    pub mark: Option<Fixed>,
    /// Why the market has no price to fill at now; the sides are then empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<Reject>,
    pub ask: Vec<Step>,
    pub bid: Vec<Step>,
    /// The price of closing the account's whole position, if it holds one; of `Fixed::MAX_INPUT`
    /// units of a larger one, the most a close-all closes at once.
    pub close: Option<Close>,
}

/// The average price of an order of up to `qty`, counted from the account's position.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct Step {
    pub qty: Fixed,
    pub price: Fixed,
    /// Why a fill of exactly this size would be declined for margin or house capacity; absent when it
    /// fills.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declined: Option<Reject>,
}

/// The price of closing the account's position, a `qty` order on `side`: all of it, or
/// `Fixed::MAX_INPUT` units of a larger one.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct Close {
    pub side: Side,
    pub qty: Fixed,
    pub price: Fixed,
    /// Why an order making this close would be declined: from `V84`, where the parameters name an offset
    /// grid, closing one leg of a hedge can raise the requirement past the equity. A close-all entry is
    /// never declined for margin. Absent when it fills.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declined: Option<Reject>,
}

/// `account`'s quotes in `market_id`; `None` for a market the engine does not list.
pub(super) fn market_quote(
    engine: &Engine,
    quoter: &Quoter,
    account: AccountId,
    market_id: MarketId,
) -> Option<MarketQuote> {
    let market = engine.markets().get(&market_id)?;
    let mut quote = MarketQuote {
        account,
        market: market_id,
        open: market.open,
        reduce_only: engine.is_reduce_only(market),
        stress_level: market.stress.level,
        toxicity_bps: engine.toxicity_add_on_bps(account),
        mark: market.mark,
        unavailable: None,
        ask: Vec::new(),
        bid: Vec::new(),
        close: None,
    };
    // A binary's prices are `GET /v1/binaries`'s; its order is no CFD fill the ladder could step through.
    if market.spec.binary.is_some() {
        quote.unavailable =
            Some(Reject::BinaryUnavailable { reason: "a binary has no ladder: see /v1/binaries".into() });
        return Some(quote);
    }
    let mid = market.index(engine.now()).map(|index| index.mid);
    let priced = match (market.open, mid, engine.live_fx(market_id)) {
        (false, ..) => Err(Reject::MarketClosed),
        (_, Err(error), _) => Err(Reject::NoPrice { error }),
        (_, _, Err(reject)) => Err(reject),
        (_, Ok(mid), Ok(fx)) => Ok((mid, fx)),
    };
    let (mid, fx) = match priced {
        Ok(priced) => priced,
        Err(reject) => {
            quote.unavailable = Some(reject);
            return Some(quote);
        }
    };
    // From `V59` the first band ends at the account's best-price bound (`Quoter::account_bands`).
    let tops: Vec<Fixed> = quoter
        .account_bands(account, &market.spec.spread_tiers)
        .bounds()
        .into_iter()
        .map(|usd| market.spec.quote_currency.from_usd(usd, fx, Rounding::Down).div_rounded(mid, Rounding::Down))
        .collect();
    // The least size worth looking for: the market's minimum order, and at least the smallest quantity.
    let floor = market
        .spec
        .quote_currency
        .from_usd(market.spec.min_order_notional, fx, Rounding::Up)
        .div_rounded(mid, Rounding::Up)
        .max(Fixed::from_raw(1));
    let knock_out = engine.knock_out_direction(market_id);
    // A knock-out's position is quoted as its holder has it: positive, whichever way the engine holds it.
    let held = engine.accounts().get(&account).map_or(Fixed::ZERO, |acct| acct.position(market_id).qty);
    let held = if knock_out == Some(KnockOutDirection::Bear) { -held } else { held };
    let bear = knock_out == Some(KnockOutDirection::Bear);
    let position = Held { qty: held, floor, tops: &tops, knock_out: knock_out.is_some(), bear };
    quote.ask = steps(quoter, account, market_id, Side::Buy, &position);
    quote.bid = steps(quoter, account, market_id, Side::Sell, &position);
    if !held.is_zero() {
        let side = if held.is_positive() { Side::Sell } else { Side::Buy };
        // A close-all closes at most the input bound of a larger position, so that is what is quoted.
        let qty = held.abs().min(Fixed::MAX_INPUT);
        quote.close = (quoter.quote(account, market_id, side, qty).ok()).map(|q| Close {
            side,
            qty,
            price: q.price,
            declined: q.declined,
        });
    }
    Some(quote)
}

/// What a ladder is built from: the account's position as its holder sees it, the least size searched for, the
/// upper bounds of the spread tiers it pays as absolute positions, and whether the market is a knock-out, where a
/// sell only reduces.
struct Held<'a> {
    qty: Fixed,
    knock_out: bool,
    /// Whether the market is a bear knock-out, whose trader's buy is the engine's sale of the underlying.
    bear: bool,
    floor: Fixed,
    tops: &'a [Fixed],
}

/// The steps of one side, by size: on the side that closes the account's position, each spread
/// tier's top the position closes down to, since from `V52` a close pays the tiers it closes through,
/// dearest first; then each top as the account would reach it, with the reason a fill of that size
/// is declined, if one is; the largest size that fills below the first declined top, where there is
/// one; and the largest size the account can open in the unbounded last tier, unless a tier before
/// it was declined. An order grows the absolute position from the account's, so it is shorter than a
/// top by what the account holds on its own side, and longer by what it holds on the other, which it
/// closes first. Each price is the worst of its own and the steps before it, so it holds for every
/// smaller order even where a tier charges less than the one before: a close's average falls as it
/// reaches cheaper tiers, and a reversal's then rises, so between two steps no order's average is
/// worse than both ends'. A reversal closes the whole position and grows the new one through the
/// tiers, so between two of its tops its average spread only falls or only rises with its size: a
/// close-spread ceiling that admits both tops admits every size between, and one that admits the
/// first and refuses the second admits a range from the first. So the side quotes a reversal only
/// when the smallest the engine admits by size, the position and one unit or the minimum order,
/// whichever is larger, is admitted; and it ends at the largest size that fills below the first
/// reversal top of at least the minimum order that the engine refuses, since a later step could cover
/// sizes it refuses. A side with no step cannot open any size. Every size is quoted on its own, the whole
/// close included, which from `V84` under an offset grid can be declined: a step's verdict is its own
/// size's, and where admission does not fall with size the searched step is a size that fills with the
/// next one tried declined, not a bound on every size that fills.
fn steps(quoter: &Quoter, account: AccountId, market: MarketId, side: Side, held: &Held) -> Vec<Step> {
    let quote = |qty: Fixed| quoter.quote(account, market, side, qty).ok();
    let fits = |qty: Fixed| quote(qty).filter(|quote| quote.declined.is_none()).map(|quote| quote.price);
    let reduces = held.knock_out && side == Side::Sell;
    let same_side = !reduces && (held.qty.is_zero() || held.qty.signum() == side.sign());
    let holding = held.qty.abs();
    // Closing what the account holds on the other side, up to the input bound, past which no order is
    // placeable; from `V84` under a grid an order making that close can be declined.
    let closing = holding.min(Fixed::MAX_INPUT);
    // The minimum order notional is the whole order's, so past a position that clears it the smallest
    // reversal is one unit more.
    let smallest = (closing + Fixed::from_raw(1)).max(held.floor);
    let reversal = if same_side || reduces { None } else { quote(smallest) };
    let reverses = same_side || reversal.is_some();
    let closes = held.tops.iter().rev().filter(|top| !same_side && **top < holding).map(|top| holding - *top);
    let opens = held.tops.iter().filter(|_| reverses).filter_map(|top| {
        let qty = if same_side { *top - holding } else { *top + holding };
        qty.is_positive().then_some(qty)
    });
    let orders = closes.chain(opens);
    let mut steps: Vec<Step> = Vec::new();
    // The largest size known to fill, each by its own quote: the smallest reversal when it fills, else
    // the whole close when it fills, so the sizes a minimum order above the position refuses lie below
    // every search. And whether the side has reached a top it cannot fill: one declined, or a reversal of
    // at least the minimum refused.
    let fills_smallest = reversal.is_some_and(|reversal| reversal.declined.is_none());
    let known = if same_side {
        Fixed::ZERO
    } else if fills_smallest {
        smallest
    } else if fits(closing).is_some() {
        closing
    } else {
        Fixed::ZERO
    };
    let (mut known, mut ended) = (known, false);
    for qty in orders {
        let priced = quote(qty);
        let refused = priced.is_none() && !same_side && qty > holding && qty >= held.floor;
        if priced.as_ref().is_some_and(|priced| priced.declined.is_none()) {
            known = known.max(qty);
        } else if (priced.is_some() || refused) && !ended && known < qty {
            // A declined size below one that fills is a step of its own, with no search past it.
            ended = true;
            let step = largest(&fits, held.floor, known, qty)
                .filter(|step| steps.last().is_none_or(|last| step.qty > last.qty));
            steps.extend(step);
        }
        match priced {
            Some(priced) => steps.push(Step { qty, price: priced.price, declined: priced.declined }),
            None if refused => break,
            None => {}
        }
    }
    if !ended {
        let step = if reverses {
            // The unbounded last tier: double until the account cannot open the size.
            let mut probe = known.max(held.floor);
            let mut over = None;
            for _ in 0..DOUBLINGS {
                probe = probe.mul_int(2);
                if fits(probe).is_none() {
                    over = Some(probe);
                    break;
                }
                known = probe;
            }
            match over {
                Some(over) => largest(&fits, held.floor, known, over),
                None => fits(known).map(|price| Step { qty: known, price, declined: None }),
            }
        } else {
            // No reversal is quoted, so the side ends at the whole close.
            fits(closing).map(|price| Step { qty: closing, price, declined: None })
        };
        let step = step.filter(|step| steps.last().is_none_or(|last| step.qty > last.qty));
        steps.extend(step);
    }
    // A price is adverse in the direction of the engine's side, which a bear's trader side reverses.
    let worst = |a: Fixed, b: Fixed| if (side == Side::Buy) != held.bear { a.max(b) } else { a.min(b) };
    let mut bound: Option<Fixed> = None;
    for step in &mut steps {
        step.price = bound.map_or(step.price, |bound| worst(step.price, bound));
        bound = Some(step.price);
    }
    steps
}

/// A largest size between `known`, which fills (zero if none is known), and `declined`, which does
/// not, with its price: found by halving from `declined` down to `floor`, the least size worth looking
/// for, while none is known, and then bisecting. Each size tried is quoted on its own, so the size found
/// fills and the one past it does not; where admission does not fall with size, other sizes between may
/// fill too. `None` if no size the halving tries fills, or if `known` is not below `declined`.
pub(super) fn largest(
    fits: &impl Fn(Fixed) -> Option<Fixed>,
    floor: Fixed,
    known: Fixed,
    declined: Fixed,
) -> Option<Step> {
    // Only a size that fills below the declined one can be searched toward it.
    if known >= declined {
        return None;
    }
    let (mut low, mut high) = (known, declined);
    if low.is_zero() {
        let mut probe = high;
        for _ in 0..HALVINGS {
            probe = probe.div_int(2).max(floor);
            if probe >= high {
                break;
            }
            if fits(probe).is_some() {
                low = probe;
                break;
            }
            high = probe;
        }
        // Halving reached the floor, which does not fit either.
        if low.is_zero() {
            return None;
        }
    }
    for _ in 0..BISECTIONS {
        let mid = low + (high - low).div_int(2);
        if mid == low {
            break;
        }
        if fits(mid).is_some() {
            low = mid;
        } else {
            high = mid;
        }
    }
    fits(low).map(|price| Step { qty: low, price, declined: None })
}
