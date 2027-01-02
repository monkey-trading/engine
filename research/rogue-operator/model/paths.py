"""The sampled hours' price paths, and the moves that the attack models read from them.

A path is the log price of one sampled hour on a grid of 50 ms steps (`derive/grids.py`). It runs from three
minutes before the hour to two minutes after it. The models measure over the hour itself, which `Hour.analysis`
gives, and they use the extra minutes as look-back and look-ahead windows.

The index proxy is Coinbase's last trade. The engine prices BTC-USD, ETH-USD and SOL-USD from the midpoint of
Coinbase's and Kraken's book mids. `derive/calibrate.py` compares the two on the live recording.

The module loads the paths, gives the sliding-window maxima and minima that the attacks need, and clamps a path
where the two venues diverge. It does not build the grids, which `derive/grids.py` does.
"""

import json
from dataclasses import dataclass
from pathlib import Path

import numpy as np

# The directory of the derived data, which holds `grids.npz`, `grids.json` and `sample.json`.
DATA = Path(__file__).resolve().parents[1] / "data" / "derived"


@dataclass
class Hour:
    """One sampled hour of one market: its identity and its price paths on the grid."""

    market: str
    hour: int  # The start of the hour, in seconds since the epoch.
    stratum: object  # The stratum number, as an integer, or the string "stress".
    x: np.ndarray  # The log of the index proxy, Coinbase's last trade, at each step of the grid.
    kraken: np.ndarray  # The log of Kraken's last trade at each step of the grid.
    step_s: float  # The length of a grid step in seconds.
    lead: int  # The number of grid steps before the hour starts.

    @property
    def analysis(self) -> slice:
        """The slice of the grid that covers the hour itself."""
        return slice(self.lead, self.lead + int(round(3600 / self.step_s)))

    def steps(self, seconds: float) -> int:
        """Returns `seconds` as a whole number of grid steps, rounded to the nearest."""
        return int(round(seconds / self.step_s))


def load_hours(data: Path = DATA) -> list[Hour]:
    """Returns the sampled hours in the order of `grids.json`. The function rebuilds each price path from the
    stored differences, in cents, and converts it to the natural logarithm of the price in dollars."""
    z = np.load(data / "grids.npz")
    meta = json.loads((data / "grids.json").read_text())
    step_s = float(z["step_ms"]) / 1000
    lead = int(round(float(z["lead_s"]) / step_s))
    cb = np.log(np.cumsum(z["coinbase"].astype(np.int64), axis=1) / 100.0)
    kr = np.log(np.cumsum(z["kraken"].astype(np.int64), axis=1) / 100.0)
    rows = [m for m in meta if m["venue"] == "coinbase"]
    return [Hour(m["market"], m["hour"], m["stratum"], cb[i], kr[i], step_s, lead) for i, m in enumerate(rows)]


def population(sample_path: Path = DATA / "sample.json") -> dict[str, tuple[dict[int, int], int]]:
    """Returns, for each market, a pair. The first item maps each stratum number to its number of hours in the year.
    The second item is the number of hours of the year that the candles cover."""
    sample = json.loads(sample_path.read_text())
    return {m: ({k: s["hours"] for k, s in enumerate(v["strata"])}, v["year_hours"]) for m, v in sample["markets"].items()}


def window_max(x: np.ndarray, width: int) -> np.ndarray:
    """Returns `out[i] = max(x[i : i + width + 1])` for every `i` where the window fits. The result has
    `len(x) - width` entries, and the function returns a copy of `x` when `width` is 0.

    The function runs in linear time, by the method of van Herk, Gil and Werman. It splits `x` into blocks of
    `width + 1` values. Each window spans at most two blocks. Its maximum is therefore the larger of the suffix
    maximum of the first block and the prefix maximum of the next block."""
    x = np.asarray(x, dtype=float)
    w = width + 1
    n = len(x)
    if w <= 1:
        return x.copy()
    blocks = -(-n // w)
    pad = np.full(blocks * w, -np.inf)
    pad[:n] = x
    b = pad.reshape(blocks, w)
    prefix = np.maximum.accumulate(b, axis=1).ravel()
    suffix = np.maximum.accumulate(b[:, ::-1], axis=1)[:, ::-1].ravel()
    m = n - width
    return np.maximum(suffix[:m], prefix[width : width + m])


def window_min(x: np.ndarray, width: int) -> np.ndarray:
    """Returns `out[i] = min(x[i : i + width + 1])` for every `i` where the window fits, as `window_max` does for
    the maximum."""
    return -window_max(-np.asarray(x, dtype=float), width)


def resample(x: np.ndarray, every: int) -> np.ndarray:
    """Returns every `every`-th step of `x`."""
    return x[::every]


def divergence_clamped(x: np.ndarray, other: np.ndarray, bound_bps: float) -> np.ndarray:
    """Returns `x`, held at its last priced value wherever it is more than `bound_bps` from `other`, in bps of
    `other`. The function returns `x` itself when no step is that far. It models the engine's index when two sources
    diverge past the divergence limit, which leaves the market with no price until they agree again. `other` is
    Kraken's last trade, which lags Kraken's book, so the function also holds `x` through some genuine fast moves."""
    gap = np.abs(np.expm1(x - other)) * 1e4
    priced = gap <= bound_bps
    if priced.all():
        return x
    idx = np.where(priced, np.arange(len(x)), 0)
    np.maximum.accumulate(idx, out=idx)
    held = x[idx]
    # Before the first priced step there is no earlier value to hold, so the path stays as it is.
    first = int(np.argmax(priced)) if priced.any() else len(x)
    held[:first] = x[:first]
    return held
