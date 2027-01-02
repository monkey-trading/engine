"""Measures every attack on one sampled hour. This is the unit of work that `run.py` spreads over its workers.

`all_rows` receives one hour's price grids, and the client flow of its market at each flow scale. It runs the
attacks of the other `model` files with each of their configurations. It returns one flat row for each
configuration. A row records its attack, its market, its hour and its stratum, and then the measures of the
configuration.

The rows are either in per-unit terms, or in dollars of client flow. Per-unit terms are a dollar of the
operator's position, or a dollar on each side of its pairs. Dollars of client flow are at the flow scale that the
row records. `model/report.py` scales the rows and totals them over the year.

The attacks are:
- latency arbitrage (`latency_rows`);
- skimming client fills (`skim_rows`);
- the held sync (`hold_rows`);
- unpricing a market across a move (`unprice_rows`);
- momentum after a fast minute (`drift_rows`);
- the divergence between the venues (`divergence_rows`);
- the headline measures again on an index that is held where the venues diverge (`clamped_rows`).

This module does not total the rows over hours, which `model/report.py` does.
"""

import numpy as np

from model import hold, latency, skim, stress, unprice
from model.flow import MarketFlow
from model.paths import Hour, divergence_clamped

# The operator's decision interval in the latency attack, in seconds.
DECIDE_S = 0.25
# Latency arbitrage: the lags in seconds, the extra spreads in bps, and whether the operator launders its toxicity
# score. A launderer pays no toxicity add-on. The attack is run with each combination.
LAGS_S = (0.25, 0.5, 1, 2, 3, 5, 8, 15)
EXTRA_BPS = (0, 0.5, 1, 2, 3, 5, 10)
# Other decision intervals in seconds. They are run at a lag of 3 s, with no extra spread and with a laundered score.
DECIDE_SENSITIVITY_S = (0.1, 1.0)
# Skimming: the lags and the delays in seconds at which the bound and the causal measures are computed.
SKIM_LAGS_S = (0.25, 1, 2, 3, 5, 8)
SKIM_DELAYS_S = (0, 1, 3, 10, 30)
# The pairs of a lag and a delay, in seconds, at which the sequenced schedule is computed. The schedule is computed
# only at delays of 0 and 1 s, which an order can take without being noticed.
SEQUENCED = ((1, 0), (2, 0), (3, 0), (3, 1))
# The held sync: the holds in seconds, measured at a lag of 3 s, and the lags in seconds at which the hold of 5 s is
# measured. A trade starts every `HOLD_EVERY_S` seconds.
HOLDS_S = (1, 2, 5, 10, 30)
HOLD_LAGS_S = (0.25, 1, 3)
HOLD_EVERY_S = 10
# Unpricing: the maximum lengths of an unpriced spell in seconds.
SPELLS_S = (5, 15, 30, 60, 120, 300)
# The margin rates that the legs of a pair post on BTC-USD and ETH-USD. The genesis rate is 1%, a leverage of 100x.
# The other rates are 2% and 5%, which are leverages of 50x and 20x.
PAIR_MARGINS = (0.01, 0.02, 0.05)
# The moves, as fractions of the price over the trigger window of `model/unprice.py`, that start a spell in the
# causal rule.
TRIGGERS = (0.001, 0.002, 0.004)
# The margin rate that the legs of a pair post on each market at genesis.
MARGIN = {"BTC-USD": 0.01, "ETH-USD": 0.01, "SOL-USD": 0.10}
# Momentum: the sizes in bps of the move over the trailing minute that count as fast, and the times in seconds over
# which the move after that minute is measured.
DRIFT_THETA_BPS = (25, 50, 100)
DRIFT_AHEAD_S = (5, 30, 60, 300)


def base(h: Hour) -> dict:
    """Returns the fields that identify the hour of a row: its market, its hour and its stratum."""
    return {"market": h.market, "hour": h.hour, "stratum": h.stratum}


def latency_rows(h: Hour) -> list[dict]:
    """Returns the latency arbitrage rows of the hour `h`. They cover every combination of lag, extra spread and
    laundering, and the other decision intervals. One more row does not charge the stress levels' minimum spread."""
    rows = []
    for lag in LAGS_S:
        for extra in EXTRA_BPS:
            for launder in (True, False):
                out = latency.arbitrage(h.x, h.step_s, h.lead, DECIDE_S, lag, extra, launder)
                rows.append({**base(h), "attack": "latency", "lag_s": lag, "extra_bps": extra, "launder": launder, "decide_s": DECIDE_S, "stress": True, **out})
    for decide in DECIDE_SENSITIVITY_S:
        out = latency.arbitrage(h.x, h.step_s, h.lead, decide, 3, 0, True)
        rows.append({**base(h), "attack": "latency", "lag_s": 3, "extra_bps": 0, "launder": True, "decide_s": decide, "stress": True, **out})
    out = latency.arbitrage(h.x, h.step_s, h.lead, DECIDE_S, 3, 0, True, stress=False)
    rows.append({**base(h), "attack": "latency", "lag_s": 3, "extra_bps": 0, "launder": True, "decide_s": DECIDE_S, "stress": False, **out})
    return rows


