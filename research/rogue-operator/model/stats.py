"""The stratified estimator: a year's total from hours that are sampled by volatility stratum.

Each market's year of hours is split into strata by hourly volatility (`derive/sample.py`), and a few hours are
drawn from each. The estimator receives a quantity `y` that is measured on each sampled hour. It estimates the
year's total as `sum_k N_k * mean(y_k)`, where `N_k` is the number of hours in stratum `k`. This estimate is
unbiased whatever the strata are. It is much tighter than a simple random sample when `y` is concentrated in the
busiest hours. The total is then scaled from the hours that the candles cover to a whole year of `HOURS_PER_YEAR`
hours.

The uncertainty comes from a stratified bootstrap. Each replicate redraws each stratum's sampled hours with
replacement, and the 95% interval runs from the 2.5th to the 97.5th percentile of the replicate totals. With ten
or twelve hours in a stratum, the interval is approximate, and the spread of the top stratum dominates it.

`ratio` gives the ratio of two year totals, and `combine` gives the sum of year totals over markets. Neither
function measures anything. The attack models do that, and `model/report.py` calls this module on their results.
"""

from dataclasses import dataclass

import numpy as np

# The number of hours in a year of 365 days.
HOURS_PER_YEAR = 8760
# The number of bootstrap replicates that each estimate draws.
BOOTSTRAP = 10_000


@dataclass
class Estimate:
    """A year's total with the ends of its 95% interval. The properties give the same three figures for a day."""

    year: float
    year_lo: float
    year_hi: float

    @property
    def day(self) -> float:
        """The year's total divided by 365."""
        return self.year * 24 / HOURS_PER_YEAR

    @property
    def day_lo(self) -> float:
        """The lower end of the interval for a day."""
        return self.year_lo * 24 / HOURS_PER_YEAR

    @property
    def day_hi(self) -> float:
        """The upper end of the interval for a day."""
        return self.year_hi * 24 / HOURS_PER_YEAR

    def scaled(self, factor: float) -> "Estimate":
        """Returns the estimate with the total and both interval ends multiplied by `factor`."""
        return Estimate(self.year * factor, self.year_lo * factor, self.year_hi * factor)

    def __add__(self, other: "Estimate") -> "Estimate":
        # This adds the interval ends, as well as the totals, so it applies only to totals over independent
        # samples. The callers use `combine` where draws are shared.
        return Estimate(self.year + other.year, self.year_lo + other.year_lo, self.year_hi + other.year_hi)


def stratified_total(values: dict[int, np.ndarray], population: dict[int, int], year_hours: int) -> float:
    """Returns the year's total of a quantity. `values` maps each stratum to the quantity measured on each sampled
    hour of the stratum, and `population` maps it to the stratum's number of hours. The total is scaled from the
    `year_hours` that the candles cover to a whole year."""
    total = sum(population[k] * float(np.mean(v)) for k, v in values.items())
    return total * HOURS_PER_YEAR / year_hours


def bootstrap_totals(values: dict[int, np.ndarray], population: dict[int, int], year_hours: int, rng, draws: int = BOOTSTRAP) -> np.ndarray:
    """Returns `draws` replicate totals, as `stratified_total` computes them, each from a redraw of every
    stratum's sampled hours with replacement."""
    totals = np.zeros(draws)
    for k, v in values.items():
        v = np.asarray(v, dtype=float)
        idx = rng.integers(0, len(v), size=(draws, len(v)))
        totals += population[k] * v[idx].mean(axis=1)
    return totals * HOURS_PER_YEAR / year_hours


def estimate(values: dict[int, np.ndarray], population: dict[int, int], year_hours: int, seed: int = 0) -> Estimate:
    """Returns the year's total of `values` with its 95% bootstrap interval, drawn with the random `seed`."""
    rng = np.random.default_rng(seed)
    point = stratified_total(values, population, year_hours)
    reps = bootstrap_totals(values, population, year_hours, rng)
    lo, hi = np.percentile(reps, [2.5, 97.5])
    return Estimate(point, float(lo), float(hi))


def ratio(parts: list[tuple[dict[int, np.ndarray], dict[int, np.ndarray], dict[int, int], int]], seed: int = 0) -> Estimate:
    """Returns the ratio of two year totals, such as dollars skimmed over dollars of notional, each summed over the
    markets in `parts`. Each item of `parts` holds one market's numerator values, denominator values, population
    and covered hours. Each replicate redraws the same hours for the numerator and the denominator. The `year`
    fields of the result hold the ratio itself, not a total. The ratio is NaN when the denominator is zero."""
    rng = np.random.default_rng(seed)
    num = den = 0.0
    rnum = np.zeros(BOOTSTRAP)
    rden = np.zeros(BOOTSTRAP)
    for n_vals, d_vals, pop, year_hours in parts:
        num += stratified_total(n_vals, pop, year_hours)
        den += stratified_total(d_vals, pop, year_hours)
        for k in n_vals:
            nv, dv = np.asarray(n_vals[k], dtype=float), np.asarray(d_vals[k], dtype=float)
            idx = rng.integers(0, len(nv), size=(BOOTSTRAP, len(nv)))
            rnum += pop[k] * nv[idx].mean(axis=1) * HOURS_PER_YEAR / year_hours
            rden += pop[k] * dv[idx].mean(axis=1) * HOURS_PER_YEAR / year_hours
    reps = rnum / np.where(rden == 0, np.nan, rden)
    lo, hi = np.nanpercentile(reps, [2.5, 97.5])
    return Estimate(num / den if den else float("nan"), float(lo), float(hi))


def combine(parts: list[tuple[dict[int, np.ndarray], dict[int, int], int]], seed: int = 0) -> Estimate:
    """Returns the sum over markets of their year totals, with its 95% interval. Each market's strata are
    bootstrapped on their own, and the replicates are added."""
    rng = np.random.default_rng(seed)
    point = sum(stratified_total(v, p, n) for v, p, n in parts)
    reps = sum(bootstrap_totals(v, p, n, rng) for v, p, n in parts)
    lo, hi = np.percentile(reps, [2.5, 97.5])
    return Estimate(point, float(lo), float(hi))
