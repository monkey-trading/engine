"""This module holds the study's paths and gives access to the cap study's inputs, which it reads in place.

The study reads the cap study's committed hourly bars and derived statistics, and reuses its fetch and
daily-close code. It imports the cap study's modules (`catalogue`, `fetch`, `derive` and `model`) from the cap
study's directory instead of copying them. The module appends that directory to the end of the import path, so
that none of those names shadows this package.
"""

import sys
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parents[1]
RESEARCH = HERE.parent
CAP = RESEARCH / "cap-calibration"
LAUNCH = RESEARCH / "launch-caps"
REPO = RESEARCH.parent
RAW = HERE / "data" / "raw"
DERIVED = HERE / "data" / "derived"
RESULTS = HERE / "results"
GENESIS = REPO / "config" / "production-genesis.toml"

if str(CAP) not in sys.path:
    sys.path.append(str(CAP))

UNIT = 1e6  # The stored hourly returns are in millionths of a log return.
WEEK = 168  # The number of hours in a week.

# The candidate groups. Each has one asset class, USD as the quote currency and one trading schedule. USD-JPY,
# JP225 and WTI are in no candidate group. The profit and loss of USD-JPY in USD is nonlinear in its price.
CANDIDATES = {
    "crypto": ["BTC-USD", "ETH-USD", "SOL-USD"],
    "us_index": ["US500", "US100", "US30"],
    "metals": ["XAU-USD", "XAG-USD"],
    "fx": ["EUR-USD", "GBP-USD", "AUD-USD"],
    "shares": [
        "AAPL", "MSFT", "NVDA", "AMZN", "GOOGL", "META", "TSLA", "AVGO", "BRK.B", "JPM", "V", "MA",
        "LLY", "JNJ", "XOM", "WMT", "COST", "NFLX", "AMD", "ORCL",
    ],
}


def genesis() -> dict:
    """Returns the `[genesis]` table of `config/production-genesis.toml`."""
    with GENESIS.open("rb") as fh:
        return tomllib.load(fh)["genesis"]


def launch_symbols() -> list[str]:
    """Returns the symbols of the genesis markets, in the genesis order."""
    return [m["symbol"] for m in genesis()["markets"]]

ROGUE = RESEARCH / "rogue-operator" / "data" / "derived"  # The rogue-operator study's 50 ms price grids are here.
