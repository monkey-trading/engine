"""Paths and the sibling studies' inputs, read in place.

The cap study's hourly bars, market mix and fetch code, and the portfolio-margin study's daily
log closes, are read from their directories, not copied. Their package names (`model`, `fetch`,
`derive`, `catalogue`) go last on the import path so none shadows this study's `gstops`.
"""

import sys
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parents[1]
RESEARCH = HERE.parent
CAP = RESEARCH / "cap-calibration"
PM = RESEARCH / "portfolio-margin"
REPO = RESEARCH.parent
RAW = HERE / "data" / "raw"
DERIVED = HERE / "data" / "derived"
RESULTS = HERE / "results"
GENESIS = REPO / "config" / "production-genesis.toml"
BARS = CAP / "data" / "derived" / "hourly_bars.npz"
MIX = CAP / "data" / "derived" / "market_mix.csv"
DAILY = PM / "data" / "derived" / "daily_logclose.csv"

if str(CAP) not in sys.path:
    sys.path.append(str(CAP))

UNIT = 1e6  # the bars' log returns are integers in millionths

SHARES = [
    "AAPL", "MSFT", "NVDA", "AMZN", "GOOGL", "META", "TSLA", "AVGO", "BRK.B", "JPM", "V", "MA",
    "LLY", "JNJ", "XOM", "WMT", "COST", "NFLX", "AMD", "ORCL",
]
FUTURES = {"US500": "index", "US100": "index", "US30": "index", "JP225": "index_yen",
           "XAU-USD": "gold", "XAG-USD": "silver", "WTI": "wti"}


def genesis() -> dict:
    with GENESIS.open("rb") as fh:
        return tomllib.load(fh)["genesis"]


def launch_markets() -> list[dict]:
    return genesis()["markets"]


def week0():
    from derive.markets import WEEK0 as w

    return w
