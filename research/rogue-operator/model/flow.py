"""Client flow at launch: the daily margin, the market mix, the leverage and the fill sizes that the attack models use.

The skimming attack needs to know how many client fills arrive each second in a market, and how large they are.
`research/cap-calibration` models this flow. It carries the on-chain behaviour of a live house-counterparty venue
over to the launch markets by margin. Each day, that venue's steady-state opened margin comes in. Each market
takes its share of that margin from the study's market mix. Each position's notional is what its margin buys at
the market's maximum leverage, under the market's margin bands.

This module reads the files in that study's committed `data/derived/` directory. For each of BTC-USD, ETH-USD and
SOL-USD, the crypto markets that this study measures, it gives:
- the opening notional a day;
- the notional of all fills a day, which is twice the opening notional because each position opens once and
  closes once;
- the fill sizes and their count-weighted distribution.

`opening_notional_by_class` gives the opening notional a day of the index, commodity and share markets.

The margin bands of BTC-USD and ETH-USD are 1% up to $2M of notional, 2% up to $10M and 5% above. The cap study's
data is keyed by a schedule of two bands, so the module selects the data for the schedule of 1% up to $2M and 5%
above. The cap study's `retained` stage makes the same approximation.

The module does not remove the orders that the exposure caps reject. At the cap floors that the cap study
recommends, those orders are 1% to 2% of the opening notional. The module does not model the attacks, which are in
the other `model` files.
"""

import csv
from dataclasses import dataclass
from pathlib import Path

import numpy as np

# The directory of the cap calibration study's derived data.
CAP_STUDY = Path(__file__).resolve().parents[2] / "cap-calibration" / "data" / "derived"
# The key of each market's margin schedule in the cap study's data, in the form that `flow.schedule_key` of that study
# writes. It lists each band's margin in bps and its upper notional limit in USD, and then the margin of the last band.
# The study's data is selected by this key.
SCHEDULES = {"BTC-USD": "100@2000000,500", "ETH-USD": "100@2000000,500", "SOL-USD": "1000@1000000,2000"}
# Each market's margin bands, as pairs of a band's upper notional limit in USD and its margin rate. `margin_for` uses
# them to convert a notional to a margin.
BANDS = {
    "BTC-USD": [(2_000_000, 0.01), (10_000_000, 0.02), (float("inf"), 0.05)],
    "ETH-USD": [(2_000_000, 0.01), (10_000_000, 0.02), (float("inf"), 0.05)],
    "SOL-USD": [(1_000_000, 0.10), (float("inf"), 0.20)],
}


@dataclass
class MarketFlow:
    """The client flow of one market at a flow scale: its notional a day and the sizes of its fills."""

    market: str
    opening_notional_per_day: float
    fill_notional_per_day: float
    fill_sizes: np.ndarray  # The notional of the fills in each size bin, in USD.
    fill_weights: np.ndarray  # The share of all fills, by count, that fall in each size bin.

    @property
    def mean_fill(self) -> float:
        """Returns the mean notional of a fill in USD."""
        return float((self.fill_sizes * self.fill_weights).sum())

    @property
    def fills_per_second(self) -> float:
        """Returns the average number of fills each second."""
        return self.fill_notional_per_day / self.mean_fill / 86400

    def sample_sizes(self, rng, n: int) -> np.ndarray:
        """Returns `n` fill notionals drawn with `rng`, each size bin chosen with probability `fill_weights`."""
        return rng.choice(self.fill_sizes, size=n, p=self.fill_weights)


def margin_for(notional: np.ndarray, bands) -> np.ndarray:
    """Returns the margin that each notional in `notional` needs under `bands`. Each band's rate applies to the part
    of the notional that lies inside the band."""
    notional = np.asarray(notional, dtype=float)
    out = np.zeros_like(notional)
    lo = 0.0
    for hi, rate in bands:
        out += np.clip(notional - lo, 0, hi - lo) * rate
        lo = hi
    return out


def steady_daily_margin(derived: Path = CAP_STUDY) -> float:
    """Returns the mean margin in USD opened each day over the last seven full days of the cap study's recorded
    venue."""
    with (derived / "papertrade_daily.csv").open() as fh:
        full = [float(r["opened_margin_usd"]) for r in csv.DictReader(fh) if r["full_day"] == "True"]
    return float(np.mean(full[-7:]))


