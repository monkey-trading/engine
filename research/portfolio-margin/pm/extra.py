"""This module runs five checks that stand apart from the groups stage.

- `crisis_days` compares the worst days of the long history with a hedged pair's requirement.
- `alternatives` compares per-position margin with three other requirements.
- `bounds` gives the shocks under stricter standards, and how far the shocks would have to rise before a
  hedged pair needs its per-position requirement.
- `outage` measures the house's result when one member of a hedged pair is shut.
- `implied_horizon` gives the horizon that each market's first margin band stands for.

This module does not fit the groups, which `groups` does. The `checks` and `outage` stages of `run.py` call it.
"""

import numpy as np

from pm import calibrate, checks, daily, horizon, model, sim
from pm.context import SEED, TIER_FLOORS, Ctx
from pm.groups import test_sizes


def crisis_days(ctx: Ctx, params: model.Params, top: int = 12) -> list[dict]:
    """Returns the `top` worst days of the history from 2016 for each group in `params`.

    The days are ranked by the factor's move and by a pair's hedge residual.

    The pair is the first two members, hedged by loading. A row gives the day's move of the factor and of the
    pair per unit of its long leg. It also gives the pair's loss on that day, as a multiple of its equity at the
    close-out trigger, of its requirement and of its per-position requirement. The pair's size is the upper limit
    of the first band. An extra row per group gives the 99.5% quantile of each move over the whole history.
    """
    dates, syms, x = daily.load()
    rows = []
    for g in params.groups:
        cols = [syms.index(m) for m in g.members]
        d, r = daily.returns_dated(dates, x, cols)
        f = r.mean(axis=1)
        a, b = g.members[0], g.members[1]
        size = ctx.specs[a].bands[0][0]
        book = {a: np.array([size]), b: np.array([-g.beta[a] * size / g.beta[b]])}
        R = float(model.requirement(ctx.specs, params, book)[0])
        pp = float(model.per_position(ctx.specs, book)[0])
        pair = r[:, 0] - (g.beta[a] / g.beta[b]) * r[:, 1]
        order = {"factor": np.argsort(-np.abs(f))[:top], "hedge": np.argsort(-np.abs(pair))[:top]}
        for why, idx in order.items():
            for i in idx:
                loss = abs(pair[i]) * size
                rows.append({"group": g.name, "why": why, "date": d[i], "factor_move": float(f[i]), "pair_move_per_long_leg": float(pair[i]),
                             "pair_loss_over_trigger_equity": loss / (ctx.level * R), "pair_loss_over_R": loss / R, "pair_loss_over_pp": loss / pp})
        cal = {"group": g.name, "why": "history", "date": f"{d[0]}..{d[-1]}", "factor_move": float(np.quantile(np.abs(f), 0.995)),
               "pair_move_per_long_leg": float(np.quantile(np.abs(pair), 0.995))}
        rows.append(cal)
    return rows


def alternatives(ctx: Ctx, params: model.Params) -> list[dict]:
    """Compares, on hedged pairs, the per-position requirement with three other requirements.

    The pair is the first two members, hedged by loading, at the first three test sizes. The other requirements
    are the per-position requirement less half of the smaller leg's, the factor grid (`model.requirement`), and
    a scenario requirement. The scenario requirement is the empirical `q` quantile of the loss over the horizon,
    with the fills' spread cost, divided by the close-out level and capped at the per-position requirement.
    Each row gives the rate and the excess of loss past the balance at the horizon and at one hour.
    """
    rows = []
    for g in params.groups:
        _, rr = ctx.hr.joint_hours(g.members)
        sym = np.vstack([rr, -rr])
        xs = {"h": sym * ctx.scale, "hour": sym}
        a, b = g.members[0], g.members[1]
        for size in test_sizes(ctx.specs[a])[:3]:
            n = checks.pair_book(g.members, g.beta, a, b, size, 1.0)
            book = {m: np.array([v]) for m, v in zip(g.members, n)}
            pp = float(model.per_position(ctx.specs, book)[0])
            legs = [float(model.per_position(ctx.specs, {m: book[m]})[0]) for m in (a, b)]
            cost = sum(float(model.spread_cost(ctx.specs[m], np.abs(book[m]))[0]) for m in (a, b))
            loss = -(xs["h"] @ n) + cost
            scenario = float(np.quantile(loss, ctx.q)) / ctx.level
            req = {"bands": pp, "spread_credit_50pct": pp - 0.5 * min(legs), "factor_grid": float(model.requirement(ctx.specs, params, book)[0]),
                   "scenario_grid": min(pp, scenario)}
            for name, R in req.items():
                row = {"group": g.name, "pair": f"{a}/{b}", "size": size, "requirement_name": name, "R": R, "R_over_pp": R / pp}
                for tag, x in xs.items():
                    rate, ex = checks.tail_excess(x, n, ctx.level * R, cost)
                    row[f"rate_{tag}"], row[f"excess_{tag}"] = rate, ex / np.abs(n).sum()
                rows.append(row)
    return rows


