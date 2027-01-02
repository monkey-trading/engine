"""Measures each launch market's expected move over the price-lag window.

The module has two sources:
- The sampled hours of venue trades of the crypto markets (`research/rogue-operator`). The mean absolute move
  over `h` seconds is measured directly on them, hour by hour, and weighted to the year by the sample's strata.
- The two years of hourly bars of every market (`research/cap-calibration`). The Parkinson volatility of each
  open hour is `ln(high / low) / sqrt(4 ln 2)`. The module scales it to `h` seconds as a Brownian path would
  scale, which is `sigma * sqrt(h / 3600) * sqrt(2 / pi)`. It then multiplies the result by `rho(hours)[h]`. That ratio
  is the one that the crypto hours measure between their short-horizon moves and the Brownian scaling. The ratio
  is below 1, because over seconds prices move less than an hour's range implies.

The ratio is crypto's. Applying it to FX, indices, commodities and shares is an assumption, because this
study does not observe their short-horizon behaviour.

This module does not choose the spreads. `calib/spreads.py` does that from these moves.
"""

import json
from pathlib import Path

import numpy as np

from calib.common import STUDIES

HORIZONS_S = (0.25, 1.0, 3.0)
CLOSED = np.iinfo(np.int32).min
QUANTILES = (50, 90, 99)


def brownian(sigma_hour, horizon_s: float):
    """Returns the mean absolute move over `horizon_s` of a Brownian path with hourly volatility `sigma_hour`."""
    return np.asarray(sigma_hour) * np.sqrt(horizon_s / 3600) * np.sqrt(2 / np.pi)


def weighted_percentile(values: np.ndarray, weights: np.ndarray, q: float) -> float:
    """Returns the `q`-th percentile of `values`, where each value counts in proportion to its weight in `weights`."""
    order = np.argsort(values)
    v, w = np.asarray(values)[order], np.asarray(weights)[order]
    cum = np.cumsum(w) / w.sum()
    return float(np.interp(q / 100, cum, v))


def crypto_hours(rogue: Path = STUDIES["rogue"]) -> list[dict]:
    """Returns one row for each sampled hour of the year, with the stress hours left out.

    A row holds the hour's market, its stratum weight, its Parkinson volatility over the hour, and its mean
    absolute move at each horizon in `HORIZONS_S`. The weight is the stratum's hours in the year divided by
    the number of hours sampled from it. The hours are those of the venue that the rogue-operator study
    samples, which is Coinbase.
    """
    derived = rogue / "data" / "derived"
    z = np.load(derived / "grids.npz")
    meta = [m for m in json.loads((derived / "grids.json").read_text()) if m["venue"] == "coinbase"]
    sample = json.loads((derived / "sample.json").read_text())
    step_s = float(z["step_ms"]) / 1000
    lead = int(round(float(z["lead_s"]) / step_s))
    n = int(round(3600 / step_s))
    x_all = np.log(np.cumsum(z["coinbase"].astype(np.int64), axis=1) / 100.0)
    counts = {}
    for m in meta:
        if m["stratum"] != "stress":
            counts[(m["market"], m["stratum"])] = counts.get((m["market"], m["stratum"]), 0) + 1
    out = []
    for i, m in enumerate(meta):
        if m["stratum"] == "stress":
            continue
        x = x_all[i, lead : lead + n]
        strata = sample["markets"][m["market"]]["strata"]
        weight = strata[m["stratum"]]["hours"] / counts[(m["market"], m["stratum"])]
        row = {"market": m["market"], "hour": m["hour"], "weight": weight,
               "sigma_hour": float((x.max() - x.min()) / np.sqrt(4 * np.log(2)))}
        for h in HORIZONS_S:
            k = int(round(h / step_s))
            row[f"move_{h}"] = float(np.abs(x[k:] - x[:-k]).mean())
        out.append(row)
    return out


def rho(hours: list[dict]) -> dict[float, float]:
    """Returns, for each horizon, the median ratio of the measured move to the Brownian-scaled move over the crypto hours.

    The median skips the hours that have no volatility.
    """
    return {h: float(np.median([r[f"move_{h}"] / brownian(r["sigma_hour"], h) for r in hours if r["sigma_hour"] > 0]))
            for h in HORIZONS_S}


def hourly_sigma(cap: Path = STUDIES["cap"]) -> dict[str, np.ndarray]:
    """Returns each market's Parkinson volatility in every open hour that has a price range, from the hourly bars."""
    z = np.load(cap / "data" / "derived" / "hourly_bars.npz")
    bars, symbols = z["bars"], [str(s) for s in z["symbols"]]
    out = {}
    for i, s in enumerate(symbols):
        b = bars[:, i, :]
        is_open = b[:, 0] != CLOSED
        sigma = (b[is_open, 1] - b[is_open, 2]) / 1e6 / np.sqrt(4 * np.log(2))
        out[s] = sigma[sigma > 0]
    return out


def lag_moves(cap: Path = STUDIES["cap"], rogue: Path = STUDIES["rogue"]) -> dict:
    """Returns, for each market and horizon, the mean absolute move in the median, p90 and p99 open hour, in basis points.

    Every market has the scaled value, which comes from its hourly bars. A market that has sampled hours also
    has the measured value, which is a percentile of the sampled hours weighted by their strata. The markets
    with sampled hours are the crypto markets.
    """
    hours = crypto_hours(rogue)
    ratios = rho(hours)
    sigma = hourly_sigma(cap)
    out = {"rho": {str(k): v for k, v in ratios.items()}, "markets": {}}
    for market, s in sigma.items():
        row = {}
        for h in HORIZONS_S:
            for q in QUANTILES:
                row[f"scaled_{h}_p{q}"] = float(ratios[h] * brownian(np.percentile(s, q), h) * 1e4)
        sel = [r for r in hours if r["market"] == market]
        if sel:
            w = np.array([r["weight"] for r in sel])
            for h in HORIZONS_S:
                v = np.array([r[f"move_{h}"] for r in sel])
                for q in QUANTILES:
                    row[f"measured_{h}_p{q}"] = weighted_percentile(v, w, q) * 1e4
        out["markets"][market] = row
    return out