def opening_notional_by_class(scale: float = 1.0, derived: Path = CAP_STUDY) -> dict[str, float]:
    """Returns the opening notional a day in USD of the index, commodity and share markets as a group for each
    class, at flow `scale` times the launch flow. A class's notional is its share of the daily margin, by the market
    mix. The function multiplies that margin by the ratio of notional to margin that the cap study records for the
    class's margin schedule."""
    margin = steady_daily_margin(derived) * scale
    with (derived / "market_mix.csv").open() as fh:
        mix = {r["symbol"]: float(r["share"]) for r in csv.DictReader(fh)}
    with (derived / "papertrade_leverage.csv").open() as fh:
        lev_rows = list(csv.DictReader(fh))
    classes = {
        "indices": (["US500", "US100", "US30", "DE40", "UK100", "JP225"], "50@5000000,100@25000000,500"),
        "commodities": (["XAU-USD", "XAG-USD", "WTI", "BRENT"], "100@2000000,500"),
        "shares": ([s for s in mix if s not in SCHEDULES and "-" not in s and s not in
                    ("US500", "US100", "US30", "DE40", "UK100", "JP225", "WTI", "BRENT")], "1000@500000,2000@2000000,5000"),
    }
    out = {}
    for name, (symbols, schedule) in classes.items():
        sel = [r for r in lev_rows if r["mapping"] == "capped" and r["schedule"] == schedule]
        per_margin = sum(float(r["notional_usd"]) for r in sel) / sum(float(r["margin_usd"]) for r in sel)
        out[name] = margin * sum(mix[s] for s in symbols) * per_margin
    return out


def market_flows(scale: float = 1.0, derived: Path = CAP_STUDY) -> dict[str, MarketFlow]:
    """Returns the flow of each crypto market in `SCHEDULES`, at `scale` times the launch flow.

    The daily margin is split between the directional and the hedged flow of the cap study. Each kind's notional is
    its margin times its ratio of notional to margin. The count weights of the fill sizes are each size bin's share
    of the margin, divided by the margin that one position of the bin's size posts. The two kinds must have the
    same size bins, because their weights are added bin by bin."""
    margin = steady_daily_margin(derived) * scale
    with (derived / "market_mix.csv").open() as fh:
        mix = {r["symbol"]: float(r["share"]) for r in csv.DictReader(fh)}
    with (derived / "papertrade_flow.csv").open() as fh:
        rows = list(csv.DictReader(fh))
    kind_share = {k: sum(float(r["margin_usd"]) for r in rows if r["kind"] == k) for k in ("directional", "hedged")}
    total = sum(kind_share.values())
    with (derived / "papertrade_leverage.csv").open() as fh:
        lev_rows = list(csv.DictReader(fh))
    with (derived / "papertrade_sizes.csv").open() as fh:
        size_rows = list(csv.DictReader(fh))
    out = {}
    for market, schedule in SCHEDULES.items():
        per_margin = {}
        for kind in kind_share:
            sel = [r for r in lev_rows if r["kind"] == kind and r["mapping"] == "capped" and r["schedule"] == schedule]
            per_margin[kind] = sum(float(r["notional_usd"]) for r in sel) / sum(float(r["margin_usd"]) for r in sel)
        m = margin * mix[market]
        opening = sum(m * kind_share[k] / total * per_margin[k] for k in kind_share)
        # Each bin's size is the geometric mean of its two limits, and the first bin's size is its upper bound.
        bounds, weights = None, 0
        for kind in kind_share:
            sel = [r for r in size_rows if r["kind"] == kind and r["mapping"] == "capped" and r["schedule"] == schedule]
            b = np.array([float(r["notional_upto_usd"]) for r in sel])
            share = np.diff(np.array([float(r["margin_share"]) for r in sel]), prepend=0.0)
            mid = np.sqrt(b * np.concatenate([[b[0]], b[:-1]]))
            count = share * kind_share[kind] / total / np.maximum(margin_for(mid, BANDS[market]), 1e-9)
            bounds, weights = mid, weights + count
        keep = weights > 0
        out[market] = MarketFlow(market, opening, 2 * opening, bounds[keep], weights[keep] / weights[keep].sum())
    return out
