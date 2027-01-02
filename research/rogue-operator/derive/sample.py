"""Stratifies the year's hours by volatility and draws the hours whose trades are pulled.

Usage: python -I derive/sample.py <raw dir> <out sample.json>

The script samples each volatility stratum separately, and `model/stats.py` weights each stratum by its share of
the year's hours. The busiest hours are therefore sampled densely without being over-weighted.

For each market in `MARKETS`, the script reads the hourly Coinbase candles that `fetch/history.py` pulled, and takes the
hours from `START` to `END`. It ranks them by Parkinson volatility, `ln(high / low) / sqrt(4 ln 2)`, and splits
them by rank into the strata in `STRATA`, quietest first. Each entry of `STRATA` is the stratum's upper rank share
and the number of hours to sample. Each stratum contributes that many hours, drawn without replacement with the
random seed `SEED`.

The script also lists, separately, the `STRESS_HOURS` most volatile hours of the stress day. The stress day lies
outside the year. It is labelled `"stress"` in place of a stratum number.

`<out sample.json>` holds the seed and the dates. For each market it holds the number of hours in the year and the
number of hours that the candles lack. It also holds the strata, with their rank and volatility ranges, the number
of hours in each and the sampled hours. Last, it holds the stress hours with their volatility. The file also holds
the flat list of all sampled hours. The script does not pull the trades
of the sampled hours, which `fetch/history.py` does.
"""

import json
import math
import sys
from pathlib import Path

import numpy as np

SEED = 549
# Each stratum is its upper rank share and the number of hours to sample from it. The strata are the quietest
# half of the hours, then the hours ranked 50% to 80%, 80% to 95% and 95% to 99%, and the most volatile 1%.
STRATA = [(0.50, 10), (0.80, 10), (0.95, 10), (0.99, 10), (1.00, 12)]
STRESS_HOURS = 4
MARKETS = ["BTC-USD", "ETH-USD", "SOL-USD"]


def parkinson(high, low):
    """Returns the Parkinson volatility estimate, `ln(high / low) / sqrt(4 ln 2)`, of each hour's high and low."""
    return np.log(np.asarray(high) / np.asarray(low)) / math.sqrt(4 * math.log(2))


def stratify(times, vol, strata, rng):
    """Splits the hours `times` by the rank of their volatility `vol` into the `strata`, and samples each one.

    Returns one dictionary for each stratum. It holds the stratum's lower and upper rank share, its number of
    hours, and its lowest and highest volatility. It also holds the sorted times of the hours drawn with `rng`. A
    stratum with fewer hours than it is to sample contributes all of them."""
    order = np.argsort(vol, kind="stable")
    n = len(order)
    out, lo = [], 0
    for upper, k in strata:
        hi = int(round(upper * n))
        members = order[lo:hi]
        pick = rng.choice(members, size=min(k, len(members)), replace=False)
        out.append({
            "rank_from": lo / n,
            "rank_to": hi / n,
            "hours": int(len(members)),
            "vol_from": float(vol[members].min()),
            "vol_to": float(vol[members].max()),
            "sampled": sorted(int(times[i]) for i in pick),
        })
        lo = hi
    return out


def main(raw: Path, out: Path):
    """Writes the sample of each market in `MARKETS`, from the candles in `raw`, to `out` as JSON."""
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
    from fetch.history import END, START, STRESS_DAY

    rng = np.random.default_rng(SEED)
    sample = {"seed": SEED, "start": START.isoformat(), "end": END.isoformat(), "markets": {}, "hours": []}
    for market in MARKETS:
        rows = np.array(json.loads((raw / "candles" / f"{market}.json").read_text()))
        t = rows[:, 0].astype(np.int64)
        vol = parkinson(rows[:, 2], rows[:, 3])
        year = (t >= START.timestamp()) & (t < END.timestamp())
        strata = stratify(t[year], vol[year], STRATA, rng)
        day = (t >= STRESS_DAY.timestamp()) & (t < STRESS_DAY.timestamp() + 86400)
        stress = sorted(int(x) for x in t[day][np.argsort(vol[day])[::-1][:STRESS_HOURS]])
        sample["markets"][market] = {
            "year_hours": int(year.sum()),
            "missing_hours": int(round((END - START).total_seconds() / 3600)) - int(year.sum()),
            "strata": strata,
            "stress": stress,
            "stress_vol": [float(vol[t == h][0]) for h in stress],
        }
        for k, s in enumerate(strata):
            sample["hours"] += [{"market": market, "hour": h, "stratum": k} for h in s["sampled"]]
        sample["hours"] += [{"market": market, "hour": h, "stratum": "stress"} for h in stress]
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(sample, indent=1))
    print(f"{len(sample['hours'])} hours sampled")


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]))
