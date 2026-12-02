"""The quoted level of a binary: the volatility index times a ratio, for each kind of expiry."""

import numpy as np

from opts import io


def all_ratios(short):
    """Every ratio of the quoted level to the volatility index: the hourly one of each UTC hour, the daily and the weekly."""
    return list(short["ratios_by_hour"]) + [short["ratios"]["daily"], short["ratios"]["weekly"]]


def quoted_levels(cur, short):
    """The quoted level at every hour of the index's history, for each kind: DVOL times its ratio (hourly: its hour's)."""
    ts, _, close = io.dvol(cur, 3600)
    hod = ((ts // 3_600_000) % 24).astype(int)
    return {"hourly": close * np.array(short["ratios_by_hour"])[hod], "daily": close * short["ratios"]["daily"],
            "weekly": close * short["ratios"]["weekly"]}