def bounds(ctx: Ctx, params: model.Params) -> list[dict]:
    """Returns the shocks of each group under stricter standards, and the multiple of the shocks that reaches the
    per-position requirement.

    The shocks are computed as `calibrate.hourly_fit` computes them, for each pair of quantile and horizon in the
    loop. The multiple is the factor by which the shock part of the grid would have to rise. At that point a
    hedged pair at the first band's upper limit needs its per-position requirement. The quantile and horizon
    pairs are those in the loop.
    """
    tab = horizon.table()
    rows = []
    for g in params.groups:
        _, r = ctx.hr.joint_hours(g.members)
        f, beta, e = calibrate.fit(r)
        a, b = g.members[0], g.members[1]
        size = ctx.specs[a].bands[0][0]
        book = {a: np.array([size]), b: np.array([-g.beta[a] * size / g.beta[b]])}
        pp = float(model.per_position(ctx.specs, book)[0])
        shock_part = float(model.model_term(ctx.specs, params, book)[0] - model.closing_cost(ctx.specs, book, ctx.level)[0])
        k = (pp - float(model.closing_cost(ctx.specs, book, ctx.level)[0])) / shock_part
        for q, h in ((ctx.q, ctx.h), (0.999, ctx.h), (ctx.q, 300), (0.999, 300), (ctx.q, 3600)):
            s = horizon.ratio(tab, h, q) / ctx.level
            row = {"group": g.name, "q": q, "horizon_s": h}
            for i, m in enumerate(g.members[:6]):
                row[f"rho_{m}"] = calibrate.up(np.quantile(np.abs(e[:, i]), q) * s / abs(beta[i]))
            row["multiple_to_per_position_pair"] = k
            rows.append(row)
    return rows


def outage(ctx: Ctx, params: model.Params, lengths=(4, 24, 72, 168), accounts: int = 600) -> list[dict]:
    """Returns the house's result when the second member of a hedged pair is shut.

    The function runs each length in `lengths`, in hours.

    A member can be shut by an outage, a halt or a blocked corporate action. One account holds a pair hedged by
    loading, and another account holds its opposite. The function draws `accounts` start hours at random. Both
    accounts open at each start hour.

    While the member is shut, its leg stays at its last mark and cannot close. The other leg closes when its
    account's equity falls below the close-out level's share of the requirement. The shut leg then stays open
    alone. The shut leg's moves arrive when the outage ends, and both legs close by the normal rule from then on.

    A row gives the pair's house result per gross notional. A positive result is a gain of the house. A client's
    loss is capped at its balance. The row gives the mean over all start hours, and the lowest, which is the
    start that an operator who picked the timing would choose. It also gives the share of start hours with a
    loss past a balance, and the mean loss past balance per gross notional.
    """
    rows = []
    rng = np.random.default_rng(SEED)
    for g in params.groups:
        a, b = g.members[0], g.members[1]
        members = [a, b]
        w = sim.Window(ctx.hr, members)
        starts = rng.choice(w.starts, accounts)
        size = ctx.specs[a].bands[0][0]
        n0 = np.tile(checks.pair_book(members, g.beta, a, b, size, 1.0), (accounts, 1))
        for rule in ("bands", "portfolio"):
            for tier, floor in ((0, 0.05), (2, 0.0)):
                for L in lengths:
                    res = [sim.simulate_shut(w, ctx.specs, params, rule, members, s * n0, starts, floor, L, ctx.level) for s in (1.0, -1.0)]
                    pair = res[0]["house"] + res[1]["house"]
                    gross = res[0]["gross"] + res[1]["gross"]
                    rows.append({"group": g.name, "rule": rule, "tier": tier, "outage_hours": L,
                                 "house_per_gross_mean": float((pair / gross).mean()), "house_per_gross_worst": float((pair / gross).min()),
                                 "past_balance_share": float(((res[0]["past_balance"] + res[1]["past_balance"]) > 1e-9).mean()),
                                 "past_balance_per_gross_mean": float(((res[0]["past_balance"] + res[1]["past_balance"]) / gross).mean())})
    return rows


def implied_horizon(ctx: Ctx) -> list[dict]:
    """Returns, for each market, the horizon over which the `q` quantile of its move equals the close-out level's
    share of its first margin band.

    That horizon is what the lone-position band stands for. The function takes a move over `s` seconds to be
    the hour's move times the square root of `s / 3600`. It does not use the ratio from the grids. The result is
    at most 10 hours, or 36,000 seconds.
    """
    rows = []
    for s, spec in ctx.specs.items():
        r = ctx.hr.hour_ret[:, ctx.hr.index[s]]
        q1h = float(np.quantile(np.abs(r[np.isfinite(r)]), ctx.q))
        move = ctx.level * spec.bands[0][1]
        rows.append({"market": s, "class": spec.asset_class, "first_band_bps": spec.bands[0][1] * 1e4, "move_at_trigger_bps": move * 1e4,
                     "hour_quantile_bps": q1h * 1e4, "implied_horizon_s": 3600 * min((move / q1h) ** 2, 10.0)})
    return rows
