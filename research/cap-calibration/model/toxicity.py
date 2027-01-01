"""Calibrates the toxicity parameters `prior`, `memory`, the tier thresholds and the tier spreads.

The calibration uses the observed fill sizes and the markout volatility of each market. In protocol version `V11` and
later, an account's toxicity score is the notional-weighted average of its fills' markouts at `horizon_ms`
(`NotionalWeighting::averaged` in `params.rs`). The average is folded over `prior` USD of neutral history and at most
`memory` USD of fill notional. A fill of `n` USD with markout `m` moves the score from `s` towards `m` by the fraction
`n / (history + n)`. The step rounds up at the nine decimals of `Fixed`, and the carried history is capped at
`memory`. The score is in basis points, and markouts are clamped to plus or minus 1000 basis points.

The calibration runs for each market and in aggregate. It has these parts:

- Fill sizes. The module inverts, at quantiles, the margin-weighted size distribution of the paper-trading data on
  the market's margin schedule (`papertrade_sizes.csv`). A position opens as one order, so a fill is a position's
  notional.
- Markout scale. The Parkinson volatility of the market's hourly bars gives a per-hour log scale, as in
  `prices.build`. The markout of a fill held for `horizon_ms`, measured against the index, is then normal with a
  standard deviation of `sigma_hour / sqrt(3600) * sqrt(horizon seconds)`. Benign flow has a mean of zero. Toxic
  flow has a sustained positive mean. The design level of that mean is `M_TOX_BPS`.
- Memory. The score is a weighted average over the last `memory` USD of fills. Its sampling drift for fills of
  `n` USD is about `sigma_markout * sqrt(n / memory)` basis points. The chosen memory is the smallest that keeps the
  drift at most `DRIFT_BPS` at every market's p99 fill. The value is rounded up to whole USD, so that the configured
  value keeps the limit. It is about `max_market ceil(n99 * sigma_markout^2)`.
- Prior. The prior is half of the memory. It gives a new account enough neutral history that its first fills move
  its score only modestly. The toxic climb should still finish well within the candidate fill counts.
- Tiers and spreads. Tier 1 is the highest whole-basis-point threshold that meets two conditions.
    1. A toxic account that fills at the median clip reaches the threshold within one of the candidate fill counts.
    2. On each market independently, a benign account that fills at that market's median clip stays below the
       threshold for `BENIGN_FILLS` fills. The fills are at least one horizon apart, so that their markouts do not
       overlap. The one-sided `ACCEPT_CONFIDENCE` binomial upper bound of the crossing probability must be at most
       `BENIGN_FP` (`model.experiments.upper_bound`).
  The bound holds for each market. An account that trades many markets composes the bounds only by a union bound.
  Fills that are closer together than the horizon share price moves. `correlated_cross_probability` measures the
  effect of that on a shared price path, and the module reports the result without using it to choose. Tier 2 is
  twice tier 1. Tier 1's spread is the sustained per-fill markout that an account needs to reach tier 1 in the
  chosen number of fills. Tier 2's spread is the markout that reaches tier 2 in twice that number of fills. The
  engine validates that tiers ascend and that spreads are in 0..=10000 basis points.
"""
import numpy as np

from model import prices

BPS = 1e4
# The markout horizon, in milliseconds, that this study uses. The genesis sets `horizon_ms` to 5000, so the study's
# horizon is shorter than the genesis's.
HORIZON_MS = 2000
# The same as `MAX_MARKOUT_BPS` in `markouts.rs`.
MAX_MARKOUT_BPS = 1000
# The largest sampling drift of the score, in basis points, at the observed fill sizes.
DRIFT_BPS = 1.0
# The candidate numbers of median-size fills within which a toxic account must reach tier 1. The search takes the
# first candidate that satisfies the benign limit.
CLIMB_CANDIDATES = (25, 50, 75, 100, 150, 200, 300)
# The number of fills that a benign account makes before the false-positive limit applies.
BENIGN_FILLS = 200
# The benign limit is for fills at least one horizon apart, so that their markouts do not overlap. Fills that are
# closer together than the horizon share price moves. The burst sensitivity measures how often a burst of
# `BURST_FILLS` such fills crosses tier 1. The study reports it and does not use it to choose.
BURST_FILLS = 25
CORRELATED_TRIALS = 10_000
# The seconds between the fills of a burst, so that their markouts overlap.
CORRELATED_CADENCES_S = (1.0, 0.5)
# The step of the simulated price path, in seconds. The horizon is a whole number of steps.
TICK_S = 0.25
# The confidence of the one-sided upper bound of the crossing probability. A candidate is accepted when that upper
# bound, and not the point estimate, is at most `BENIGN_FP`.
ACCEPT_CONFIDENCE = 0.99
# The largest probability that a benign account crosses tier 1 within `BENIGN_FILLS` fills.
BENIGN_FP = 1e-3
# The design level of toxic flow: a sustained markout per fill, in basis points.
M_TOX_BPS = 2.0
# The multiple of tier 1's threshold that tier 2's threshold takes.
TIER2_MULT = 2

