"""The tracks every stage reads: the 34 launch markets' hourly tracks and the shares' daily tracks."""

from gstops import shares, tracks
from gstops.common import SHARES


def share_tracks() -> list[tracks.Track]:
    grid, earn, names = shares.load()
    return [tracks.build(s, "equity", grid[:, names.index(s)], 1.0, 6.5, shares.DAY0, earnings=earn[:, names.index(s)]) for s in SHARES]


def spreads_bps(markets: list[dict]) -> dict[str, float]:
    """Each market's first-band size spread in bps: what a close at the market pays and a stop filled at its level does not."""
    return {m["symbol"]: m["spread_tiers"][0]["tenth_bps"] / 10.0 for m in markets}


def kappa(tail: dict) -> float:
    """The long history's tail ratio for a market, never below 1: the larger of its weekend and day ratios."""
    ratios = [v["ratio"] for v in tail.values()]
    return max([1.0, *ratios])

