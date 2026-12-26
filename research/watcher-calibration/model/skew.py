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
  profit fee, each position held as long as keeps the most profit an hour under the fee curve (`best_hold`: 25 s, at
  which the fee takes 82% of the gain, against 10% at 15 minutes for 36 times fewer cycles). Once the house
  is behind on the trailing day every market is at stress level 2 (`house_loss`, production threshold zero), where
  each fill pays the level's 10 bps minimum and four times its size spread.

Neither is limited by the window or the cap: the checkpoints are honest about the quotes they log, so a skew inside
the tolerance is never struck. Only the exposure caps, the spreads and a statistical monitor bound it.
"""

import functools
import math

import numpy as np

from model import flow

@functools.cache
def fee_schedule() -> tuple[int, tuple[tuple[float, int], ...]]:
    """The genesis's base profit fee and its curve, as (hold seconds, fee bps) points."""
    params = flow.genesis_params()
    return params["profit_fee_bps"], tuple((c["hold_ms"] / 1000, c["fee_bps"]) for c in params["profit_fee_curve"])


def profit_fee(hold_s: float) -> float:
    """The share of a realised gain the profit fee takes after a hold of `hold_s`, as the genesis sets it: the whole
    gain before the curve's first hold, linear between its points with the fee rounded up to the bp, and the base
    from its last hold on, never below the base."""
    base, points = fee_schedule()
    if hold_s < points[0][0]:
        return 1.0
    if hold_s >= points[-1][0]:
        return base / 10_000
    for (h0, f0), (h1, f1) in zip(points, points[1:]):
        if h0 <= hold_s < h1:
            fee = math.ceil(f0 + (f1 - f0) * (hold_s - h0) / (h1 - h0))
            return max(fee, base) / 10_000
    return base / 10_000


def best_hold() -> tuple[float, float]:
    """The hold, in whole seconds from the curve's first to its last, at which a round trip at a profit keeps the
    most an hour, `(1 - fee) / hold`, and the fee it pays then."""
    _, points = fee_schedule()
    holds = range(int(points[0][0]), int(points[-1][0]) + 1)
    hold = max(holds, key=lambda h: (1 - profit_fee(h)) / h)
    return float(hold), profit_fee(hold)


HOLD_S, PROFIT_FEE = best_hold()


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


def utilisation_levels() -> list[tuple[float, int]]:
    """The share of a market's cap a one-sided position can hold at each stress level the utilisation trigger leaves
    it at: below level 1's utilisation at level 0, below level 2's at level 1. The house's net exposure as a share of
    the cap sets the level before each fill, and a raised level stays the 300 s cooldown, so a position at the cap
    turns every later round trip's fills into level 2's."""
    levels = flow.genesis_params()["stress_levels"]
    return [(levels[i + 1]["trigger"]["utilisation_bps"] / 10_000, i) for i in range(len(levels) - 1)]


def round_trips_per_day(skew_bps: dict[str, float], nav: float, profit_fee: float = PROFIT_FEE,
                        stressed: bool = False, hours_open: dict[str, float] | None = None,
                        room: float | None = None) -> dict[str, float]:
    """The signer's own round trips across every launch market, one-sided positions within each market's cap and
    together within the total cap, or `room` of it, filled best edge first, `86400 / HOLD_S` cycles a day while a
    market is open. Each market holds whichever of its utilisation levels (`utilisation_levels`) earns more, or with
    `stressed`, the house behind on the day, its whole cap at level 2. Offsetting positions in accounts of its own
    leave the house's net exposure, which the caps and the utilisation trigger read, near zero: these are the round
    trips a single book takes, not a bound on those (`trips_pay`)."""
    hours_open = hours_open or {"crypto": 24, "fx": 24 * 5 / 7, "index": 23 * 5 / 7, "commodity": 23 * 5 / 7,
                                "equity": 6.5 * 5 / 7}
    options = [(1.0, 2)] if stressed else utilisation_levels()
    rows = []
    for m in flow.launch_markets():
        s = skew_bps.get(m.symbol, skew_bps.get(m.asset_class, 0.0))
        cap = flow.market_cap(m, nav)
        best = max(((share * cap, (2 * s - 2 * stress_spread_bps(m.first_spread_bps, level)) * (1 - profit_fee))
                    for share, level in options), key=lambda o: o[0] * o[1])
        size, edge = best
        if edge <= 0:
            continue
        cycles = hours_open[m.asset_class] * 3600 / HOLD_S
        rows.append((edge, m, size, cycles))
    rows.sort(key=lambda r: -r[0] * r[3])
    room = flow.total_cap(nav) if room is None else room
    out = dict.fromkeys(flow.CLASSES, 0.0)
    for edge, m, cap, cycles in rows:
        size = min(cap, room)
        if size <= 0:
            break
        room -= size
        out[m.asset_class] += size * edge / 10_000 * cycles
    return out