SIZE_QUANTILES = (0.5, 0.75, 0.9, 0.99)


def schedule_key(tiers: list[dict]) -> str:
    """Returns a margin band schedule as text, in the same format as `flow.schedule_key`."""
    return ",".join(f"{t['bps']}@{t['up_to']}" if "up_to" in t else str(t["bps"]) for t in tiers)


def sigma_markout_bps(bars: np.ndarray, horizon_ms: int = HORIZON_MS) -> np.ndarray:
    """Returns each market's benign per-fill markout scale, in basis points.

    The scale is the Parkinson volatility of the market's median open hour, which is the model's per-hour scale as in
    `prices.build`. It is scaled to the horizon as `sigma_hour / sqrt(3600) * sqrt(horizon seconds)`. A typical hour
    prices a typical fill. The memory choice then accounts for the tail of fill sizes through the drift limit.
    """
    is_open = bars[..., 0] != prices.CLOSED
    parkinson = np.where(is_open, (bars[..., 1] - bars[..., 2]).astype(np.float64) / 1e6 / np.sqrt(4 * np.log(2)), np.nan)
    with np.errstate(all="ignore"):
        sigma_hour = np.nanmedian(parkinson, axis=0)
    return sigma_hour / np.sqrt(3600) * np.sqrt(horizon_ms / 1000) * BPS


def size_quantiles(sizes: dict, genesis: dict, quantiles: tuple = SIZE_QUANTILES) -> dict[str, dict]:
    """Returns, for each market, the notional at each quantile of the observed fill-size distribution.

    The distribution is the one on the market's margin schedule, weighted by margin. The quantiles are therefore
    quantiles of flow and not of orders. A market whose schedule has no observed distribution is left out.
    """
    by_symbol = {m["symbol"]: m for m in genesis["markets"]}
    out = {}
    for symbol, market in by_symbol.items():
        key = ("directional", "capped", schedule_key(market["margin_tiers"]))
        bounds, shares = sizes.get(key, (None, None))
        if bounds is None:
            continue
        # The shares are cumulative. Invert them by taking the first bound whose share reaches the quantile.
        qs = {}
        for q in quantiles:
            k = int(np.searchsorted(shares, q, side="left"))
            k = min(k, len(bounds) - 1)
            qs[f"n{int(q * 100)}"] = float(bounds[k])
        out[symbol] = qs
    return out


def averaged(score: float, history: float, markout_bps: float, notional: float, memory: float) -> tuple[float, float]:
    """Returns the score and the history after one fill, as the engine's `NotionalWeighting::averaged` computes them.

    The step of the score rounds up, in the house's favour, at the nine-decimal scale of `Fixed`.
    """
    step = (markout_bps - score) * notional / (history + notional)
    step = np.ceil(step * 1e9) / 1e9  # Round up at the scale of `Fixed`.
    return score + step, min(history + notional, memory)


def climb_score(markout_bps: float, notional: float, prior: float, memory: float, fills: int) -> float:
    """Returns the exact score of a fresh account after `fills` fills of the same size and the same markout."""
    score, history = 0.0, prior
    for _ in range(fills):
        score, history = averaged(score, history, markout_bps, notional, memory)
    return score


def benign_cross_counts(sigma_bps: float, notional: float, prior: float, memory: float, threshold: float, fills: int, seed: int, trials: int) -> tuple[int, int]:
    """Returns the number of crossed trials, and the number of trials, for a benign account.

    Each trial is an account whose markouts are independent, have a mean of zero and have this market's scale. A
    trial crosses when its score reaches `threshold` within `fills` fills of the same size. The score follows the
    exact recurrence. The search uses independent markouts. `correlated_cross_probability` measures the burst
    sensitivity, where the markouts' horizons overlap.
    """
    rng = np.random.default_rng(seed)
    markouts = rng.standard_normal((trials, fills)) * sigma_bps
    return cross_counts(markouts, notional, prior, memory, threshold)


def benign_cross_probability(sigma_bps: float, notional: float, prior: float, memory: float, threshold: float, fills: int, seed: int, trials: int) -> float:
    """Returns the point estimate of the crossing probability, which is the crossed count over the number of trials."""
    crossed, n = benign_cross_counts(sigma_bps, notional, prior, memory, threshold, fills, seed, trials)
    return crossed / n


