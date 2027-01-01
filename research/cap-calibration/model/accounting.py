"""Applies the engine's rules to a position, in floating point and per unit of position notional.

The simulation needs the engine's rules for fees, close-outs, financing, spreads and exposure caps. Each
function here mirrors one rule in `crates/core`. The engine computes in `Fixed`, which has 9 decimals and
rounds in the house's favour. That rounding is far below the model's precision, so the model uses
floating point.

Prices are relative to the entry price. A position's notional at entry is therefore 1, and its price
`x` is `price / entry_price`. `side` is +1 for a long and -1 for a short.

This module does not simulate time or accounts. `model/simulate.py` calls these functions.
"""

from dataclasses import dataclass

import numpy as np

PROFIT_FEE_BPS = 1000  # The value of `genesis.params.profit_fee_bps`.
CLOSEOUT_LEVEL_BPS = 5000  # The value of `genesis.params.closeout_level_bps`.


def profit_fee(realised, fee_bps: int = PROFIT_FEE_BPS):
    """Returns the profit fee. A loser pays nothing, and a winner pays `fee_bps` of the realised profit.

    The engine's rule is `profit_fee` in `execution/validation.rs`.
    """
    return np.maximum(realised, 0.0) * fee_bps / 1e4


def closeout_trigger(side, balance, margin_rate, level_bps: int = CLOSEOUT_LEVEL_BPS):
    """Returns the relative price at which a one-position account's equity falls to the close-out level.

    Equity is `balance + side * (x - 1)`, and the requirement is `margin_rate * x` at the mark
    (`equity_and_margin` in `engine/margin.rs`). A close-out starts when equity is below `level` times
    the requirement (`next_closeout` in `closeout/mod.rs`). The model treats a long as triggered at or
    below the returned price, and a short as triggered at or above it.

    For a market quoted in another currency, both sides of the comparison scale by the FX ratio `g`
    since entry. The caller therefore passes `balance / g`.
    """
    level = level_bps / 1e4
    return (1.0 - side * balance) / (1.0 - side * level * margin_rate)


def closeout_fill(side, trigger, bar_open, bar_extreme):
    """Returns the fill price of a close-out in a bar that reaches `trigger`.

    The price is the bar's open when the market gapped through the trigger. Otherwise the price is the
    trigger, because the market traded continuously. `bar_extreme` is the bar's low for a long and its
    high for a short. The result is NaN when the bar does not reach the trigger.
    """
    gapped = side * (bar_open - trigger) <= 0
    reached = side * (bar_extreme - trigger) <= 0
    return np.where(gapped, bar_open, np.where(reached, trigger, np.nan))


def realised_pnl(side, exit_price, fx_ratio=1.0):
    """Returns the realised PnL per unit of USD entry notional.

    A market quoted in another currency accrues PnL in that currency and converts it to USD at the FX
    index of the fill. Its PnL therefore carries `fx_ratio`, which is the FX index at exit divided by the
    FX index at entry.
    """
    return side * (exit_price - 1.0) * fx_ratio


def settle(pnl, balance, financing=0.0, fee_bps: float = PROFIT_FEE_BPS, spread_cost=0.0):
    """Returns `(fee, bad_debt, proceeds)` for one account's exit.

    The fee is the profit fee. The bad debt is the loss that the house writes off, and the proceeds are
    what is left to the client. The house takes `-pnl + fee - bad_debt`.

    `financing` is the total financing that the account paid over the position's life. The account's equity
    at exit is its balance plus the PnL, less the fee and the financing. The account loses at most its
    balance after financing, and the house writes off any further shortfall (`settle_bad_debt` in
    `closeout/mod.rs`).

    `fee_bps` is the profit fee at the position's hold, for a fee that falls with holding time.
    `spread_cost` is what the spreads of both fills took from the price. The house books it when the
    position opens. The engine realises PnL at the spread-adjusted fill prices, so the fee is on
    `pnl - spread_cost`.
    """
    fee = profit_fee(pnl - spread_cost, fee_bps)
    equity = balance + pnl - fee - financing
    bad = np.maximum(-equity, 0.0)
    return fee, bad, equity + bad


def daily_financing(side, notional, benchmark_bps, markup_bps, day_basis):
    """Returns one rollover's financing, which is positive when the account pays.

    A long pays the benchmark plus the markup, and a short pays the markup less the benchmark. The
    engine's rule is `daily_financing` in `funds.rs`.
    """
    annual_bps = np.where(np.asarray(side) > 0, benchmark_bps + markup_bps, markup_bps - benchmark_bps)
    return np.abs(notional) * annual_bps / 1e4 / day_basis


def staircase_rate(notional, bands):
    """Returns the spread per unit of notional, in basis points, that one fill pays to open a position of `notional` from flat.

    Each slice of the position's notional pays the rate of its size band. In protocol version `V52` and
    later, the fill that closes the position to flat pays the same. The engine's rule is `spread_staircase`
    in `spread_tier.rs`.

    `bands` is a sequence of `(up_to, bps)` pairs at rising bounds, and the last pair has `up_to` of
    `None`. A zero notional pays the first band's rate.
    """
    notional = np.asarray(notional, dtype=float)
    cost, lo = np.zeros_like(notional), 0.0
    for up_to, bps in bands:
        hi = np.inf if up_to is None else float(up_to)
        cost = cost + np.clip(np.minimum(notional, hi) - lo, 0.0, None) * bps
        lo = hi
    return np.divide(cost, notional, out=np.full_like(notional, float(bands[0][1])), where=notional > 0)


