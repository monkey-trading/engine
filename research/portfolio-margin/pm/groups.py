"""This module fits every candidate group, finds the floor share that each needs, and keeps or drops the group.

Only matched exposure gets the grid's credit (`model.requirement`). The credit is floored at the group's own
share of the matched part's per-position requirement. Unmatched exposure keeps its requirement exactly. The
module therefore calibrates a group's share on hedged books alone, which are a pair hedged in full and a pair
hedged in half. It also runs a lone leg, to confirm that the rule leaves it unchanged.

For each candidate group the module fits the loadings and shocks (`calibrate`). It then tests the group's books
on the account simulator. A group's floor share is the smallest `phi` on a grid of steps of 0.1 at which every
tested book passes two tests. The books are the pairs of `pair_books`, each hedged in full and in half, at three
tiers and four sizes. Under the rule, a book must lose past its balance at most 2 times as often as the same book under
per-position margin, plus 0.2 percentage points. It must also lose at most 2 times as much in size, plus 0.1
basis points of gross. This allowance covers what a fitted model leaves out, which is the gaps of closures, a
break in the loadings, and a jump inside an hour.

A group is dropped when no `phi` below 1 passes. It is also dropped when its offsets save on average no more
than 15% of the fully hedged pairs' initial requirement at tier 2, across those sizes, at its `phi`. Each kept group
keeps its own `phi`. The proposal writes each group's share, and does not take the largest of them.

This module does not write the proposal or run the other stages, which `report` and `run.py` do.
"""

import numpy as np

from pm import calibrate, checks, model, sim
from pm.context import LEVEL, SEED, TIER_FLOORS, Ctx

PHI_GRID = [round(x, 2) for x in np.arange(0.0, 1.0001, 0.1)]
# The allowance for the rate of loss past balance: a multiple of the bands' rate, plus 0.2 percentage points.
RATE_RATIO, RATE_SLACK = 2.0, 0.002
# The allowance for the size of loss past balance: a multiple of the bands' size, plus 0.1 basis points of gross.
SIZE_RATIO, SIZE_SLACK = 2.0, 1e-5
MIN_SAVING = 0.15  # A group is dropped unless its offsets save more than this share of the initial requirement.
ACCOUNTS = 2000  # The number of start hours for each book. Each start hour runs both a long and a short book.
TIERS_USED = (0, 1, 2)  # The volume tiers that the tests run at.


def test_sizes(spec) -> list[float]:
    """Returns the four test sizes for a market.

    The sizes are a quarter of its first band's upper limit, that limit, four times it and 20 times it. The
    largest size is at most 100 million USD.
    """
    b1 = spec.bands[0][0]
    return [b1 / 4, b1, 4 * b1, min(20 * b1, 1e8)]


def fit_all(ctx: Ctx, candidates: dict[str, list[str]]) -> dict:
    """Returns the hourly fit and the weekend fit of each candidate group."""
    out = {}
    for name, members in candidates.items():
        f = calibrate.hourly_fit(ctx.hr, members, ctx.q, ctx.scale, ctx.level)
        w = calibrate.weekend_fit(ctx.hr, members, f["beta"], ctx.q)
        out[name] = {"members": members, "fit": f, "weekend": w}
    return out


def to_group(name: str, d: dict) -> model.Group:
    """Returns the group for a fit, with a floor share of 1, which the tests then replace."""
    w = d["weekend"]
    return model.Group(name, d["members"], d["fit"]["beta"], 0.0, d["fit"]["rho"], 1.0, 0.0, w.get("rho", {}))


def pair_books(g: model.Group) -> list[tuple[str, str]]:
    """Returns the pairs that the tests use.

    A pair is the first two members. A group of three or more members also has the first and third.
    """
    return [(g.members[0], g.members[1])] + ([(g.members[0], g.members[2])] if len(g.members) > 2 else [])


def books(ctx: Ctx, g: model.Group):
    """Yields the books tested, each as its two members, its size and its hedge.

    Each pair is hedged in full and in half. It is also run with the second leg left out.
    """
    for a, b in pair_books(g):
        for size in test_sizes(ctx.specs[a]):
            for hedge in (1.0, 0.5, 0.0):  # In full, in half, and a lone leg, which the rule leaves unchanged.
                yield [a, b], size, hedge