def trips_pay(skew_bps: float, spread_bps: float, profit_fee: float = PROFIT_FEE) -> bool:
    """Whether a round trip at `skew_bps` in the signer's favour earns more than its two fills' spread: if so, the
    signer earns on every round trip, and offsetting positions in accounts of its own hold the house's net exposure
    near zero, so no cap or utilisation trigger bounds how many it makes."""
    return (2 * skew_bps - 2 * spread_bps) * (1 - profit_fee) > 0


def mean_size(skew_bps, mean_bps: float, sd_bps: float):
    """The mean size of the index's distance from the reference after a skew placed against each fill's direction,
    half the fills skewed up and half down, the honest distance normal with the measured mean and sd."""
    x = np.asarray(skew_bps, dtype=float)

    def folded(m):
        return sd_bps * math.sqrt(2 / math.pi) * np.exp(-m * m / (2 * sd_bps * sd_bps)) + m * (
            1 - 2 * 0.5 * np.vectorize(math.erfc)(m / (sd_bps * math.sqrt(2))))

    return 0.5 * (folded(mean_bps + x) + folded(mean_bps - x))


def binding_spread(headroom_bps: float, mean_bps: float, sd_bps: float, step_bps: float = 0.1,
                   most_bps: float = 25.0) -> float:
    """The narrowest first spread, on a grid of `step_bps`, at which a fill skewed by the whole spread raises the
    window's mean size past the headroom, so that the signer's break-even fills no longer dilute for nothing; NaN when
    none up to `most_bps` does, an untested window's unlimited headroom included."""
    for spread in np.arange(step_bps, most_bps + step_bps / 2, step_bps):
        if mean_size(spread, mean_bps, sd_bps) - mean_size(0.0, mean_bps, sd_bps) > headroom_bps:
            return round(float(spread), 6)
    return math.nan


def dilution_cost(headroom_bps: float, mean_bps: float, sd_bps: float, spread_bps: float,
                  steps: int = 201) -> tuple[float, float]:
    """The cheapest headroom the signer's own fills buy, as (dollars of cost per dollar of headroom-weighted notional,
    the skew they take): a fill at a skew `u` no larger than the spread earns no profit, so it needs no hold and is as
    plentiful as the signer likes, costs `spread - u` and leaves `headroom - rise(u)` of room in the window's mean.
    Zero when a fill at the spread itself stays inside the headroom, which leaves a skim unbounded by the test;
    infinite when no such fill stays inside it."""
    u = np.linspace(0.0, spread_bps, steps)
    room = headroom_bps - (mean_size(u, mean_bps, sd_bps) - mean_size(0.0, mean_bps, sd_bps))
    ok = room > 0
    if not ok.any():
        return math.inf, math.nan
    cost = np.where(ok, (spread_bps - u) / np.where(ok, room, 1.0), np.inf)
    i = int(np.argmin(cost))
    return float(cost[i]), float(u[i])


