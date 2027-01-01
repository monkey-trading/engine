"""Holds the study's paths and locates the sibling studies' inputs, which this study reads in place.

The cap study's hourly bars, market mix and fetch code, and the portfolio-margin study's daily log closes, are
read from their own directories and are not copied. The cap study's directory goes last on the import path.
Its package names, such as `model`, `fetch`, `derive` and `catalogue`, therefore never shadow this study's
`gstops`.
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

UNIT = 1e6  # The bars' log returns are integers in millionths.

SHARES = [
    "AAPL", "MSFT", "NVDA", "AMZN", "GOOGL", "META", "TSLA", "AVGO", "BRK.B", "JPM", "V", "MA",
    "LLY", "JNJ", "XOM", "WMT", "COST", "NFLX", "AMD", "ORCL",
]
FUTURES = {"US500": "index", "US100": "index", "US30": "index", "JP225": "index_yen",
           "XAU-USD": "gold", "XAG-USD": "silver", "WTI": "wti"}


def genesis() -> dict:
    """Returns the `genesis` table of `config/production-genesis.toml`."""
    with GENESIS.open("rb") as fh:
        return tomllib.load(fh)["genesis"]


def launch_markets() -> list[dict]:
    """Returns the launch markets that the genesis lists."""
    return genesis()["markets"]


def week0():
    """Returns the cap study's `WEEK0`, the time of the first hourly bar."""
    from derive.markets import WEEK0 as w

    return w