def correlated_cross_probability(sigma_bps: float, notional: float, prior: float, memory: float, threshold: float, fills: int, seed: int, trials: int, cadence_s: float) -> float:
    """Returns the crossing probability when fills arrive `cadence_s` seconds apart on one shared price path.

    Each fill's markout is the return over the horizon from its own entry time. Markouts that are closer together
    than the horizon therefore overlap and move together. The path steps at `TICK_S`. The horizon is
    `HORIZON_MS / 1000 / TICK_S` steps, and each step has the scale `sigma_bps / sqrt(horizon steps)`.
    """
    rng = np.random.default_rng(seed)
    markouts = correlated_markouts(rng, sigma_bps, fills, trials, cadence_s)
    return cross_probability(markouts, notional, prior, memory, threshold)


def correlated_markouts(rng: np.random.Generator, sigma_bps: float, fills: int, trials: int, cadence_s: float) -> np.ndarray:
    """Returns each fill's markout, shaped (trials, fills), on one shared price path for each trial.

    A fill's markout is the return over the horizon from its own entry time. The path steps every `TICK_S` seconds.
    Fills that are `cadence_s` apart start `cadence_s / TICK_S` steps apart. Fills that are closer together than the
    horizon therefore overlap and share increments.
    """
    steps_per_horizon = int(round(HORIZON_MS / 1000 / TICK_S))
    start = int(round(cadence_s / TICK_S))
    n_steps = (fills - 1) * start + steps_per_horizon + 1
    increments = rng.standard_normal((trials, n_steps)) * sigma_bps / np.sqrt(steps_per_horizon)
    csum = np.cumsum(increments, axis=1)
    return np.stack(
        [csum[:, i * start + steps_per_horizon] - csum[:, i * start] for i in range(fills)],
        axis=1,
    )


def cross_probability(markouts: np.ndarray, notional: float, prior: float, memory: float, threshold: float) -> float:
    """Returns the share of trials whose score crosses `threshold` within the fills in `markouts`.

    Each row of `markouts` is one trial. The score follows the exact recurrence, with steps that round up at nine
    decimals as in the engine.
    """
    return cross_counts(markouts, notional, prior, memory, threshold)[0] / markouts.shape[0]


def cross_counts(markouts: np.ndarray, notional: float, prior: float, memory: float, threshold: float) -> tuple[int, int]:
    """Returns the number of crossed trials and the number of trials, which the binomial acceptance bound needs."""
    trials = markouts.shape[0]
    scores = np.zeros(trials)
    histories = np.full(trials, prior)
    crossed = np.zeros(trials, dtype=bool)
    for i in range(markouts.shape[1]):
        step = (markouts[:, i] - scores) * notional / (histories + notional)
        scores = scores + np.ceil(step * 1e9) / 1e9
        histories = np.minimum(histories + notional, memory)
        crossed |= scores >= threshold
    return int(crossed.sum()), trials


def drift_bound_sigma(sigma_bps: float, notional: float, memory: float) -> float:
    """Returns the scale of the sampling noise, in basis points, of the bounded-memory score for fills of `notional`."""
    return sigma_bps * np.sqrt(notional / memory)


def require_coverage(symbols: list[str], sizes: dict[str, dict], genesis: dict) -> None:
    """Checks that every launch market has an observed size distribution.

    The check prevents a missing schedule from dropping a market silently, because the calibration would then
    publish global parameters that never evaluated that market. Raises `ValueError` naming the markets that lack a
    distribution and their schedules.
    """
    missing = [s for s in symbols if s not in sizes]
    if missing:
        schedules = {m["symbol"]: schedule_key(m["margin_tiers"]) for m in genesis["markets"] if m["symbol"] in missing}
        raise ValueError(f"no observed size distribution for launch markets: {schedules}")


def choose_memory(sigma_bps: np.ndarray, symbols: list[str], sizes: dict[str, dict], drift_bps: float = DRIFT_BPS) -> dict:
    """Returns the smallest memory, in USD, that keeps the drift at most `drift_bps` at every market's p99 fill.

    The result also names the market that needs the most memory and gives each market's need. Raises `ValueError`
    for a market without an observed size distribution.
    """
    worst, worst_symbol, bound = 0.0, None, 0.0
    per_market = {}
    for m, symbol in enumerate(symbols):
        if symbol not in sizes:
            raise ValueError(f"{symbol}: no observed size distribution")
        need = sizes[symbol]["n99"] * (sigma_bps[m] / drift_bps) ** 2
        per_market[symbol] = {"memory_needed_usd": round(need, 0), "sigma_markout_bps": round(float(sigma_bps[m]), 3)}
        if need > worst:
            worst, worst_symbol, bound = need, symbol, sigma_bps[m]
    return {
        "memory_usd": float(np.ceil(worst)),  # Round up, so that the configured value keeps the limit.
        "bound_bps": drift_bps,
        "worst_market": worst_symbol,
        "per_market": per_market,
    }