def exposure_cap(nav, cap_bps, floor):
    """Returns a house exposure cap, which is the larger of a share of house NAV and a fixed floor.

    The engine's rule is `market_cap` in `engine/house.rs`. In protocol versions up to `V5`, the cap is
    the share alone.
    """
    return np.maximum(np.asarray(nav) * cap_bps / 1e4, floor)


def order_room(exposure, cap, total_room):
    """Returns `(long_room, short_room)`, the largest long and short order that fills against clients' net exposure `exposure`.

    A fill that grows the absolute exposure must stay within the market cap, and within `total_room`.
    `total_room` is the total cap less the gross exposure of the other markets. A fill that shrinks the
    absolute exposure always fills. The engine's rule is `check_house` in `execution/risk.rs`.
    """
    exposure = np.asarray(exposure, dtype=float)
    long_room = np.maximum(2 * np.maximum(-exposure, 0.0), np.minimum(cap - exposure, total_room - exposure))
    short_room = np.maximum(2 * np.maximum(exposure, 0.0), np.minimum(cap + exposure, total_room + exposure))
    return np.maximum(long_room, 0.0), np.maximum(short_room, 0.0)


def pair_room(exposure, cap, total_room):
    """Returns the largest leg of a hedged pair whose two orders the engine fills at clients' net exposure `exposure`.

    The accounts open the restoring leg first. It shrinks the absolute exposure, which `check_house`
    in `execution/risk.rs` exempts from the caps. The returning leg is then checked with the first leg
    on the books. It lands the exposure back where the pair found it. A pair therefore fits only while
    that exposure is within the market cap and `total_room`.

    The headroom is the smaller of `cap` and `total_room`. When the absolute exposure is within the
    headroom, the largest leg is the absolute exposure plus the headroom. The function returns 0 when the
    exposure is past a cap.
    """
    exposure = np.asarray(exposure, dtype=float)
    headroom = np.minimum(cap, total_room)
    return np.where(np.abs(exposure) <= headroom, np.abs(exposure) + np.maximum(headroom, 0.0), 0.0)


def accepted_share(exposure, cap, longs, shorts):
    """Returns `(long_share, short_share)`, the share of new long and new short notional that the house accepts.

    The shares apply when the orders would take the house's net client exposure past `cap`.

    The engine checks each order alone (`check_house` in `execution/risk.rs`). It rejects an order whose
    fill would push the absolute net exposure past the cap. It never rejects a fill that does not grow
    the absolute exposure. Over one step, the model nets the step's orders. A netted
    step that moves the exposure toward zero fills in full, however large the orders, including when it
    moves the exposure across zero. A netted step that grows the exposure accepts the reducing side in
    full and clips the crowded side to the cap.
    """
    exposure, cap = np.asarray(exposure, dtype=float), np.asarray(cap, dtype=float)
    longs, shorts = np.asarray(longs, dtype=float), np.asarray(shorts, dtype=float)
    with np.errstate(divide="ignore", invalid="ignore"):
        long_room = np.where(longs > 0, (cap - exposure + shorts) / longs, 1.0)
        short_room = np.where(shorts > 0, (cap + exposure + longs) / shorts, 1.0)
    long_share, short_share = np.clip(long_room, 0.0, 1.0), np.clip(short_room, 0.0, 1.0)
    toward_zero = np.abs(exposure + longs - shorts) <= np.abs(exposure)
    return np.where(toward_zero, 1.0, long_share), np.where(toward_zero, 1.0, short_share)


@dataclass(frozen=True)
class HoldFee:
    """The profit fee as a function of a closed position's hold, `max(base x (1 - discount), C(hold))`.

    `points` is the hold curve `C` as `(hold_s, fee share)` pairs at rising holds. `base_bps` is
    `profit_fee_bps`, and `discount` is the share that the volume tier takes off it.

    `interp="engine"` is the engine's table. `C` is the first fee at or below the first hold. It is linear
    between points below the last hold, rounded up to the basis point. It is zero at and past the last
    hold, where the discounted base alone applies.

    `interp="log"` is the family that `research/spread-calibration/calib/fee.py` uses. It is linear in the
    logarithm of the hold between points. Below the first hold it is the first fee, and past the last hold
    it is the discounted base.
    """

    points: tuple
    base_bps: float = PROFIT_FEE_BPS
    discount: float = 0.0
    interp: str = "engine"

    def bps(self, hold_s):
        hold = np.asarray(hold_s, dtype=float)
        holds = np.array([h for h, _ in self.points], dtype=float)
        fees = np.array([f for _, f in self.points], dtype=float) * 1e4
        floor = self.base_bps * (1 - self.discount)
        if self.interp == "log":
            curve = np.interp(np.log(np.maximum(hold, 1e-3)), np.log(holds), fees, left=fees[0], right=floor)
        elif self.interp == "engine":
            curve = np.where(hold >= holds[-1], 0.0, np.ceil(np.interp(hold, holds, fees, left=fees[0]) - 1e-9))
        else:
            raise ValueError(f"unknown interpolation {self.interp}")
        return np.maximum(curve, floor)


def fee_bps_at(fee: HoldFee | None, hold_s):
    """Returns the profit fee in basis points at a hold of `hold_s` under `fee`, or the standard fee when `fee` is `None`."""
    return float(PROFIT_FEE_BPS) if fee is None else fee.bps(hold_s)
