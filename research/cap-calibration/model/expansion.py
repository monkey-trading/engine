"""Adds clones of launch markets to the simulation, to test a book of more markets than the launch set.

There is no history for markets beyond the genesis's markets. Each added market is therefore a clone
of a launch market, which is its template. A clone takes the template's margin bands, financing, cap
fraction and session calendar.

A clone's returns follow the template's history with weight `shared`. They follow an independent draw
of the same template's history with the rest of the weight (`prices.build`). The clone therefore
correlates `shared` with its template and `shared ** 2` with another clone of that template. It
correlates `shared` times the template's correlation with any other market.

A clone's flow is its mix share multiplied by `flow_scale`, and `flow_mode` sets the share. The modes
are these:
- `template` gives the clone the template's share.
- `fixed_total` starts from the template's share, then rescales the shares of all markets so that
  their total equals the launch markets' total.
- `tail` gives the clone the smallest share among the listed launch markets of its asset class.

The templates are the launch markets that are quoted in USD. The module draws them by asset class in
the proportions of `class_weights`. Within a class they cycle in launch order, so a run of any length is
the same list extended.

This module does not run the simulation. `model/simulate.py` runs the markets that `expand` returns.
"""

import csv
from dataclasses import replace
from pathlib import Path

import numpy as np

from catalogue import PLANNED_CRYPTO_SYMBOLS
from model.flow import Flow, schedule_key
from model.simulate import KINDS, Markets

# The launch markets that convert at another currency's price are not templates. They are the markets
# quoted in yen, euro and pound. A clone of one would need a currency market of its own.
NOT_TEMPLATES = {"USD-JPY", "DE40", "UK100", "JP225"}
FLOW_MODES = ("template", "fixed_total", "tail")


def asset_classes(derived: Path) -> dict[str, str]:
    with (derived / "market_stats.csv").open() as fh:
        return {r["symbol"]: r["asset_class"] for r in csv.DictReader(fh)}


def template_sequence(symbols: list[str], classes: dict[str, str], class_weights: dict[str, float], count: int) -> list[str]:
    """Returns a list of `count` templates.

    The classes appear in the proportions of `class_weights`. At each step the class with the largest
    deficit comes first, and the first class in `class_weights` wins a tie. Each class cycles through its
    launch markets in order. Raises `ValueError` when a class has no launch market to clone.
    """
    pools = {c: [s for s in symbols if classes[s] == c and s not in NOT_TEMPLATES] for c in class_weights}
    empty = [c for c, pool in pools.items() if not pool]
    if empty:
        raise ValueError(f"no launch market to clone in {empty}")
    total = sum(class_weights.values())
    taken = {c: 0 for c in class_weights}
    out = []
    for i in range(count):
        c = max(class_weights, key=lambda k: class_weights[k] / total * (i + 1) - taken[k])
        out.append(pools[c][taken[c] % len(pools[c])])
        taken[c] += 1
    return out


def tail_share(markets: Markets, classes: dict[str, str], listed: set[str]) -> dict[str, float]:
    """Returns the smallest mix share of the listed launch markets in each asset class.

    A market with no listing on Hyperliquid takes this share (`catalogue.HYPERLIQUID`).
    """
    share = {}
    for s, m in zip(markets.symbols, markets.mix):
        if s in listed:
            share[classes[s]] = min(share.get(classes[s], np.inf), float(m))
    return share


def expand(
    markets: Markets,
    bars: np.ndarray,
    classes: dict[str, str],
    listed: set[str],
    n_markets: int,
    class_weights: dict[str, float],
    shared: float = 0.7,
    flow_mode: str = "template",
    flow_scale: float = 1.0,
) -> tuple[Markets, np.ndarray]:
    """Returns the launch markets plus clones up to `n_markets` markets, and the price bars for them.

    `flow_scale` multiplies the clones' mix share, whichever `flow_mode` sets it. The clones' bars are the
    template's columns repeated. Raises `ValueError` for an unknown `flow_mode` or for fewer markets than
    the launch markets.
    """
    if flow_mode not in FLOW_MODES:
        raise ValueError(f"unknown flow mode {flow_mode}")
    launch = len(markets.symbols)
    if n_markets < launch:
        raise ValueError("fewer markets than the launch markets")
    if n_markets == launch:
        return replace(markets, shared=np.ones(launch)), bars
    templates = template_sequence(markets.symbols, classes, class_weights, n_markets - launch)
    index = np.array([markets.symbols.index(t) for t in templates])
    tails = tail_share(markets, classes, listed)
    mix = markets.mix[index] * flow_scale
    if flow_mode == "tail":
        mix = np.array([tails[classes[t]] for t in templates]) * flow_scale
    out = Markets(
        symbols=markets.symbols + [f"{t}~{k}" for k, t in enumerate(templates, 1)],
        margin_rate=np.concatenate([markets.margin_rate, markets.margin_rate[index]]),
        schedule=markets.schedule + [markets.schedule[i] for i in index],
        cap_bps=np.concatenate([markets.cap_bps, markets.cap_bps[index]]),
        total_cap_bps=markets.total_cap_bps,
        fin_long=np.concatenate([markets.fin_long, markets.fin_long[index]]),
        fin_short=np.concatenate([markets.fin_short, markets.fin_short[index]]),
        mix=np.concatenate([markets.mix, mix]),
        open_hours_per_week=np.concatenate([markets.open_hours_per_week, markets.open_hours_per_week[index]]),
        columns=np.arange(n_markets),
        fx_columns=np.concatenate([markets.fx_columns, np.full(len(index), -1)]),
        fx_invert=np.concatenate([markets.fx_invert, np.zeros(len(index), dtype=bool)]),
        shared=np.concatenate([np.ones(launch), np.full(len(index), shared)]),
    )
    if flow_mode == "fixed_total":
        out = replace(out, mix=out.mix / out.mix.sum() * markets.mix.sum())
    return out, np.concatenate([bars, bars[:, markets.columns[index]]], axis=1)


def with_crypto_bands(markets: Markets, tiers: list[dict]) -> Markets:
    """Returns the launch markets with BTC-USD and ETH-USD on the margin bands `tiers`.

    The function sets each market's first-tier margin rate and its margin schedule. The maximum leverage,
    the close-out trigger, the flow's notional per margin and the order sizes that the caps are tested
    against follow from those two values.
    """
    rate = np.array(markets.margin_rate)
    schedule = list(markets.schedule)
    for symbol in PLANNED_CRYPTO_SYMBOLS:
        i = markets.symbols.index(symbol)
        rate[i] = tiers[0]["bps"] / 1e4
        schedule[i] = schedule_key(tiers)
    return replace(markets, margin_rate=rate, schedule=schedule)


def require_profiles(markets: Markets, flow: Flow) -> None:
    """Checks that every margin schedule in use has the flow's `capped` size and leverage profiles for both kinds.

    A market without them would open nothing, and that would read as safe. Raises `ValueError` naming
    each missing kind and schedule.
    """
    missing = sorted({(kind, key) for key in set(markets.schedule) for kind in KINDS if (kind, "capped", key) not in flow.sizes or (kind, "capped", key) not in flow.leverage})
    if missing:
        raise ValueError(f"no flow profile for margin schedules {missing}; rerun derive-papertrade")
