"""Models the benefits that an account earns with volume, and what a toxic account forfeits by moving to a fresh wallet.

The stick (`calib/toxicity.py`) widens the spread of an account that it has caught. A fresh wallet starts
at the best price, so moving to one sheds the stick. The carrot makes that move cost something. Five
benefits grow with an account's counted volume over the last 30 days, and a fresh wallet starts without
them.

**Counted volume** is the notional of the fills that change the account's position, with two exceptions:
- A round trip counts nothing, because it scores nothing. A round trip is a fill that opens a position and
  a fill that closes the same quantity at the same index, within the score's horizon.
- The part of a position that is closed within `MIN_HOLD_S` of its open time counts nothing on either
  fill. The open time comes from the clock of `calib/fee.py`. Churn and wash trades that are held for
  seconds therefore earn no tier.

In a house-counterparty venue, every fill is against the house. Wash volume is therefore an account
trading with itself over time, or two accounts that hold opposite positions. Each pays both spreads, holds
for at least `MIN_HOLD_S`, and pays the holding-time fee on the side that wins (`farming_cost_bps`). The
edgeless fills of wash volume also add to the score's weight, which costs many times the edge that they
hide (`toxicity.dilution_cost_share`).

**Tiers** (`TIERS`) give five benefits:
1. The requests a second, from the budget of a fresh account up to and past the production per-account
   limit.
2. The best-price size limit, as a share of the limit of the market's first spread tier. Fills above the
   limit pay the second tier.
3. The maximum leverage, as a share of the market's maximum. A fresh wallet gets a fifth. A pair across
   an unpriced move therefore needs five times the move that it needs at full leverage (`run.py attacks`).
4. A discount on the profit fee's floor of 10%, and a discount on the financing markup.
5. A boost on the MONKEY emissions.

A tier also needs time. A day's counted volume counts at most a `DAYS`-th of a tier's threshold toward the
tier. Tier k therefore needs counted volume on at least `DAYS[k]` days of the 30.

The thresholds rest on two facts. A wallet that the stick catches has `toxicity.MIN_FILLS` fills of toxic
life, which is under a day for any strategy that trades often enough to be caught. A day counts at most a
`DAYS[1]`-th of tier 1's threshold. A recycled wallet therefore stays at tier 0, whatever its fill size.
The $1M threshold of tier 1 is a few days of an ordinary account's trading. Above tier 1, each threshold
is set so that farming it with edgeless round trips costs more than a month of the tier's best-price
benefit. The comparison is for an account that trades at the threshold, with fills at the tier's limit
(`tests/test_carrot.py`).
"""

from dataclasses import dataclass

MIN_HOLD_S = 60.0
HALF_LIFE_RATE = 0.6931471805599453 / 7.0  # the score's decay rate a day, which is ln 2 over `toxicity.HALF_LIFE_DAYS`
CAPITAL_COST_PER_YEAR = 0.10  # the yearly cost of capital as a share, which prices the extra margin that lower leverage needs
WALLET_COST_USD = 10.0  # the cost of one wallet, which covers a deposit and a withdrawal on chain, and screening


@dataclass(frozen=True)
class Tier:
    volume: float  # counted 30-day volume, USD
    requests_per_s: float
    best_price_share: float  # of the market's first spread tier's bound
    leverage_share: float  # of the market's maximum leverage
    fee_floor: float  # the profit fee's floor, which is 10%, 10%, 9% and 8% for tiers 0 to 3
    financing_discount: float  # of the financing markup
    emissions_boost: float


DAYS = (0, 2, 5, 10)
TIERS = (
    Tier(0.0, 2.0, 0.25, 0.20, 0.10, 0.0, 1.00),
    Tier(1e6, 5.0, 0.50, 0.50, 0.10, 0.0, 1.10),
    Tier(25e6, 10.0, 1.00, 1.00, 0.09, 0.10, 1.25),
    Tier(250e6, 20.0, 2.50, 1.00, 0.08, 0.20, 1.50),
)


def tier_for(volume: float, days: float = 30.0) -> int:
    """Returns the highest tier that `volume` of counted volume earns when it is spread over `days` days."""
    return max(i for i, t in enumerate(TIERS) if volume >= t.volume and days >= DAYS[i])


def toxic_life_volume(first_bound: float, min_fills: int) -> float:
    """Returns the most counted volume that a fresh wallet's toxic life earns at tier 0's best-price size limit.

    A toxic life is `min_fills` fills. `first_bound` is the market's first spread tier's size limit.
    """
    return min_fills * TIERS[0].best_price_share * first_bound


