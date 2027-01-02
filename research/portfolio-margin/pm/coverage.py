"""This module measures whether the final requirement covers the books' losses.

It also measures the leverage that the requirement gives a lone position.

A book is covered when the move over the horizon costs it no more than its equity at the close-out trigger.
The cost includes the typical spreads of the fills that close the book. The equity at the trigger is `level * R`.
Under the bands rule, `R` is the per-position requirement at the market's bands. Under the portfolio rule, `R`
is what `model.requirement` gives, with the cap, the floor share and the closing costs at the ceilings.

Over a weekend gap, the check at the gap's start compares equity with the weekend requirement in full. An
account that stays open therefore holds at least the larger of `level * R` and that requirement. The portfolio
rule uses the weekend shocks of a grouped market over a gap. In protocol version `V60` and later, a market with
no weekend margin has no gap. Under both rules, only a market with a weekend rate has a weekend requirement.

The moves are the hours in which every member was open, each with both signs. Each hour's return vector is
scaled by the horizon's ratio to the hour (`calibrate`). The sample keeps the joint distribution of the data,
and does not add the members' marginal quantiles. The weekend check uses a sample of its own. It is the weekend
gaps that `calibrate.weekend_events` returns, with both signs and no scaling.

A book's rate is the share of sampled moves that exceed its equity. A book meets the standard when its rate is
at most `1 - q`.

This module does not set the shocks or the floor shares, which `calibrate` and `groups` do.
"""

import numpy as np

from pm import calibrate, checks, model
from pm.context import Ctx, SEED
from pm.groups import test_sizes


def book_dict(members, n):
    """Returns the book `n`, with one entry for each member, as a dictionary of one-element arrays."""
    return {m: np.array([x]) for m, x in zip(members, n)}


def typical_cost(specs, members, n) -> float:
    """Returns the spread cost of filling every position of the book `n`, at the market's spread bands."""
    return float(sum(model.spread_cost(specs[m], np.array([abs(x)]))[0] for m, x in zip(members, n)))


def books_for(ctx: Ctx, g: model.Group, rng) -> list[tuple[str, list[str], np.ndarray]]:
    """Returns the books tested for the group `g`, each as its kind, its members and its positions.

    For each size in `test_sizes` there is a lone position in each member, pairs hedged by half and in full,
    and one random basket. The sizes come from the first member's first band. The pairs use the first three
    members.
    """
    out = []
    mem = g.members[:3] if len(g.members) > 3 else g.members
    for size in test_sizes(ctx.specs[g.members[0]]):
        for m in g.members:
            n = np.zeros(len(g.members))
            n[g.members.index(m)] = size
            out.append(("lone", g.members, n))
        for hedge in (0.5, 1.0):
            for i, a in enumerate(mem):
                for b in mem[i + 1 :]:
                    out.append((f"pair_h{hedge}", g.members, checks.pair_book(g.members, g.beta, a, b, size, hedge)))
        out.append(("basket", g.members, checks.basket_book(g.members, g.beta, rng, size, 1.0)))
    return out


def measure(ctx, g, params, rule, members, n, x_by_horizon, weekend_x):
    """Returns the requirement, and the loss rate and excess, of the book `n` under `rule`.

    The rule is `bands` or `portfolio`.

    The rate and excess are measured on each set of moves in `x_by_horizon`. They are also measured on the
    weekend gaps `weekend_x`, when there are any.
    """
    book = book_dict(members, n)
    pp = float(model.per_position(ctx.specs, book)[0])
    R = pp if rule == "bands" else float(model.requirement(ctx.specs, params, book)[0])
    cost = typical_cost(ctx.specs, members, n)
    gross = float(np.abs(n).sum())
    row = {"rule": rule, "gross": gross, "pp": pp, "R": R, "R_over_pp": R / pp}
    for tag, x in x_by_horizon.items():
        rate, ex = checks.tail_excess(x, n, ctx.level * R, cost)
        row[f"rate_{tag}"], row[f"excess_{tag}"] = rate, ex / gross
    if weekend_x is not None and len(weekend_x):
        # At a weekend gap's start, the check compares equity with the weekend requirement in full. Before the gap,
        # the close-out level's share of the requirement applies. The least equity of an account that stays open
        # is the larger of the two. Under the bands rule, a market with no weekend rate has no weekend requirement.
        Rw = sum(model.staircase(ctx.specs[m].bands, book[m], ctx.specs[m].weekend)[0] for m in members if ctx.specs[m].weekend > 0) if rule == "bands" \
            else float(model.requirement(ctx.specs, params, book, 0.0, weekend=True)[0])
        rate, ex = checks.tail_excess(weekend_x, n, max(ctx.level * R, Rw), cost)
        row["rate_weekend"], row["excess_weekend"] = rate, ex / gross
    return row


