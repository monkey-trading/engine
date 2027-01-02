"""This module computes an account's margin requirement under two rules, per-position margin and the portfolio rule.

Per-position margin charges each position at its market's margin bands. The portfolio rule gives a credit for
positions in one group that offset each other. This module is the study's model of the rule, not the engine's
implementation.

For one account, `N` is the signed USD notional of each position. Within a group, the loading-weighted
exposure of a position is `x_m = beta_m N_m`. `L` is the sum of the positive exposures and `S` is the sum of
the absolute negative ones. The side with the larger total is matched only in part:

    matched notional of m:  f_m |N_m|,   f_m = min(1, other side's total / own side's total)
    gross matched exposure = sum_m |x_m| f_m = 2 min(L, S) = sum_m |x_m| - |sum_m x_m|

The gross matched exposure also equals the gross loading-weighted exposure less the absolute value of its net.

A lone position, or one whose group has nothing on the other side, has f = 0 and keeps its requirement. Let
`PP_m` be the charge of the market's bands on the whole position, with each band at least the tier floor. Then
the requirement has these parts:

    unmatched part:  (1 - f_m) PP_m                         per-position margin, exactly
    matched part:    C_g = min(P_g, max(phi_g P_g, M_g)),    P_g = sum_m f_m PP_m
    M_g = sum_m rho_m beta_m |Nt_m| + sum_m |Nt_m| c_m / level,   Nt_m = f_m N_m   (rho per unit of loading-weighted exposure)
    R = sum over ungrouped PP_m + sum over groups (sum_m (1 - f_m) PP_m + C_g),  at least the tier floor on gross

`c_m` is the close-spread ceiling. The shock `rho_m` is the tail quantile of the move over the horizon divided
by the close-out level, so `level * M` covers the move. The matched part is loading-neutral by construction,
so the requirement has no factor term. The `factor` fields of `Group` are not read.

Over a weekend gap, each band charges at least the market's weekend rate. A group that has weekend shocks uses
them in place of its normal shocks. At a weekend gap's start, the threshold is `R` in full. In protocol
version `V60` and later, a market with no weekend rate has no requirement over a weekend gap. `requirement`
applies that rule. `per_position` and `model_term` do not.

This module does not simulate accounts, which `sim` does.
"""

from dataclasses import dataclass, field

import numpy as np

from pm.common import genesis


@dataclass
class Spec:
    """The terms of one market that the requirement reads."""

    symbol: str
    asset_class: str
    bands: list[tuple[float, float]]  # (up_to in USD or inf, rate)
    weekend: float  # weekend margin rate
    ceiling: float  # close-spread ceiling, as a rate
    spreads: list[tuple[float, float]]  # (up_to, rate) of a fill's spread bands


def load_specs() -> dict[str, Spec]:
    """Returns the specification of every genesis market, by symbol.

    The bands, the spreads, the weekend rate and the close-spread ceiling come from
    `config/production-genesis.toml`.
    """
    g = genesis()
    ceil = {c["market"]: c["max_close_spread_bps"] / 1e4 for c in g["close_spread_ceilings"]}
    out = {}
    for m in g["markets"]:
        bands = [(float(t["up_to"]) if "up_to" in t else np.inf, t["bps"] / 1e4) for t in m["margin_tiers"]]
        spreads = [(float(t["up_to"]) if "up_to" in t else np.inf, t["tenth_bps"] / 1e5) for t in m["spread_tiers"]]
        out[m["symbol"]] = Spec(m["symbol"], m["asset_class"], bands, m.get("weekend_margin_bps", 0) / 1e4, ceil[m["id"]], spreads)
    return out


def staircase(bands: list[tuple[float, float]], n: np.ndarray, floor: float = 0.0) -> np.ndarray:
    """Returns the sum, over the bands, of the slice of `|n|` in the band times the band's rate.

    Each band's rate is raised to at least `floor` first.
    """
    n = np.abs(np.asarray(n, dtype=float))
    out, lo = np.zeros_like(n), 0.0
    for up_to, rate in bands:
        out += np.clip(n - lo, 0, up_to - lo) * max(rate, floor)
        lo = up_to
    return out


def spread_cost(spec: Spec, n: np.ndarray) -> np.ndarray:
    """Returns what a fill of size `|n|` pays at the market's spread bands, with each slice of the size at its band."""
    return staircase(spec.spreads, n)


@dataclass
class Group:
    """An offset group, with its members' loadings and shocks and its floor share."""

    name: str
    members: list[str]
    beta: dict[str, float]
    factor: float  # A factor shock. No function reads it.
    rho: dict[str, float]
    phi: float = 1.0  # The group's floor share.
    factor_weekend: float = 0.0
    rho_weekend: dict[str, float] = field(default_factory=dict)


@dataclass
class Params:
    """The groups of a requirement, and the close-out level."""

    groups: list[Group]
    phi: float | None = None  # If set, it replaces every group's floor share. The scans use it.
    level: float = 0.5

    def group_of(self) -> dict[str, Group]:
        """Returns the group of each grouped market."""
        return {m: g for g in self.groups for m in g.members}


