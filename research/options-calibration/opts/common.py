"""This module holds the paths and constants that the stages share.

The paths are the study's directory, its raw data, its results and the cap study's hourly bars. The constants are the
currencies, the time units, the start of the volatility index's history and the venue's addresses and request pace.

This module does not read or write any data. The stages do.
"""

from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent
RAW = HERE / "data" / "raw"
RESULTS = HERE / "results"
CAP_BARS = HERE.parent / "cap-calibration" / "data" / "derived" / "hourly_bars.npz"
CURRENCIES = ("BTC", "ETH")
DAY_MS = 86_400_000
HOUR_MS = 3_600_000
YEAR_DAYS = 365.0
# The first day of the venue's hourly volatility index, which is 10 April 2021. The venue keeps its one-minute history
# for months.
HISTORY_START = datetime(2021, 4, 10, tzinfo=timezone.utc)
# The venue's public API, and its mirror of the trades of expired instruments.
LIVE = "https://www.deribit.com/api/v2/public"
HISTORY = "https://history.deribit.com/api/v2/public"
# The pause between calls, in seconds. It gives about three calls a second, far under the venue's documented limit of
# 20 a second.
PACE_S = 0.3


def ms(dt: datetime) -> int:
    """Returns the Unix time of `dt` in milliseconds."""
    return int(dt.timestamp() * 1000)


def utc(ms_: int) -> datetime:
    """Returns the UTC time of the Unix time `ms_` in milliseconds."""
    return datetime.fromtimestamp(ms_ / 1000, tz=timezone.utc)
