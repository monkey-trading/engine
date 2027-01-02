"""Launch flow by market and asset class, and the launch terms each market trades under.

The flow comes from the cap calibration's flow model. The launch terms come from the production genesis.
`model/skew.py` reads both.

The flow on each day is the cap calibration's steady opened margin. That margin is the mean of the
reference venue's last seven full days, in
`research/cap-calibration/data/derived/papertrade_daily.csv`. Each market takes its share of that study's
market mix. A dollar of margin buys the notional that the study's leverage table gives for the
market's margin schedule. Every position opens and closes once, so a day's fills are twice its opening notional.
Ten times launch flow multiplies the margin by ten, as the rogue-operator and loss-rate studies do.

This module reads files and runs no model. `model/skew.py` prices the signer's fills from its figures.
"""

import csv
import tomllib
from dataclasses import dataclass
from pathlib import Path

RESEARCH = Path(__file__).resolve().parents[2]
CAP_STUDY = RESEARCH / "cap-calibration" / "data" / "derived"
GENESIS = RESEARCH.parent / "config" / "production-genesis.toml"
# The cap calibration's margin schedules, keyed by symbol or asset class. BTC-USD and ETH-USD share the crypto
# bands, and SOL-USD has its own. The index schedule also applies to FX, which has the lowest margin the table
# holds. Commodities and shares each have a schedule.
SCHEDULES = {
    "BTC-USD": "100@2000000,500",
    "ETH-USD": "100@2000000,500",
    "SOL-USD": "1000@1000000,2000",
    "fx": "50@5000000,100@25000000,500",
    "index": "50@5000000,100@25000000,500",
    "commodity": "100@2000000,500",
    "equity": "1000@500000,2000@2000000,5000",
}
CLASSES = ("crypto", "fx", "index", "commodity", "equity")


@dataclass(frozen=True)
class Market:
    id: int
    symbol: str
    asset_class: str
    max_divergence_bps: int
    min_sources: int
    cap_bps: int
    cap_floor: float
    first_spread_bps: float
    first_spread_upto: float


def launch_markets(path: Path = GENESIS) -> list[Market]:
    """Returns the markets listed in the genesis file at `path`, with the terms this study uses."""
    with path.open("rb") as fh:
        genesis = tomllib.load(fh)["genesis"]
    out = []
    for m in genesis["markets"]:
        spread = m["spread_tiers"][0]
        out.append(
            Market(
                id=m["id"],
                symbol=m["symbol"],
                asset_class=m["asset_class"],
                max_divergence_bps=m["price_rules"]["max_divergence_bps"],
                min_sources=m["price_rules"]["min_sources"],
                cap_bps=m["house_cap_bps"],
                cap_floor=float(m["house_cap_floor"]),
                first_spread_bps=spread["tenth_bps"] / 10,
                first_spread_upto=float(spread.get("up_to", "inf")),
            )
        )
    return out


def genesis_params(path: Path = GENESIS) -> dict:
    """Returns the genesis file's `[genesis.params]` table."""
    with path.open("rb") as fh:
        return tomllib.load(fh)["genesis"]["params"]


def market_cap(market: Market, nav: float) -> float:
    """Returns a market's exposure cap in dollars.

    The cap is the larger of the market's share of house NAV and its dollar floor.
    """
    return max(market.cap_bps / 10_000 * nav, market.cap_floor)


def total_cap(nav: float, path: Path = GENESIS) -> float:
    """Returns the house's total exposure cap in dollars.

    The cap is the larger of the house's share of house NAV and its dollar floor.
    """
    params = genesis_params(path)
    return max(params["house_total_cap_bps"] / 10_000 * nav, float(params["house_total_cap_floor"]))


def steady_daily_margin(derived: Path = CAP_STUDY) -> float:
    """Returns the mean opened margin, in dollars, of the last seven full days in the cap study's daily file."""
    with (derived / "papertrade_daily.csv").open() as fh:
        full = [float(r["opened_margin_usd"]) for r in csv.DictReader(fh) if r["full_day"] == "True"]
    return sum(full[-7:]) / len(full[-7:])


def notional_per_margin(schedule: str, derived: Path = CAP_STUDY) -> float:
    """Returns the opening notional that a dollar of margin buys under a margin schedule.

    The ratio is taken over every kind of position in the cap study's leverage file, for its `capped` mapping.
    """
    with (derived / "papertrade_leverage.csv").open() as fh:
        rows = [r for r in csv.DictReader(fh) if r["mapping"] == "capped" and r["schedule"] == schedule]
    return sum(float(r["notional_usd"]) for r in rows) / sum(float(r["margin_usd"]) for r in rows)


def daily_fills(scale: float = 1.0, derived: Path = CAP_STUDY) -> dict[str, float]:
    """Returns a day's fill notional for each launch market, at `scale` times launch flow.

    A market that is in the production genesis but not in `market_mix.csv` is left out of the result.
    """
    margin = steady_daily_margin(derived) * scale
    with (derived / "market_mix.csv").open() as fh:
        mix = {r["symbol"]: float(r["share"]) for r in csv.DictReader(fh)}
    classes = {m.symbol: m.asset_class for m in launch_markets()}
    out = {}
    for symbol, share in mix.items():
        if symbol not in classes:
            continue  # The reference mix has this market, but the production genesis does not list it.
        schedule = SCHEDULES.get(symbol, SCHEDULES.get(classes[symbol]))
        out[symbol] = 2 * margin * share * notional_per_margin(schedule, derived)
    return out


def fills_by_class(scale: float = 1.0) -> dict[str, float]:
    """Returns a day's fill notional for each asset class, at `scale` times launch flow."""
    classes = {m.symbol: m.asset_class for m in launch_markets()}
    out = dict.fromkeys(CLASSES, 0.0)
    for symbol, notional in daily_fills(scale).items():
        out[classes[symbol]] += notional
    return out
