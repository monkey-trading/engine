"""Prices what a signer can take with a quote skew that sits just inside the price tolerance.

Quotes reach the enclave over TLS that ends inside it, so an honest node logs the venues' quotes as they were sent.
Two parties can log quotes of their own choosing. One is a party that holds the signer's key. The other is an
enclave whose memory a host corrupts. The replay of such a log reproduces its roots, so only the price challenge
judges its quotes, and only a quote outside the tolerance is challenged.

The divergence check bounds how far a market's sources sit from one another. It never fires, because every source
of a market can be moved together, and a single-source market has only one quote to move. A source that is left
out leaves a two-source market without a price. A single-source market has no source to leave out.

This module prices a skew of `s` bps in two ways. Both extend the rogue-operator study's altered-quote model to
every source.
- **Skimming clients:** each client fill is priced `s` against the client. The result is an upper bound. The
  signer needs to know each order's direction, and a signer that writes its own log has that knowledge. So does a
  corrupted enclave.
- **Its own round trips:** the signer buys with the index `s` below the venues and sells with it `s` above. A round
  trip therefore earns `2s`. The positions are as large as each market's exposure cap and the total cap allow.
  The earnings are less the first spread band on both fills and the profit fee.

The signer holds each position for the time that keeps the most profit for each hour under the fee curve
(`best_hold`). That hold is 25 s, and the fee then takes 82% of the gain. At 15 minutes the fee takes 10%, but
the signer makes 36 times fewer cycles.

Once the house is behind on the trailing day, every market is at stress level 2. The threshold for that is
`house_loss`, and its production value is zero. At stress level 2, each fill pays the level's minimum spread of
10 bps and four times its size spread.

Neither use is limited by the challenge window or the vault's withdrawal cap. The checkpoints are honest about the
quotes they log, so a skew inside the tolerance is never struck. Only the exposure caps, the spreads and a
statistical monitor limit it.

This module does not calibrate the tolerance. `model/tolerance.py` does that.
"""

import functools
import math

import numpy as np

from model import flow

@functools.cache
def fee_schedule() -> tuple[int, tuple[tuple[float, int], ...]]:
    """Returns the genesis's base profit fee in bps and its fee curve, as (hold seconds, fee bps) points."""
    params = flow.genesis_params()
    return params["profit_fee_bps"], tuple((c["hold_ms"] / 1000, c["fee_bps"]) for c in params["profit_fee_curve"])


def profit_fee(hold_s: float) -> float:
    """Returns the share of a realised gain that the profit fee takes after a hold of `hold_s` seconds.

    The fee is the whole gain before the curve's first hold. Between two points of the curve it is linear, rounded
    up to the basis point, and never below the base fee. From the curve's last hold on it is the base fee.
    """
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
    """Returns the hold, and the fee at that hold, that keeps the most profit for each hour of round trips.

    The search covers whole seconds from the curve's first hold to its last, and maximises `(1 - fee) / hold`.
    """
    _, points = fee_schedule()
    holds = range(int(points[0][0]), int(points[-1][0]) + 1)
    hold = max(holds, key=lambda h: (1 - profit_fee(h)) / h)
    return float(hold), profit_fee(hold)


HOLD_S, PROFIT_FEE = best_hold()


def stress_spread_bps(first_spread_bps: float, level: int) -> float:
    """Returns a first-band fill's spread, in bps, at a stress level.

    The engine charges it in `crates/core/src/execution/mod.rs`. It is the level's minimum spread plus the size
    spread times the level's multiplier. The genesis gives the multiplier in bps, so 10,000 is one times.
    """
    stress = flow.genesis_params()["stress_levels"][level]
    return stress["min_spread_bps"] + first_spread_bps * stress["size_spread_multiplier_bps"] / 10_000


