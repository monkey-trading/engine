"""This module measures paired positions that are held across session gaps, at each volume tier's leverage and pricing.

A pair is a long in one account and a short of the same notional in another account. The pair leaves the house's net
exposure, and therefore its caps, where they were. Each leg's loss stops at its account's balance, which is negative
balance protection. A gap that passes the balance is therefore a loss of the house, while the other leg keeps its profit
less the profit fee.

The pair is opened at the close of the last hour before a market closes, and it is closed at the open of the market's
reopening. Each leg's result is stated per unit of its USD notional at entry. Let `J` be the gap at the reopening.
A leg's result is:

    leg = max(pnl - 2 s - fee - financing, -(m + s)),   fee = f * max(pnl - 2 s, 0)

The terms are:

- `pnl` is the leg's price move in USD. It is `J` for the long and `-J` for the short. For a market that is quoted in
  another currency, it is also multiplied by the change in the quote currency's USD value.
- `s` is the spread of one fill. It is the market's first spread band, because each leg stays within the account's best-price
  size.
- `m` is the tier's initial requirement. It is the market's first band less the tier's margin discount, or the
  tier's margin floor, whichever is higher.
- `f` is the profit fee past the hold curve. It is the base fee less the tier's discount. Every closure is longer than
  the curve's 15 minutes.
- `financing` is what the leg pays at the rollovers that it crosses.

The fee applies to the realised profit and loss at the spread-adjusted fills. The engine admits a fill only if the
account's equity after the fill, at the mid price, covers the requirement (`check_risk` in
`crates/core/src/execution/risk.rs`). The least that an account holds is therefore `m` plus the spread of its
opening fill, and that is the most that the account loses.

The pair's payoff is the sum of its legs, which is the house's loss on the pair. The house's bad debt is the part of a
leg's loss that is past its balance. Both legs close at the reopening's open price, as a close-out there would fill. The
close-out level does not enter.

The closures are those of each market in the cap study's hourly bars (`research/cap-calibration`, 102 weeks up to
2026-10-12). A closure is a run of closed hours between two open hours, with the gap that the bars record at the
reopening. The stress level at the reopening is taken as 0, which is the least that the pair can pay.

This module does not run the simulation of the house. `caps/house.py` does that, and `run.py` calls this module for
its `gaps` stage.
"""

import numpy as np

CLASSES = ("fx", "index", "commodity")
KINDS = (("break", 0, 3), ("closure", 3, 40), ("weekend", 40, 10_000))  # Each entry is a closure kind and the range of closed hours that it lasts. The range includes its first value and excludes its second.


def closures(is_open: np.ndarray) -> list[tuple[int, int]]:
    """Returns each closure of one market as a pair of the last open hour and the reopening hour.

    A closure is a run of closed hours with an open hour on either side."""
    out, last = [], None
    for h, open_now in enumerate(is_open):
        if open_now:
            if last is not None and h - last > 1:
                out.append((last, h))
            last = h
    return out


def log_levels(bars: np.ndarray, column: int) -> tuple[np.ndarray, np.ndarray]:
    """Returns a market's log open price and log close price at each hour, built from the bars' moves (`prices.build`).

    A closed hour carries the last close."""
    from model.prices import CLOSED

    b = bars[:, column].astype(np.float64)
    is_open = bars[:, column, 0] != CLOSED
    moves = np.where(is_open[:, None], b, 0.0) / 1e6
    close = np.cumsum(moves[:, 0] + moves[:, 3])
    prev = np.concatenate([[0.0], close[:-1]])
    return prev + moves[:, 0], close


def leg_results(pnl, s_open: float, s_close: float, margin: float, fee: float, financing) -> tuple[np.ndarray, np.ndarray]:
    """Returns one leg's result per unit of notional, and the house's bad debt on that leg.

    The result is the leg's profit and loss after the spreads of its opening and closing fills, less the fee on that
    and financing. The leg loses at most its balance. The balance is the requirement `margin` plus the opening
    spread, because the account's equity had to cover both when the leg opened (`check_risk`). The bad debt is the
    loss that is past the balance."""
    realised = np.asarray(pnl, dtype=float) - s_open - s_close
    net = realised - fee * np.maximum(realised, 0.0) - np.asarray(financing, dtype=float)
    balance = margin + s_open
    return np.maximum(net, -balance), np.maximum(-net - balance, 0.0)


