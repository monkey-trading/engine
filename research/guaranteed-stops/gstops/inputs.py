"""Builds the shares' daily tracks. It also gives the premium stages two inputs, the closing spread and the tail-ratio factor `kappa`.

The hourly tracks of the launch markets come from `tracks.hourly_tracks`, not from this module.
"""

from gstops import shares, tracks
from gstops.common import SHARES


def share_tracks() -> list[tracks.Track]:
    """Returns one daily track for each share in `SHARES`, from the derived grid `data/derived/share_days.npz`."""
    grid, earn, names = shares.load()
    return [tracks.build(s, "equity", grid[:, names.index(s)], 1.0, 6.5, shares.DAY0, earnings=earn[:, names.index(s)]) for s in SHARES]


def spreads_bps(markets: list[dict]) -> dict[str, float]:
    """Returns each market's first-band size spread in bps, by symbol.

    A close at the market pays this spread. A stop that fills at its level does not pay it.
    """
    return {m["symbol"]: m["spread_tiers"][0]["tenth_bps"] / 10.0 for m in markets}


def kappa(tail: dict) -> float:
    """Returns the largest ratio in `tail`, or 1 when every ratio is smaller.

    `tail` maps each class of closure, such as `weekend` and `day`, to a row from `gaps.tail_ratio`. The result is
    the factor that scales the hourly window's gaps up to the long history's tail.
    """
    ratios = [v["ratio"] for v in tail.values()]
    return max([1.0, *ratios])