def skim_per_day(skew_bps: dict[str, float], scale: float = 1.0) -> dict[str, float]:
    """Returns each class's daily skim of client fills, in dollars, at `scale` times launch flow.

    Each fill pays its market's skew. That is `skew_bps[symbol]` where it is given, and otherwise `skew_bps[class]`,
    or zero when neither is given.
    """
    classes = {m.symbol: m.asset_class for m in flow.launch_markets()}
    out = dict.fromkeys(flow.CLASSES, 0.0)
    for symbol, notional in flow.daily_fills(scale).items():
        c = classes[symbol]
        out[c] += notional * skew_bps.get(symbol, skew_bps.get(c, 0.0)) / 10_000
    return out


def utilisation_levels() -> list[tuple[float, int]]:
    """Returns (share of a market's cap, stress level) pairs for a one-sided position.

    The house's net exposure, as a share of the cap, sets the stress level before each fill. A position below
    level 1's utilisation trigger leaves the market at level 0. A position below level 2's trigger leaves it at
    level 1. A raised level stays for the 300 s cooldown in the genesis, so a position at the cap makes every later
    fill of the round trips a level 2 fill. Each pair gives the largest share that stays at its level.
    """
    levels = flow.genesis_params()["stress_levels"]
    return [(levels[i + 1]["trigger"]["utilisation_bps"] / 10_000, i) for i in range(len(levels) - 1)]


def round_trips_per_day(skew_bps: dict[str, float], nav: float, profit_fee: float = PROFIT_FEE,
                        stressed: bool = False, hours_open: dict[str, float] | None = None,
                        room: float | None = None) -> dict[str, float]:
    """Returns the signer's daily earnings from its own round trips, in dollars, for each asset class.

    The round trips cover the launch markets whose edge is positive. The positions are one-sided. Each stays within
    its market's cap, and all of them together stay within the total cap, or within `room` dollars when `room` is
    given. The function fills the total cap in order of each market's edge times its cycles, largest first.

    A market runs `3600 / HOLD_S` cycles for each hour it is open. The argument `hours_open` gives those hours for
    each asset class. Its default is 24 for crypto and 24 * 5 / 7 for FX. It is 23 * 5 / 7 for index and
    commodity markets, and 6.5 * 5 / 7 for equity. Each market holds whichever of its utilisation levels
    (`utilisation_levels`) earns more. With `stressed`, the house is behind on the day, and the
    market holds its whole cap at level 2.

    Offsetting positions in the signer's own accounts leave the house's net exposure near zero. The caps and the
    utilisation trigger read that exposure. These results are therefore the round trips that a single book takes.
    They are not a limit on round trips in general (`trips_pay`).
    """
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
    """Returns whether a round trip at `skew_bps` in the signer's favour earns more than its two fills' spread.

    If it does, the signer earns on every round trip. Offsetting positions in accounts of its own keep the house's
    net exposure near zero, so no cap or utilisation trigger limits how many round trips it makes.
    """
    return (2 * skew_bps - 2 * spread_bps) * (1 - profit_fee) > 0


def mean_size(skew_bps, mean_bps: float, sd_bps: float):
    """Returns the mean size of the index's distance from the reference, after a skew of `skew_bps`.

    The skew is placed against each fill's direction, with half the fills skewed up and half down. The honest
    distance is normal, with mean `mean_bps` and standard deviation `sd_bps`. The result is the average of two
    folded-normal means, one at `mean_bps + skew_bps` and one at `mean_bps - skew_bps`. `skew_bps` may be an array.
    """
    x = np.asarray(skew_bps, dtype=float)

    def folded(m):
        return sd_bps * math.sqrt(2 / math.pi) * np.exp(-m * m / (2 * sd_bps * sd_bps)) + m * (
            1 - 2 * 0.5 * np.vectorize(math.erfc)(m / (sd_bps * math.sqrt(2))))

    return 0.5 * (folded(mean_bps + x) + folded(mean_bps - x))


def binding_spread(headroom_bps: float, mean_bps: float, sd_bps: float, step_bps: float = 0.1,
                   most_bps: float = 25.0) -> float:
    """Returns the narrowest first spread at which a fill skewed by the whole spread raises the window's mean size
    past the headroom.

    The search uses a grid of `step_bps` up to `most_bps`. At that spread, the signer's break-even fills cannot
    dilute the window's mean at no cost. The result is NaN when no spread on the grid does, which includes a window
    that has no test and so has unlimited headroom.
    """
    for spread in np.arange(step_bps, most_bps + step_bps / 2, step_bps):
        if mean_size(spread, mean_bps, sd_bps) - mean_size(0.0, mean_bps, sd_bps) > headroom_bps:
            return round(float(spread), 6)
    return math.nan