def pair_rows(bars: np.ndarray, symbols: list[str], specs: dict, fin_long: dict, fin_short: dict, tiers: dict, base_fee: float) -> list[dict]:
    """Returns one row for each market, closure and tier of the FX, index and commodity markets.

    A row holds the gap, the number of rollovers that the closure crosses, the pair's payoff and the house's bad debt.
    The payoff and the bad debt are per unit of each leg's notional."""
    from model.prices import CLOSED
    from model.simulate import is_rollover

    rows = []
    for m, symbol in enumerate(symbols):
        spec = specs[symbol]
        if spec["asset_class"] not in CLASSES:
            continue
        is_open = bars[:, m, 0] != CLOSED
        log_open, log_close = log_levels(bars, m)
        quote = spec.get("quote_currency", {"currency": "usd"})
        fx_symbol = None if quote["currency"] == "usd" else next(s for s, x in specs.items() if x["id"] == quote["fx_market"])
        fx = None if fx_symbol in (None, symbol) else log_levels(bars, symbols.index(fx_symbol))[1]
        first = spec["margin_tiers"][0]["bps"]
        spread = spec["spread_tiers"][0]["tenth_bps"] / 1e5
        for last, reopen in closures(is_open):
            move = np.expm1(log_open[reopen] - log_close[last])
            # A market quoted in another currency converts its profit and loss at the FX market's price at the
            # fill. In the yen case, USD-JPY converts at its own reopening price. Japan 225 converts at the last
            # close of USD-JPY before the reopening.
            if fx_symbol == symbol:
                g = np.exp(-(log_open[reopen] - log_close[last]))
            elif fx is not None:
                g = np.exp(-(fx[reopen - 1] - fx[last]))
            else:
                g = 1.0
            hours = reopen - last - 1
            rolls = int(sum(is_rollover(h) for h in range(last + 1, reopen + 1)))
            kind = next(name for name, lo, hi in KINDS if lo <= hours < hi)
            for tier, t in tiers.items():
                margin = max(first * (1 - t.margin_discount), t.margin_floor_bps) / 1e4
                fee = base_fee * (1 - t.discount)
                long_leg, long_bad = leg_results(move * g, spread, spread, margin, fee, rolls * fin_long[symbol])
                short_leg, short_bad = leg_results(-move * g, spread, spread, margin, fee, rolls * fin_short[symbol])
                rows.append({"symbol": symbol, "asset_class": spec["asset_class"], "tier": tier, "kind": kind, "hour": last, "closed_hours": hours,
                             "rollovers": rolls, "gap": float(move), "margin": margin, "spread": spread, "fee": fee,
                             "payoff": float(long_leg + short_leg), "bad_debt": float(long_bad + short_bad),
                             "past_balance": bool(long_bad + short_bad > 0)})
    return rows


def summary(rows: list[dict], years: float) -> list[dict]:
    """Returns one row for each market, tier and closure kind, and one row for all the kinds together.

    A row holds the closures a year, the mean absolute gap, and the share of closures whose gap passes a leg's balance.
    It also holds the pair's payoff and the house's bad debt a year, in basis points of each leg's notional. The payoff
    is also given as a share of the margin that the pair posts. `years` is the length of the history in years."""
    out = []
    keys = sorted({(r["symbol"], r["tier"]) for r in rows}, key=lambda k: (k[1], k[0]))
    for symbol, tier in keys:
        mine = [r for r in rows if r["symbol"] == symbol and r["tier"] == tier]
        for kind in ("all",) + tuple(k for k, _, _ in KINDS):
            sel = mine if kind == "all" else [r for r in mine if r["kind"] == kind]
            if not sel:
                continue
            pay = sum(r["payoff"] for r in sel) / years
            out.append({"symbol": symbol, "asset_class": sel[0]["asset_class"], "tier": tier, "kind": kind, "margin": sel[0]["margin"],
                        "closures_year": len(sel) / years, "mean_abs_gap_bps": float(np.mean([abs(r["gap"]) for r in sel]) * 1e4),
                        "past_balance_share": float(np.mean([r["past_balance"] for r in sel])),
                        "payoff_bps_year": pay * 1e4, "payoff_per_margin_year": pay / (2 * sel[0]["margin"]),
                        "payoff_bps_per_closure": pay * years / len(sel) * 1e4,
                        "bad_debt_bps_year": sum(r["bad_debt"] for r in sel) / years * 1e4,
                        "best_closure_bps": max(r["payoff"] for r in sel) * 1e4})
    return out


MARGIN_SWEEP_BPS = (50, 100, 150, 200, 300, 400, 500, 750, 1000)


def breakeven(bars, symbols, specs, fin_long, fin_short, base_fee: float, best_price_tier, kind: str = "weekend") -> dict:
    """Returns, for each market, the pair's payoff a year across the closures of `kind`, and the margin at which the pair stops paying.

    The payoff is in basis points of a leg. It is measured at each margin in `MARGIN_SWEEP_BPS`, or at the market's
    first band where that band is higher. The fee is that of `best_price_tier`, which is the least that any tier pays.
    The margin is based on the market's own bands, whatever discount `best_price_tier` carries. The margin at which the
    pair stops paying is the smallest of those margins, at or above the first band, at which the payoff is at most zero.
    It is `None` when there is none."""
    from dataclasses import replace

    tiers = {bps: replace(best_price_tier, margin_floor_bps=bps, margin_discount=0.0) for bps in MARGIN_SWEEP_BPS}
    rows = [r for r in pair_rows(bars, symbols, specs, fin_long, fin_short, tiers, base_fee) if r["kind"] == kind]
    years = bars.shape[0] / 8760
    out = {}
    for symbol in dict.fromkeys(r["symbol"] for r in rows):
        pay = {bps: sum(r["payoff"] for r in rows if r["symbol"] == symbol and r["tier"] == bps) / years * 1e4 for bps in MARGIN_SWEEP_BPS}
        first = specs[symbol]["margin_tiers"][0]["bps"]
        out[symbol] = {"first_band_bps": first, "payoff_bps_year": pay,
                       "breakeven_margin_bps": next((bps for bps in MARGIN_SWEEP_BPS if bps >= first and pay[bps] <= 0), None)}
    return out