def farming_cost_bps(spread_bps: float, sigma_1s_bps: float, fee: float, hold_s: float = MIN_HOLD_S) -> float:
    """Returns the expected cost, in basis points of counted volume from both fills, of earning volume with edgeless round trips.

    The round trips are held for `hold_s`. The cost has two parts. The first is the spread on each fill. The
    second is the fee on the winning side's expected gain, which is `sigma * sqrt(hold) / sqrt(2 pi)`. The
    losing side gets no refund. The fee is shared over the round trip's two fills.
    """
    from math import pi, sqrt

    return spread_bps + fee * sigma_1s_bps * sqrt(hold_s) / sqrt(2 * pi) / 2


@dataclass(frozen=True)
class Trader:
    """A toxic account that the stick has caught.

    `volume` is its counted volume a month, and `fill` and `hold_s` are its fill size and hold. `floor_profit` is
    its profit a month at the holds where the fee is at its floor. `financing` is its financing a month. `losses`
    is its gross realised losses a month, by which the emissions are shared.
    """

    name: str
    volume: float
    fill: float
    hold_s: float
    floor_profit: float = 0.0
    financing: float = 0.0
    losses: float = 0.0


def benefit_values(trader: Trader, tier: Tier, market: dict, emissions_per_loss: float) -> dict:
    """Returns the value of each benefit a month at `tier`, against tier 0, for `trader` in `market`.

    `market` gives the first spread tier's size limit as `bound`. It gives the spread of its first two tiers
    in basis points as `s1_bps` and `s2_bps`, and its first margin rate as `margin`. The result has one entry
    for each benefit, and a `total`:
    - `requests` is zero for these traders, because their fill rates are far under tier 0's limit.
    - `best_price` is the second tier's step, on the part of each fill between the two limits.
    - `leverage` is the capital cost of the extra margin that tier 0's leverage needs on one position.
    - `fee_and_financing` is the discount of the fee floor on the trader's floor-fee profits, plus the
      financing discount.
    - `emissions` is the boost on what the trader's losses mint, valued at `emissions_per_loss` for each dollar.
    """
    base = TIERS[0]
    bound, s1, s2, margin = market["bound"], market["s1_bps"], market["s2_bps"], market["margin"]
    above0 = max(0.0, trader.fill - base.best_price_share * bound)
    above = max(0.0, trader.fill - tier.best_price_share * bound)
    best_price = (s2 - s1) / 1e4 * (above0 - above) / trader.fill * trader.volume
    extra_margin = trader.fill * margin * (1 / base.leverage_share - 1 / tier.leverage_share)
    leverage = extra_margin * CAPITAL_COST_PER_YEAR / 12
    fee = (base.fee_floor - tier.fee_floor) * trader.floor_profit + tier.financing_discount * trader.financing
    emissions = (tier.emissions_boost - base.emissions_boost) * trader.losses * emissions_per_loss
    out = {"requests": 0.0, "best_price": best_price, "leverage": leverage, "fee_and_financing": fee,
           "emissions": emissions}
    out["total"] = sum(out.values())
    return out


def recycling(trader: Trader, add_on_bps: float, market: dict, min_fills: int, emissions_per_loss: float) -> dict:
    """Returns a month of recycling, set against a month of keeping the wallet.

    The keeper pays the stick's add-on on its volume, and has the tier that its counted volume earns. The
    recycler moves to a fresh wallet every `min_fills` fills. It pays no add-on, has the tier that one toxic
    life earns, and pays for each wallet. Recycling gains the add-on. It forfeits the difference in the
    benefits and the cost of the wallets. `recycling_pays` says whether the gain is larger than what is
    forfeited.
    """
    keep = tier_for(trader.volume)
    life = min(trader.volume, min_fills * trader.fill)
    recycled = tier_for(life, days=1)  # a toxic life lasts under a day
    gain = add_on_bps / 1e4 * trader.volume
    kept = benefit_values(trader, TIERS[keep], market, emissions_per_loss)
    held = benefit_values(trader, TIERS[recycled], market, emissions_per_loss)
    wallets = trader.volume / (min_fills * trader.fill)
    benefits = {k: kept[k] - held[k] for k in kept}
    forfeited = benefits["total"] + wallets * WALLET_COST_USD
    return {"trader": trader.name, "kept_tier": keep, "recycled_tier": recycled, "gain": gain,
            "forfeited": forfeited, "benefits": benefits, "wallets": wallets, "recycling_pays": gain > forfeited}


