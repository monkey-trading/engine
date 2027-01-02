"""This module holds the stages' arithmetic on the saved simulation runs.

It computes the daily results, the coupon grid, and the income that the notes add to the house.

This module does not run the simulation. `coupon/sim.py` does that, and `coupon/tranche.py` carries a tranche through the results."""

import numpy as np

from coupon import tranche
from coupon.common import YEAR_DAYS
from coupon.tranche import STAKERS_SHARE, Tranche

COUPONS = (0, 200, 400, 600, 800, 1000, 1200, 1600, 2000)  # The coupons in basis points a year, up to the protocol's limit.
SEGMENTS = 4  # The number of independent 90-day paths that are chained into a 360-day year.
YEARS = 20_000  # The number of chained years that are drawn from a run's paths.
SEED = 20261202  # The seed of the random generator that draws the chained years.
EPISODE_DAYS = (7, 14, 28)  # The lengths of the below-floor runs that are counted: a week, half of the redemption notice, and the notice itself.


def daily_results(run: dict) -> tuple[np.ndarray, np.ndarray]:
    """Returns two arrays for an unswept run.

    The first array holds each lane's change in NAV on each day, with shape (paths, lanes, days). The second array holds
    how far each path's lowest hourly NAV fell below its lowest daily close, with shape (paths, lanes).

    The run records the path's hourly low once, and not for each day. The second array is therefore a measure of the path's
    deepest intraday fall only when that fall came below every close. Otherwise, it is an allowance and not a limit. The
    README's section on limits says so."""
    capital = np.asarray(run["capitals"], float)
    nav = np.asarray(run["daily_nav"], float)
    start = np.broadcast_to(capital[None, :, None], nav.shape[:2] + (1,))
    result = np.diff(np.concatenate([start, nav], axis=2), axis=2)
    daily_low = np.minimum(nav.min(axis=2), capital[None, :])
    dip = np.maximum(daily_low - np.asarray(run["min_nav"], float), 0.0)
    return result, dip


def draws(paths: int, years: int = YEARS, segments: int = SEGMENTS, seed: int = SEED) -> np.ndarray:
    """Returns the path that each segment of each chained year takes, as an array with shape (years, segments)."""
    return np.random.default_rng(seed).integers(paths, size=(years, segments))


def summarise(out: dict, base: dict | None = None) -> dict:
    """Returns the measures of one tranche run over chained years. `base` is the same years with no coupon."""
    row = {
        "coupon_paid_mean": float(out["coupon"].mean()),
        "stakers_mean": float(STAKERS_SHARE * out["paid"].mean()),
        "held_days_share": float(out["held"].mean() / (SEGMENTS * 90)),
        "depth_p99": float(np.quantile(out["depth"], 0.99)),
        "depth_max": float(out["depth"].max()),
        "episode_p99_days": float(np.quantile(out["episode"], 0.99)),
        "episode_max_days": int(out["episode"].max()),
        "impaired_paths": float((out["impaired"] > 0).mean()),
        "impaired_p99": float(np.quantile(out["impaired"], 0.99)),
        "impaired_max": float(out["impaired"].max()),
    }
    for d in EPISODE_DAYS:
        row[f"p_episode_{d}"] = tranche.episode_share(out["episode"], d)
    if base is not None:
        row["stakers_cost"] = float(STAKERS_SHARE * (base["paid"].mean() - out["paid"].mean()))
        for d in EPISODE_DAYS:
            row[f"p_episode_{d}_over_none"] = row[f"p_episode_{d}"] - tranche.episode_share(base["episode"], d)
    return row


def coupon_grid(result: np.ndarray, dip: np.ndarray, floor: float, claims: float, coupons=COUPONS, boost_bps: float = 0.0,
                years: int = YEARS, seed: int = SEED) -> dict:
    """Returns one lane's tranche at each coupon in `coupons`, over `years` chained from the lane's paths.

    `result` is the lane's daily results, with shape (paths, days). `boost_bps` is a holder's boost, which multiplies the
    coupon."""
    pick = draws(result.shape[0], years, seed=seed)
    chained, chained_dip = tranche.chain(result, dip, pick)
    base = tranche.run(Tranche(floor, claims, 0.0), chained, chained_dip)
    return {int(c): summarise(tranche.run(Tranche(floor, claims, c * (1 + boost_bps / 1e4)), chained, chained_dip), base) for c in coupons}


def income_rows(run: dict, floor: float) -> list[dict]:
    """Returns one row for each lane of a swept run.

    A row holds the 90-day distribution and the flow that the caps refused. It also holds the notes' marginal return.
    The marginal return is the distribution a year that the lane's extra capital adds over the floor's lane, for each
    dollar of that capital."""
    capital = np.asarray(run["capitals"], float)
    dist = np.asarray(run["distributed"], float).mean(axis=0)
    refused = (np.asarray(run["refused"], float) / np.asarray(run["desired_directional"], float)).mean(axis=0)
    per_year = YEAR_DAYS / 90
    rows = []
    for lane, cap in enumerate(capital):
        notes = cap - floor
        rows.append({"capital": float(cap), "claims": float(notes), "distributed_90d": float(dist[lane]),
                     "distributed_year": float(dist[lane] * per_year), "refused_share": float(refused[lane]),
                     "p_cash_negative": float((np.asarray(run["min_cash"])[:, lane] < 0).mean()),
                     "marginal_return": float((dist[lane] - dist[0]) * per_year / notes) if notes > 0 else 0.0})
    return rows