def skim_rows(h: Hour, flows: dict[float, MarketFlow]) -> list[dict]:
    """Returns the skimming rows of the hour `h`, for each flow scale in `flows`. The arrivals and sizes of the
    client fills are drawn with a random generator that is seeded by the hour and the scale. The bound and the
    causal measures are computed at flow scale 1 only. Per fill they are the same at every scale. The
    sequenced schedule depends on the flow, so it is computed at every scale."""
    rows = []
    span = h.analysis
    for scale, f in flows.items():
        rng = np.random.default_rng([h.hour, int(scale * 10), 549])
        at, side = skim.arrivals(rng, f.fills_per_second, span.start, span.stop - span.start, h.step_s)
        size = f.sample_sizes(rng, len(at))
        notional = float(size.sum())
        for lag in SKIM_LAGS_S:
            for delay in SKIM_DELAYS_S:
                lg, dl = h.steps(lag), h.steps(delay)
                for kind, fn in (("bound", skim.bound), ("causal", skim.causal)):
                    if scale != 1.0:
                        continue
                    g = fn(h.x, at, side, lg, dl)
                    rows.append({**base(h), "attack": "skim", "kind": kind, "scale": scale, "lag_s": lag, "delay_s": delay,
                                 "fills": len(at), "notional": notional, "usd": float((size * g).sum()),
                                 "mean_bps": float(g.mean() * 1e4), "sd_bps": float(g.std() * 1e4)})
        for lag, delay in SEQUENCED:
            g = skim.schedule(h.x, at, side, size, h.steps(lag), h.steps(delay))
            rows.append({**base(h), "attack": "skim", "kind": "sequenced", "scale": scale, "lag_s": lag, "delay_s": delay,
                         "fills": len(at), "notional": notional, "usd": float((size * g).sum()),
                         "mean_bps": float(g.mean() * 1e4), "sd_bps": float(g.std() * 1e4)})
    return rows


def hold_rows(h: Hour) -> list[dict]:
    """Returns the held sync rows of the hour `h`: the mean result of a trade that starts every `HOLD_EVERY_S`
    seconds, for each configuration of lag and hold."""
    rows = []
    span = h.analysis
    starts = np.arange(span.start, span.stop, h.steps(HOLD_EVERY_S))
    configs = [(3, H) for H in HOLDS_S] + [(lag, 5) for lag in HOLD_LAGS_S if lag != 3]
    for lag, hold_s in configs:
        out = hold.option(h.x, starts, h.steps(lag), h.steps(hold_s))
        rows.append({**base(h), "attack": "hold", "lag_s": lag, "hold_s": hold_s, "uses": len(starts),
                     "held": float(out["held"].mean()), "without": float(out["without"].mean()),
                     "now": float(out["now"].mean()), "kill_share": float(out["kill"].mean())})
    return rows


def unprice_rows(h: Hour) -> list[dict]:
    """Returns the unpricing rows of the hour `h`. For each margin rate and each spell length, the rows give the
    best spell in hindsight and the spells of the causal rule at each trigger. SOL-USD uses its own margin rate
    only."""
    rows = []
    span = h.analysis
    margins = (MARGIN[h.market],) if h.market == "SOL-USD" else PAIR_MARGINS
    # Opening a pair pays the stress level's minimum spread on both legs, at the level at that moment. The level is
    # read once a second.
    every = h.steps(1.0)
    level_spread = stress.min_spread(h.x[::every], 1.0)
    open_cost = 2 * np.repeat(level_spread, every)[: len(h.x)]
    for m in margins:
        for spell in SPELLS_S:
            best, _ = unprice.best_spell(h.x, span.start, span.stop - span.start, h.steps(spell), m, open_cost)
            rows.append({**base(h), "attack": "unprice", "kind": "best", "margin": m, "spell_s": spell, "trigger": None,
                         "payoff": best, "spells": int(best > 0), "paying": int(best > 0), "unpriced_s": float(spell if best > 0 else 0)})
            for trig in TRIGGERS:
                out = unprice.causal_spells(h.x, span.start, span.stop - span.start, h.step_s, h.steps(spell), h.steps(3), m, trig, open_cost)
                rows.append({**base(h), "attack": "unprice", "kind": "causal", "margin": m, "spell_s": spell, "trigger": trig, **out})
    return rows