def best_responses(year: dict, schedule: dict, market: dict, add_on_bps: float, min_fills: int, cap: float, tier_fee=None) -> dict:
    """Returns the best day of the latency strategy, for a trader that keeps its wallet and for one that recycles.

    The search runs over holds, thresholds and fill sizes up to `cap`. `year` maps (hold, theta) to year sums
    (positive, negative, trades) per unit of size at the first tier's spread.

    A fill above the tier's best-price size limit pays the second tier on the excess. A keeper that has been
    caught also pays the stick's add-on. Both costs widen each trade's result by a cost `c`. The widening
    lowers the fee-adjusted result by at least `(1 - fee) * c`, because the slope of the result is `1 - fee` on
    gains and one on losses. The takes that this function returns are therefore upper bounds.

    The keeper's tier is the one that its counted volume earns. Its counted volume comes from holds of
    `MIN_HOLD_S` or more, on every day. The recycler's tier is tier 0, and the recycler pays for a wallet
    every `min_fills` fills.

    The result has a `keeper` entry and a `recycler` entry. Each holds the best day and the strategy that
    gives it. It has an `at_recycler_best` entry only when the recycler's best day is positive.

    `tier_fee(hold, tier)`, when given, is the fee that a tier pays at a hold. It replaces `schedule`, whose
    fee every tier pays alike.
    """
    from calib import fee

    def fee_for(hold, tier):
        return float(tier_fee(hold, tier)) if tier_fee else float(fee.fee_at(schedule, hold))

    bound, step = market["bound"], (market["s2_bps"] - market["s1_bps"]) / 1e4

    def take(pos, neg, n, f, size, best, extra):
        over = max(0.0, size - best)
        return (((1 - f) * pos - neg) * size - (1 - f) * n * (2 * step * over + 2 * extra * size)) / 365

    out = {}
    for who in ("keeper", "recycler"):
        best = {"per_day": 0.0}
        for (hold, theta), (pos, neg, n) in year.items():
            for size in sorted({TIERS[0].best_price_share * bound, bound, TIERS[-1].best_price_share * bound, cap}):
                if size > cap:
                    continue
                counted = 2 * size * n / 365 * 30 if hold >= MIN_HOLD_S else 0.0
                tier = tier_for(counted) if who == "keeper" else 0
                # The stick catches a keeper only when its decayed fill count reaches `min_fills`. The decayed
                # count settles at the fills a day divided by the decay rate.
                caught = 2 * n / 365 / HALF_LIFE_RATE >= min_fills
                extra = add_on_bps / 1e4 if who == "keeper" and caught else 0.0
                wallets = 2 * n / 365 / min_fills if who == "recycler" else 0.0
                f = fee_for(hold, tier)
                value = take(pos, neg, n, f, size, TIERS[tier].best_price_share * bound, extra) - wallets * WALLET_COST_USD
                if value > best["per_day"]:
                    best = {"per_day": value, "hold_s": hold, "theta_bps": theta, "size": size, "tier": tier,
                            "trades_per_day": n / 365, "counted_per_month": counted}
        out[who] = best
    # At the recycler's best, compute what recycling gains and forfeits. It gains the add-on that it does not
    # pay. It forfeits the best price and the leverage of the tier that the keeper would earn, and it pays
    # for the wallets.
    r = out["recycler"]
    if r["per_day"] > 0:
        f = fee_for(r["hold_s"], 0)
        n = r["trades_per_day"]
        counted = 2 * r["size"] * n * 30 if r["hold_s"] >= MIN_HOLD_S else 0.0
        kept = TIERS[tier_for(counted)]
        gain = (1 - f) * n * 2 * add_on_bps / 1e4 * r["size"]
        over0 = max(0.0, r["size"] - TIERS[0].best_price_share * bound)
        over_k = max(0.0, r["size"] - kept.best_price_share * bound)
        best_price = (1 - f) * n * 2 * step * (over0 - over_k)
        leverage = r["size"] * market["margin"] * (1 / TIERS[0].leverage_share - 1 / kept.leverage_share) * CAPITAL_COST_PER_YEAR / 365
        wallets = 2 * n / min_fills * WALLET_COST_USD
        out["at_recycler_best"] = {"kept_tier": TIERS.index(kept), "gain_per_day": gain, "best_price_per_day": best_price,
                                   "leverage_per_day": leverage, "wallets_per_day": wallets,
                                   "forfeited_per_day": best_price + leverage + wallets}
    return out