def run(ctx: Ctx, params: model.Params) -> list[dict]:
    """Returns one row for each group, book and rule, measured at the horizon and at one hour."""
    rng = np.random.default_rng(SEED)
    rows = []
    for g in params.groups:
        _, r = ctx.hr.joint_hours(g.members)
        sym = np.vstack([r, -r])
        xs = {f"h{int(ctx.h)}s": sym * ctx.scale, "h3600s": sym}
        wk = calibrate.weekend_events(ctx.hr, g.members)
        wx = np.vstack([wk, -wk]) if len(wk) else None
        for kind, members, n in books_for(ctx, g, rng):
            for rule in ("bands", "portfolio"):
                rows.append({"group": g.name, "kind": kind, "books": "/".join(f"{m}:{x:.0f}" for m, x in zip(members, n) if x),
                             **measure(ctx, g, params, rule, members, n, xs, wx)})
    return rows


def summarise(rows: list[dict], q: float) -> list[dict]:
    """Returns one row for each group, kind of book and rule.

    A row has the number of books, the mean ratio of the requirement to per-position margin, and the mean of
    each rate. It also has the share of books whose rate is at most `1 - q`.
    """
    out = []
    keys = sorted({(r["group"], r["kind"].split("_")[0] if r["kind"].startswith("pair") else r["kind"], r["rule"]) for r in rows})
    for g, kind, rule in keys:
        sel = [r for r in rows if r["group"] == g and r["rule"] == rule and (r["kind"] == kind or r["kind"].startswith(kind + "_"))]
        row = {"group": g, "kind": kind, "rule": rule, "books": len(sel), "mean_R_over_pp": float(np.mean([r["R_over_pp"] for r in sel]))}
        for k in sel[0]:
            if k.startswith("rate_"):
                v = np.array([r[k] for r in sel if k in r])
                row[f"mean_{k}"] = float(v.mean())
                row[f"share_meeting_{k[5:]}"] = float((v <= 1 - q).mean())
        out.append(row)
    return out


def lone_leverage(ctx: Ctx, params: model.Params, label: str = "proposal") -> list[dict]:
    """Returns the leverage of a lone position in each grouped market, at each tier's floor.

    The sizes run from 10,000 to 200 million USD.

    The leverage is given under the bands and under the rule, and compared with the launch maximum. The launch
    maximum is the largest leverage that the market's bands give at a band's upper limit or at the last band's
    rate.
    """
    rows = []
    sizes = np.geomspace(1e4, 2e8, 41)
    for g in params.groups:
        for m in g.members:
            spec = ctx.specs[m]
            launch_max = max(max(up_to / model.staircase(spec.bands, np.array([up_to]))[0] for up_to, _ in spec.bands if np.isfinite(up_to)), 1 / spec.bands[-1][1])
            for tier, floor in ((0, 0.05), (1, 0.02), (2, 0.0)):
                pp = model.per_position(ctx.specs, {m: sizes}, floor)
                R = model.requirement(ctx.specs, params, {m: sizes}, floor)
                lev_pp, lev_R = sizes / pp, sizes / R
                i = int(np.argmax(lev_R / lev_pp))
                rows.append({"params": label, "phi": params.phi if params.phi is not None else "per group", "group": g.name, "market": m, "tier": tier, "launch_max_leverage": launch_max,
                             "max_leverage_bands": float(lev_pp.max()), "max_leverage_rule": float(lev_R.max()),
                             "rule_over_launch": float(lev_R.max() / launch_max), "max_ratio_to_own_bands": float((lev_R / lev_pp).max()),
                             "at_size_usd": float(sizes[i]), "rule_leverage_there": float(lev_R[i]), "bands_leverage_there": float(lev_pp[i])})
    return rows


def ceiling_shortfall(ctx: Ctx) -> list[dict]:
    """Returns one row for each market, naming the bands where its capped requirement cannot pay for a close.

    The close is at the close-spread ceiling. A row names the bands that fall short at the close-out levels
    0.25, 0.5 and 0.75. It also gives the level that the first band needs.

    The cap is the per-position requirement. A close-out at `level` leaves `level * R` to pay for the close. A
    market therefore falls short in a band where `level * rate` is below the ceiling, per unit of notional.
    """
    rows = []
    for s, spec in ctx.specs.items():
        row = {"market": s, "class": spec.asset_class, "ceiling_bps": spec.ceiling * 1e4}
        lo = 0.0
        for i, (up_to, rate) in enumerate(spec.bands):
            row[f"band{i + 1}_bps"] = rate * 1e4
            row[f"band{i + 1}_up_to"] = up_to
        for level in (0.25, 0.5, 0.75):
            r = np.array([rate for _, rate in spec.bands])
            row[f"short_at_{level}"] = "|".join(str(i + 1) for i in np.flatnonzero(level * r < spec.ceiling))
        row["level_needed_first_band"] = spec.ceiling / spec.bands[0][1]
        rows.append(row)
    return rows