def dilution_cost(headroom_bps: float, mean_bps: float, sd_bps: float, spread_bps: float,
                  steps: int = 201) -> tuple[float, float]:
    """Returns the cheapest headroom that the signer's own fills buy, as a pair.

    The first value is the ratio `(spread - u) / room`, in bps of cost for each bp of headroom. A caller scales it
    by the notional that it needs and by 1e-4 to get dollars. The second is the skew `u` that the fills take.

    A fill at a skew `u` no larger than the spread earns no profit, so it needs no hold. The signer can make as
    many of them as it likes. Such a fill costs `spread - u` and leaves `headroom - rise(u)` of room in the
    window's mean.

    The cost is zero when a fill at the spread itself stays inside the headroom, which leaves the skim unlimited
    by the test. It is infinite when no fill on the grid of `steps` skews stays inside the headroom. The function
    then returns (inf, NaN), with NaN in place of the skew.
    """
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
    """Returns the most that a signer takes from one market in an hour that passes the size test.

    The take has three parts. The first is clients' fills skewed by `d` bps against them. The second is the
    signer's own round trips at a profit, skewed by `t` bps past the spread. Their notional is what one-sided
    positions up to level 1's utilisation trigger turn over in an hour. The third is the signer's own fills at no
    profit (`dilution_cost`), which pull the window's mean toward the honest one.

    Every fill's distance counts at its notional. Let `C` be the clients' notional in an hour, which is
    `client_per_hour`, and `O` the signer's own notional. Let `rise(s)` be the rise in the window's mean size from a
    skew of `s` bps. The hour passes while `C rise(d) + O rise(t)` stays within the headroom on all its notional.
    Each skew is at most the per-quote room, `room_bps`.

    The dictionary has the take from clients (`skim`), which is gross, and the take from the signer's own fills
    (`own`), which is net of the dilution. It also has the skews and notional that the search chose.

    It also has `trips_pay`, which is true when a round trip still earns after the signer buys back the headroom
    it uses with diluting fills. A round trip that pays can be repeated in offsetting accounts past every cap.
    """
    x = np.linspace(0.0, room_bps, steps)
    rise = mean_size(x, mean_bps, sd_bps) - mean_size(0.0, mean_bps, sd_bps)
    per_headroom, dilution_skew = dilution_cost(headroom_bps, mean_bps, sd_bps, spread_bps)
    d, rise_d = x[:, None], rise[:, None]
    t, rise_t = x[None, :], rise[None, :]
    net = np.where(t > spread_bps, (t - spread_bps) * (1 - profit_fee), -np.inf)
    best = {"total": 0.0, "skim": 0.0, "own": 0.0, "client_skew_bps": 0.0, "own_skew_bps": 0.0, "own_notional": 0.0,
            "dilution_skew_bps": dilution_skew, "dilution_notional": 0.0, "dilution_per_headroom": per_headroom}
    # The earnings of a round trip at a profit, less the cost of buying back the headroom it uses with diluting
    # fills. When the maximum is above zero, the signer earns on every round trip. Offsetting accounts then leave no
    # cap or utilisation trigger to limit how many round trips it makes.
    over = np.maximum(rise - headroom_bps, 0.0)
    with np.errstate(invalid="ignore"):
        buy_back = np.where(over > 0, over * per_headroom, 0.0)
    margin = np.where(x > spread_bps, (x - spread_bps) * (1 - profit_fee) - buy_back, -np.inf)
    pays = bool(margin.max() > 0)
    one_sided = utilisation_levels()[0][0] * cap  # below level 1's utilisation, at level 0's spreads
    for own in (0.0, 2 * 3600 / HOLD_S * one_sided):
        # An hour with no test has unlimited headroom. With no own notional, the deficit term is set to zero, so the
        # product never becomes zero times infinity.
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
