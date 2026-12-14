"""What a skew just inside the price tolerance takes.

Quotes reach the enclave over TLS that ends inside it, so an honest node logs the venues' quotes as sent. A party
that holds the signer's key, or an enclave whose memory a host corrupts, can log quotes of its own choosing, and the
replay of its commands reproduces its roots: only the price challenge judges them, and only a quote outside the
tolerance is challenged. Every source of a market can be moved together, and a single-source market has one quote
to move, so the divergence check, which bounds how far a market's sources sit from one another, never fires. A
source left out leaves a two-source market without a price, and a single-source market has none to leave out.

Two uses of a skew of `s` bps, the rogue-operator study's altered-quote model extended to every source:
- **Skimming clients:** each client fill priced `s` against the client, an upper bound since it needs each order's
  direction, which a signer writing its own log or a corrupted enclave has.
- **Its own round trips:** buy with the index `s` below the venues, sell with it `s` above, `2s` a round trip on
  positions up to each market's exposure cap and the total cap, less the first spread band on both fills and the
  profit fee, each position held the 15 minutes at which the launch fee curve reaches the base rate. Once the house
  is behind on the trailing day every market is at stress level 2 (`house_loss`, production threshold zero), where
  each fill pays the level's 10 bps minimum and four times its size spread.

Neither is limited by the window or the cap: the checkpoints are honest about the quotes they log, so a skew inside
the tolerance is never struck. Only the exposure caps, the spreads and a statistical monitor bound it.
"""

from model import flow

HOLD_S = 15 * 60


def stress_spread_bps(first_spread_bps: float, level: int) -> float:
    """A first-band fill's spread at a stress level, as the engine charges it (`crates/core/src/execution/mod.rs`):
    the level's minimum spread plus the size spread times the level's multiplier."""
    stress = flow.genesis_params()["stress_levels"][level]
    return stress["min_spread_bps"] + first_spread_bps * stress["size_spread_multiplier_bps"] / 10_000


def skim_per_day(skew_bps: dict[str, float], scale: float = 1.0) -> dict[str, float]:
    """Each class's daily client fill notional, each fill paying its market's skew: `skew_bps[symbol]` where given,
    else `skew_bps[class]`."""
    classes = {m.symbol: m.asset_class for m in flow.launch_markets()}
    out = dict.fromkeys(flow.CLASSES, 0.0)
    for symbol, notional in flow.daily_fills(scale).items():
        c = classes[symbol]
        out[c] += notional * skew_bps.get(symbol, skew_bps.get(c, 0.0)) / 10_000
    return out


def round_trips_per_day(skew_bps: dict[str, float], nav: float, profit_fee: float = 0.10,
                        stressed: bool = False, hours_open: dict[str, float] | None = None) -> dict[str, float]:
    """The signer's own round trips across every launch market, positions at each market's cap and together at
    most the total cap, filled best edge first, `86400 / HOLD_S` cycles a day while a market is open."""
    hours_open = hours_open or {"crypto": 24, "fx": 24 * 5 / 7, "index": 23 * 5 / 7, "commodity": 23 * 5 / 7,
                                "equity": 6.5 * 5 / 7}
    rows = []
    for m in flow.launch_markets():
        s = skew_bps.get(m.symbol, skew_bps.get(m.asset_class, 0.0))
        spread = stress_spread_bps(m.first_spread_bps, 2 if stressed else 0)
        edge = (2 * s - 2 * spread) * (1 - profit_fee)
        if edge <= 0:
            continue
        cycles = hours_open[m.asset_class] * 3600 / HOLD_S
        rows.append((edge, m, flow.market_cap(m, nav), cycles))
    rows.sort(key=lambda r: -r[0] * r[3])
    room = flow.total_cap(nav)
    out = dict.fromkeys(flow.CLASSES, 0.0)
    for edge, m, cap, cycles in rows:
        size = min(cap, room)
        if size <= 0:
            break
        room -= size
        out[m.asset_class] += size * edge / 10_000 * cycles
    return out