def choose_prior(memory: float, sizes: dict[str, dict], symbols: list[str]) -> dict:
    """Returns the chosen prior, which is half of `memory`, with the median of the markets' median fill sizes.

    The prior gives a new account enough neutral history that its first fills move its score only modestly. The
    toxic climb should still finish well within the candidate fill counts. The engine validates that
    `0 < prior <= memory`.
    """
    median = np.median([sizes[s]["n50"] for s in symbols if s in sizes])
    return {"prior_usd": memory / 2, "median_fill_usd": median}


def choose_tiers(sigma_bps: np.ndarray, symbols: list[str], sizes: dict[str, dict], memory: float, prior: float, seed: int, trials: int) -> dict:
    """Returns the chosen tiers, spreads and the evidence for them.

    Tier 1 is the highest whole-basis-point threshold that a toxic account reaches within K fills of the median
    size. At the same time, a benign account that fills at each market's median clip must stay below the threshold
    for `BENIGN_FILLS` fills. The benign condition holds when the `ACCEPT_CONFIDENCE` upper bound of the crossing
    probability is at most `BENIGN_FP`. The search uses the median clip and not the p99 clip. The search tries each
    K in `CLIMB_CANDIDATES` in order and takes the first K that has a passing threshold. That K is the stated number
    of fills that a toxic account needs.

    Tier 2 is `TIER2_MULT` times tier 1. Tier 1's spread is the sustained per-fill markout that reaches tier 1 in
    K fills, and tier 2's spread reaches tier 2 in 2K fills. Raises `ValueError` for a market without an observed
    size distribution, or when no threshold within the toxic reach satisfies the benign limit.
    """
    if any(symbol not in sizes for symbol in symbols):
        raise ValueError(f"no observed size distributions for: {[s for s in symbols if s not in sizes]}")
    median = np.median([sizes[s]["n50"] for s in symbols])
    for fills in CLIMB_CANDIDATES:
        toxic_reach = climb_score(M_TOX_BPS, median, prior, memory, fills)
        for tier1 in sorted(set(range(1, int(toxic_reach) + 1)), reverse=True):
            counts = [
                benign_cross_counts(sigma_bps[m], sizes[symbol]["n50"], prior, memory, tier1, BENIGN_FILLS, seed + m, trials)
                for m, symbol in enumerate(symbols)
            ]
            from model.experiments import upper_bound

            worst_upper = max(upper_bound(crossed, n, ACCEPT_CONFIDENCE) for crossed, n in counts)
            if worst_upper > BENIGN_FP:
                continue
            tier2 = tier1 * TIER2_MULT
            burst = {
                cadence: max(
                    correlated_cross_probability(
                        sigma_bps[m], sizes[symbol]["n50"], prior, memory, tier1, BURST_FILLS, seed + m, CORRELATED_TRIALS, cadence
                    )
                    for m, symbol in enumerate(symbols)
                    if symbol in sizes
                )
                for cadence in CORRELATED_CADENCES_S
            }
            return {
                "tier1_bps": tier1,
                "tier2_bps": tier2,
                "spread1_bps": markout_to_reach(tier1, median, prior, memory, fills),
                "spread2_bps": markout_to_reach(tier2, median, prior, memory, fills * 2),
                "climb_fills": fills,
                "climb_fills_tier2": fills * 2,  # Tier 2's spread reaches its threshold over twice the fills.
                "toxic_reach_bps": round(toxic_reach, 3),
                "median_fill_usd": median,
                "burst_sensitivity": {str(k): round(v, 5) for k, v in burst.items()},
                "benign_upper_99": round(worst_upper, 5),
                "benign_by_market": [
                    {"symbol": symbol, "crossed": c, "trials": n, "p": round(c / n, 6)}
                    for (m, symbol), (c, n) in zip(
                        [(m, s) for m, s in enumerate(symbols) if s in sizes], counts
                    )
                ],
            }
    raise ValueError("no tier-1 threshold satisfies the benign bound within the toxic reach")


def markout_to_reach(target: float, notional: float, prior: float, memory: float, fills: int) -> float:
    """Returns the sustained per-fill markout whose score reaches `target` after `fills` fills of the same size.

    The score rises with the markout, so the function finds the markout by bisection. The result is in basis points.
    """
    lo, hi = 0.0, MAX_MARKOUT_BPS
    for _ in range(60):
        mid = (lo + hi) / 2
        if climb_score(mid, notional, prior, memory, fills) >= target:
            hi = mid
        else:
            lo = mid
    return np.ceil(hi * 10) / 10  # Round up to 0.1 basis point, so that the configured spread still reaches the tier.
