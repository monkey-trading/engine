"""Paths and constants shared by the stages."""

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
# Deribit's hourly volatility index starts on 2021-04-10; its one-minute history is kept for months.
HISTORY_START = datetime(2021, 4, 10, tzinfo=timezone.utc)
# The venue's public API, and its mirror of expired instruments' trades.
LIVE = "https://www.deribit.com/api/v2/public"
HISTORY = "https://history.deribit.com/api/v2/public"
# One request pace for every call: about three a second, far under the venue's documented 20 a second.
PACE_S = 0.3


def ms(dt: datetime) -> int:
    return int(dt.timestamp() * 1000)


def utc(ms_: int) -> datetime:
    return datetime.fromtimestamp(ms_ / 1000, tz=timezone.utc)