def evaluate(ctx: Ctx, g: model.Group, phis=PHI_GRID) -> list[dict]:
    """Returns one row for each book, tier and `phi`.

    A row gives the loss past balance under the rule and under the bands, on the same books and start hours.
    """
    rows = []
    windows = {}
    for members, size, hedge in books(ctx, g):
        key = tuple(members)
        if key not in windows:
            windows[key] = sim.Window(ctx.hr, members)
        w = windows[key]
        starts = np.random.default_rng(SEED).choice(w.starts, ACCOUNTS)
        # Each book runs long and short, so that a market's drift over the window favours neither side.
        starts = np.concatenate([starts, starts])
        book = checks.pair_book(members, g.beta, members[0], members[1], size, hedge)
        n0 = np.vstack([np.tile(book, (ACCOUNTS, 1)), np.tile(-book, (ACCOUNTS, 1))])
        for tier in TIERS_USED:
            floor = TIER_FLOORS[tier]
            r_b = sim.simulate(w, ctx.specs, model.Params([g], 1.0), "bands", members, n0, starts, floor, ctx.level)
            # A lone leg runs only at a floor share of 0, the rule's loosest.
            for phi in (phis if hedge > 0 else (0.0,)):
                r_p = sim.simulate(w, ctx.specs, model.Params([g], phi), "portfolio", members, n0, starts, floor, ctx.level)
                rows.append({"pair": "/".join(members), "size": size, "hedge": hedge, "tier": tier, "phi": phi, **summary(r_b, "bands"),
                             **summary(r_p, "port"), "saving": float(1 - (r_p["e0"] / r_b["e0"]).mean())})
    return rows


def summary(r: dict, tag: str) -> dict:
    """Returns five figures of a simulation `r`, with keys that start with `tag`.

    The figures are the share closed out, the loss rate, the loss size, the house result and the mean leverage.
    The size and the house result are per gross notional.
    """
    gross = r["gross"].sum()
    return {f"{tag}_closed": float(r["closed_out"].mean()), f"{tag}_rate": float((r["past_balance"] > 1e-9).mean()),
            f"{tag}_size": float(r["past_balance"].sum() / gross), f"{tag}_house": float(r["house"].sum() / gross),
            f"{tag}_leverage": float((r["gross"] / r["e0"]).mean())}


def passes(rows: list[dict], ratio: float = RATE_RATIO) -> bool:
    """Returns whether every hedged book passes both tests at the allowance `ratio`."""
    rows = [r for r in rows if r["hedge"] > 0]
    return all(r["port_rate"] <= ratio * r["bands_rate"] + RATE_SLACK and r["port_size"] <= ratio * r["bands_size"] + SIZE_SLACK for r in rows)


def floor_share(rows: list[dict], ratio: float = RATE_RATIO) -> float:
    """Returns the smallest share on the grid at which every tested book passes at `ratio`, or 1.0 if none does."""
    for phi in PHI_GRID:
        if passes([r for r in rows if r["phi"] == phi and r["hedge"] > 0], ratio):
            return phi
    return 1.0


def saving(rows: list[dict], phi: float) -> float:
    """Returns the mean saving of the hedged books' initial requirement at `phi`.

    The saving is measured on the books hedged in full, at tier 2, which has no margin floor.
    """
    sel = [r["saving"] for r in rows if r["phi"] == phi and r["tier"] == 2 and r["hedge"] == 1.0]
    return float(np.mean(sel))


def run(ctx: Ctx, candidates: dict[str, list[str]]) -> dict:
    """Returns the result of the stage, which is the fits, the floor shares and whether each group is kept.

    The result also has the saving at each allowance and the rows of every test.
    """
    fits = fit_all(ctx, candidates)
    out = {"quantile": ctx.q, "horizon_s": ctx.h, "level": ctx.level, "horizon_scale": ctx.scale, "groups": {}}
    rows, table = {}, []
    for name, d in fits.items():
        g = to_group(name, d)
        rows[name] = evaluate(ctx, g)
        f = d["fit"]
        phi = float(floor_share(rows[name]))
        sv = saving(rows[name], phi)
        by = {str(r): float(floor_share(rows[name], r)) for r in (1.0, 1.5, 2.0, 3.0)}
        kept = phi < 1.0 and sv > MIN_SAVING
        out["groups"][name] = {
            "members": g.members, "kept": kept, "phi": phi, "saving_at_phi": float(sv), "phi_by_allowance": by,
            "reason": "kept" if kept else ("dropped: no floor share below 1 keeps its hedged books' loss past balance within the allowance" if phi >= 1.0
                                          else f"dropped: at its floor share {phi} its offsets save {sv:.0%} of the matched requirement, no more than {MIN_SAVING:.0%}"),
            "beta": g.beta, "rho": g.rho, "weekend": d["weekend"],
            "fit": {"hours": f["hours"], "beta_halves": f["beta_halves"], "r2": f["r2"],
                    "factor_move_hour": f["factor_hour"], "rho_move_hour": f["rho_hour"]},
        }
        for allowance, p in by.items():
            for r in rows[name]:
                if r["phi"] == p and r["hedge"] == 1.0:
                    table.append({"group": name, "allowance": float(allowance), "phi": p, "pair": r["pair"], "size": r["size"], "tier": r["tier"], "saving": r["saving"]})
        lone = [r for r in rows[name] if r["hedge"] == 0.0]
        out["groups"][name]["lone_unchanged"] = {"max_abs_rate_diff": max(abs(r["port_rate"] - r["bands_rate"]) for r in lone),
                                                 "max_abs_leverage_diff": max(abs(r["port_leverage"] - r["bands_leverage"]) for r in lone)}
    out["rows"] = [{"group": n, **r} for n in out["groups"] for r in rows[n]]
    out["saving_table"] = table
    return out