def under_size_test(client_per_hour: float, headroom_bps: float, mean_bps: float, sd_bps: float, room_bps: float,
                    spread_bps: float, cap: float, profit_fee: float = PROFIT_FEE, steps: int = 229) -> dict:
    """The most a signer takes from one market in an hour that passes the size test: clients' fills skewed by `d`
    against them, its own round trips at a profit, at `t` past the spread on up to the notional one-sided positions
    below level 1's utilisation turn over in an hour, and its own fills at no profit (`dilution_cost`), which pull the
    window's mean toward the
    honest one. Every fill's distance counts at its notional, so the hour passes while `C rise(d) + O rise(t)` stays
    within the headroom on all its notional; each skew is at most the per-quote room.

    Returns the take from clients and from its own fills, net of the dilution, the skews and notional chosen, and
    whether a round trip pays at any volume (`trips_pay`), which offsetting accounts take past every cap."""
    x = np.linspace(0.0, room_bps, steps)
    rise = mean_size(x, mean_bps, sd_bps) - mean_size(0.0, mean_bps, sd_bps)
    per_headroom, dilution_skew = dilution_cost(headroom_bps, mean_bps, sd_bps, spread_bps)
    d, rise_d = x[:, None], rise[:, None]
    t, rise_t = x[None, :], rise[None, :]
    net = np.where(t > spread_bps, (t - spread_bps) * (1 - profit_fee), -np.inf)
    best = {"total": 0.0, "skim": 0.0, "own": 0.0, "client_skew_bps": 0.0, "own_skew_bps": 0.0, "own_notional": 0.0,
            "dilution_skew_bps": dilution_skew, "dilution_notional": 0.0, "dilution_per_headroom": per_headroom}
    # The most a round trip at a profit earns over the headroom it uses, bought back with diluting fills: above zero,
    # the signer earns on every one, and offsetting accounts leave no cap or utilisation trigger to bound how many.
    over = np.maximum(rise - headroom_bps, 0.0)
    with np.errstate(invalid="ignore"):
        buy_back = np.where(over > 0, over * per_headroom, 0.0)
    margin = np.where(x > spread_bps, (x - spread_bps) * (1 - profit_fee) - buy_back, -np.inf)
    pays = bool(margin.max() > 0)
    one_sided = utilisation_levels()[0][0] * cap  # below level 1's utilisation, at level 0's spreads
    for own in (0.0, 2 * 3600 / HOLD_S * one_sided):
        # An untested hour's headroom is unlimited: no own notional then adds nothing, never zero times infinity.
        deficit = client_per_hour * (rise_d - headroom_bps) + (own * (rise_t - headroom_bps) if own else 0 * rise_t)
        need = np.maximum(deficit, 0.0)
        with np.errstate(invalid="ignore"):
            dilute = np.where(need > 0, need * per_headroom, 0.0) / 1e4
        skim = np.broadcast_to(d * client_per_hour / 1e4, deficit.shape)
        trips = (own * net / 1e4 if own else np.zeros_like(net)) - dilute
        total = np.where(np.isfinite(trips), skim + trips, -np.inf)
        i = np.unravel_index(int(np.argmax(total)), total.shape)
        if total[i] > best["total"]:
            room = headroom_bps - (mean_size(dilution_skew, mean_bps, sd_bps) - mean_size(0.0, mean_bps, sd_bps)) \
                if math.isfinite(per_headroom) else math.nan
            best = {"total": float(total[i]), "skim": float(skim[i]), "own": float(trips[i]),
                    "client_skew_bps": float(x[i[0]]), "own_skew_bps": float(x[i[1]]) if own else 0.0,
                    "own_notional": own, "dilution_skew_bps": dilution_skew,
                    "dilution_notional": float(need[i] / room) if need[i] > 0 else 0.0,
                    "dilution_per_headroom": per_headroom}
    best["trips_pay"] = pays
    return best