def per_position(specs, book: dict[str, np.ndarray], floor: float = 0.0, weekend: bool = False) -> np.ndarray:
    """Returns the per-position requirement of `book`, which maps each market to its notionals.

    Each band charges at least `floor`. With `weekend`, it also charges at least the market's weekend rate.
    """
    total = 0.0
    for s, n in book.items():
        sp = specs[s]
        total = total + staircase(sp.bands, n, max(floor, sp.weekend if weekend else 0.0))
    return total


def closing_cost(specs, book, level: float) -> np.ndarray:
    """Returns the cost of closing every position of `book` at its close-spread ceiling, divided by `level`."""
    return sum(np.abs(n) * specs[s].ceiling for s, n in book.items()) / level


def _group_arrays(g: Group, book, weekend: bool):
    """Returns the matched share `f_m` of each position of the group `g` in `book`, which is 0 for a flat position."""
    x = {m: g.beta[m] * book[m] for m in g.members if m in book}
    pos = sum(np.maximum(v, 0.0) for v in x.values())
    neg = sum(np.maximum(-v, 0.0) for v in x.values())
    with np.errstate(divide="ignore", invalid="ignore"):
        f_pos = np.where(pos > 0, np.minimum(1.0, neg / np.where(pos > 0, pos, 1.0)), 0.0)
        f_neg = np.where(neg > 0, np.minimum(1.0, pos / np.where(neg > 0, neg, 1.0)), 0.0)
    return {m: np.where(v > 0, f_pos, np.where(v < 0, f_neg, 0.0)) for m, v in x.items()}


def matched_exposure(g: Group, book) -> np.ndarray:
    """Gross loading-weighted exposure less the absolute value of its net, over the group's members."""
    x = [g.beta[m] * book[m] for m in g.members if m in book]
    return sum(np.abs(v) for v in x) - np.abs(sum(x))


def model_term(specs, params: Params, book, floor: float = 0.0, weekend: bool = False) -> np.ndarray:
    """Returns the sum of three parts for `book`.

    The parts are the per-position requirement of each ungrouped market, the grid of each group and the closing
    cost of the book. The grid applies the residual shocks to the whole exposure of each group. The function
    applies no floor share. The `bounds` function in `extra` uses it.
    """
    gof = params.group_of()
    total = 0.0
    seen = set()
    for s, n in book.items():
        g = gof.get(s)
        if g is None:
            total = total + staircase(specs[s].bands, n, max(floor, specs[s].weekend if weekend else 0.0))
        elif g.name not in seen:
            seen.add(g.name)
            total = total + _grid(g, book, weekend)
    return total + closing_cost(specs, book, params.level)


def _grid(g: Group, book, weekend: bool):
    """Returns the sum, over the group's members, of each residual shock times the absolute loading-weighted exposure.

    There is no factor term. `requirement` passes the matched part, whose net exposure is zero.
    """
    # A group whose markets never close has no weekend shocks. It uses its normal shocks.
    use_weekend = weekend and bool(g.rho_weekend)
    rho = g.rho_weekend if use_weekend else g.rho
    return sum(rho[m] * np.abs(g.beta[m] * book[m]) for m in g.members if m in book)


def requirement(specs, params: Params, book, tier_floor: float = 0.0, weekend: bool = False) -> np.ndarray:
    """Returns the requirement `R` of `book` under the portfolio rule.

    Without `weekend`, it is the initial requirement, with each band at least `tier_floor`. With `weekend`, it
    is the requirement over a weekend gap. `R` is never above the per-position requirement.
    """
    gof = params.group_of()
    total, seen, gross = 0.0, set(), 0.0
    for s, n in book.items():
        gross = gross + np.abs(n)
        if s not in gof:
            # In protocol version V60 and later, a market has a requirement over a weekend gap only if it has a
            # weekend rate.
            if not weekend or specs[s].weekend > 0:
                total = total + staircase(specs[s].bands, n, max(tier_floor, specs[s].weekend if weekend else 0.0))
    for g in params.groups:
        if not any(m in book for m in g.members) or g.name in seen:
            continue
        seen.add(g.name)
        f = _group_arrays(g, book, weekend)
        phi = g.phi if params.phi is None else params.phi
        matched = {m: f[m] * book[m] for m in f}
        pp_m, pp_u = 0.0, 0.0
        for m in f:
            if weekend and specs[m].weekend <= 0:
                continue  # The same holds for the matched part, so `R` never exceeds the per-position requirement.
            pp = staircase(specs[m].bands, book[m], max(tier_floor, specs[m].weekend if weekend else 0.0))
            pp_m = pp_m + f[m] * pp
            pp_u = pp_u + (1.0 - f[m]) * pp
        grid = _grid(g, matched, weekend) + closing_cost(specs, matched, params.level)
        total = total + pp_u + np.minimum(pp_m, np.maximum(phi * pp_m, grid))
    return np.maximum(total, tier_floor * gross) if tier_floor else total