def drift_rows(h: Hour) -> list[dict]:
    """Returns the momentum rows of the hour `h`, computed on a grid of one second. A second counts as an event
    when the index has moved at least `theta` bps over the trailing minute. Each row is for one `theta` and one time
    `ahead`. It gives the number of events, and the sum of the move over the next `ahead` seconds. A move counts as
    positive in the direction of the minute's move. The row also gives the sum of the squares of those moves."""
    rows = []
    every = h.steps(1.0)
    x = h.x[::every]
    lo = h.lead // every
    hi = lo + 3600
    t = np.arange(lo, hi)
    past = x[t] - x[t - 60]
    for theta in DRIFT_THETA_BPS:
        fast = np.abs(np.expm1(past)) * 1e4 >= theta
        for ahead in DRIFT_AHEAD_S:
            ok = fast & (t + ahead < len(x))
            nxt = (x[t[ok] + ahead] - x[t[ok]]) * np.sign(past[ok])
            rows.append({**base(h), "attack": "drift", "theta_bps": theta, "ahead_s": ahead,
                         "events": int(ok.sum()), "sum_bps": float(nxt.sum() * 1e4), "sum_sq_bps": float((nxt**2).sum() * 1e8)})
    return rows


def divergence_rows(h: Hour) -> list[dict]:
    """Returns one row for the hour `h`. It gives the share of the seconds in which the last trades of the two
    venues are at least 16 bps apart, and the share in which they are at least 24 bps apart. It also gives the 99th
    percentile of the distance in bps. The row checks the decision to leave the divergence trigger out of the stress
    model. Kraken's last trade lags Kraken's book, so the shares are higher than they would be for the books."""
    every = h.steps(1.0)
    lo = h.lead // every
    c, k = h.x[::every][lo : lo + 3600], h.kraken[::every][lo : lo + 3600]
    gap = np.abs(np.expm1(c - k)) * 1e4
    return [{**base(h), "attack": "divergence", "level1_share": float((gap >= 16).mean()),
             "level2_share": float((gap >= 24).mean()), "p99_bps": float(np.percentile(gap, 99))}]


# The divergence limit in bps of the crypto markets in `config/production-genesis.toml`. The clamped sensitivity uses it.
DIVERGENCE_BPS = 25


def clamped_rows(h: Hour, flows: dict[float, MarketFlow]) -> list[dict]:
    """Returns the rows of the headline measures on a second index. That index is held at its last value wherever
    Coinbase's last trade is further than `DIVERGENCE_BPS` from Kraken's (`paths.divergence_clamped`). A print or
    sweep on one venue alone, which the engine's two-venue index would not show, then counts as an unpriced spell.

    The measures are:
    - latency arbitrage, with and without laundering, at a lag of 3 s;
    - skimming by the sequenced schedule, at flow scale 1, a lag of 3 s and no delay;
    - for every market but SOL-USD, the best unpriced spell of 60 s and of 300 s, and the causal spell of 300 s at a
      trigger of 40 bps, with a margin of 1%."""
    from dataclasses import replace

    c = replace(h, x=divergence_clamped(h.x, h.kraken, DIVERGENCE_BPS))
    rows = []
    for launder in (True, False):
        out = latency.arbitrage(c.x, c.step_s, c.lead, DECIDE_S, 3, 0, launder)
        rows.append({**base(h), "attack": "clamped", "measure": f"latency {'laundered' if launder else 'add-on paid'}", "value": out["pnl"]})
    span = c.analysis
    f = flows[1.0]
    rng = np.random.default_rng([h.hour, 10, 549])
    at, side = skim.arrivals(rng, f.fills_per_second, span.start, span.stop - span.start, c.step_s)
    size = f.sample_sizes(rng, len(at))
    g = skim.schedule(c.x, at, side, size, c.steps(3), 0)
    rows.append({**base(h), "attack": "clamped", "measure": "skim sequenced", "value": float((size * g).sum()), "notional": float(size.sum())})
    if h.market != "SOL-USD":
        every = c.steps(1.0)
        open_cost = 2 * np.repeat(stress.min_spread(c.x[::every], 1.0), every)[: len(c.x)]
        for spell in (60, 300):
            best, _ = unprice.best_spell(c.x, span.start, span.stop - span.start, c.steps(spell), 0.01, open_cost)
            rows.append({**base(h), "attack": "clamped", "measure": f"unprice best {spell} s", "value": best})
        out = unprice.causal_spells(c.x, span.start, span.stop - span.start, c.step_s, c.steps(300), c.steps(3), 0.01, 0.004, open_cost)
        rows.append({**base(h), "attack": "clamped", "measure": "unprice causal 300 s 40 bps", "value": out["payoff"]})
    return rows


def all_rows(args) -> list[dict]:
    """Returns every row of every attack for one hour. `args` is a pair of the hour and the market's flow at each
    scale. The function takes one argument so that a worker pool can map it over the pairs."""
    h, flows = args
    return (latency_rows(h) + skim_rows(h, flows) + hold_rows(h) + unprice_rows(h) + drift_rows(h) + divergence_rows(h)
            + clamped_rows(h, flows))
