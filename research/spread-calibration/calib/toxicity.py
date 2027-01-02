"""Models the toxicity score as a stick only, measured over time so that neither round trips nor size dilute it.

Every account starts at the best price. A rising score only adds to the account's spread. The score is
built as follows:
- Each fill's markout `m` is its edge against the engine's index `HORIZON_S` seconds later. The sign is
  chosen so that a fill scores positive when the index then moves toward it. The markout is in units of
  the market's markout spread `sigma` at that moment, which makes it a z-unit for each fill. The markout
  spread `sigma` is the root mean square of the index's `HORIZON_S` changes over the trailing hour of the
  sequencer's marks. It is floored at the year's calibrated value.
- A fill's weight is its notional, capped at `WEIGHT_CAP` times the account's decayed mean fill notional at
  the moment of the fill. One huge fill therefore cannot add more noise than a few ordinary ones.
- A fill that opens a position and a fill that closes the same quantity at the same index within the
  horizon form a round trip. A round trip neither scores nor counts as volume (`calib/carrot.py`).
- The account's weighted edge `E` and its weight `W2`, which is the sum of the squared weights, decay with
  time. The half-life is `HALF_LIFE_DAYS`. Each fill updates them as `E <- E * decay + w * m` and
  `W2 <- W2 * decay + w^2`.
- The score is `E / sqrt(W2)`. It says how many standard errors the account's recent edge is above zero.
  Tiers apply only once the account's decayed fill count reaches `MIN_FILLS`. One lucky fill in the fat
  tail of the markouts therefore cannot reach a tier.

Edgeless fills still add to `W2`, so they lower the score. Every fill pays a spread, and the cap stops a
few huge fills from doing the work. `dilution_cost_share` gives the cost, in the steady state, of holding a
toxic account's score under a tier with edgeless fills. It gives the cost as a share of the edge that the
account keeps earning. At the calibrated spreads, the share is far above one.

The calibration measures two sets of markouts on the sampled hours, both in z-units. The first is the
markouts of random fills, which are an honest account's noise. The second is the markouts of the latency
strategy's fills. From them, the calibration finds the number of fills that a toxic account takes to reach
each tier. It also finds the chance that an honest account's score ever reaches a tier in a window of
fills (`honest_reach`). It uses the measured fat-tailed markouts, and not a normal tail.

This module does not sample the hours or run the strategy. `run.py` does that.
"""

import numpy as np

HORIZON_S = 5.0  # the markout horizon in seconds
HALF_LIFE_DAYS = 7.0  # the half-life of the decay of the score's edge and weight
MIN_FILLS = 20  # the decayed fill count below which no tier applies
WEIGHT_CAP = 4.0  # the cap on a fill's weight, as a multiple of the account's decayed mean fill notional
Z_TIERS = ((4.0, 2.0), (8.0, 5.0))  # the (score, extra spread in basis points) of each tier


def hour_sigma(x: np.ndarray, step_s: float, start: int, length: int) -> float:
    """Returns the root mean square of the index's `HORIZON_S` changes over `[start, start + length)`, in log terms.

    `x` is the log-price path and `step_s` is its step in seconds.
    """
    k = int(round(HORIZON_S / step_s))
    d = x[start + k : start + length] - x[start : start + length - k]
    return float(np.sqrt(np.mean(d * d)))


def random_markouts(x: np.ndarray, step_s: float, start: int, length: int, rng, n: int = 2000) -> np.ndarray:
    """Returns the markouts at `HORIZON_S` of `n` random fills in `[start, start + length)`, in log terms.

    Each fill has a random side. The markouts are an honest account's noise.
    """
    k = int(round(HORIZON_S / step_s))
    at = rng.integers(start, start + length - k, size=n)
    side = np.where(rng.random(n) < 0.5, 1.0, -1.0)
    return side * (x[at + k] - x[at])


def fills_to_tier(edge_z: float, z: float) -> float:
    """Returns the number of equal fills that an account takes to reach the score `z`.

    The account's mean markout is `edge_z` z-units. With no decay in between, `z = edge_z * sqrt(n)`. The result is at least `MIN_FILLS`. It is infinite when `edge_z` is zero or negative.
    """
    if edge_z <= 0:
        return float("inf")
    return float(max(MIN_FILLS, (z / edge_z) ** 2))


def honest_reach(markouts_z: np.ndarray, fills: int, rng, accounts: int = 20000, size_sd: float = 1.0) -> dict:
    """Returns the share of edgeless accounts whose score reaches each tier at any fill among `fills`.

    The count starts at the `MIN_FILLS`-th fill. Each account draws its markouts from the measured
    `markouts_z`. It draws its fill sizes from a lognormal distribution with the log standard deviation
    `size_sd`. The weights are capped as the score caps them. The result has one entry for each tier in `Z_TIERS`.

    The function leaves decay out. Decay would lower the score over a window of more than a half-life's
    fills, so for such a window the result is an upper bound.
    """
    m = rng.choice(markouts_z, size=(accounts, fills))
    n = np.exp(size_sd * rng.standard_normal((accounts, fills)))
    mean = np.cumsum(n, axis=1) / np.arange(1, fills + 1)
    prior = np.concatenate([n[:, :1], mean[:, :-1]], axis=1)
    w = np.minimum(n, WEIGHT_CAP * prior)
    z = np.cumsum(w * m, axis=1) / np.sqrt(np.cumsum(w * w, axis=1))
    peak = z[:, MIN_FILLS - 1 :].max(axis=1)
    return {str(t): float((peak >= t).mean()) for t, _ in Z_TIERS}


def dilution_cost_share(edge_z: float, fills_per_day: float, spread_bps: float, sigma_bps: float, z: float,
                        cap: float = WEIGHT_CAP) -> dict:
    """Returns the steady-state cost of holding an account's score at `z` with edgeless fills, as a share of the edge it earns.

    The attack's fills are the unit of notional, and `fills_per_day` is `f`. In the formulas, `edge`, `sigma` and
    `spread` are `edge_z`, `sigma_bps` and `spread_bps`, and the decay rate is `lam = ln 2 / HALF_LIFE_DAYS`. The
    attack's decayed edge settles at `E = edge * f / lam`, and its squared weight settles at `f / lam`. The
    score stays at `z` while `W2 >= (E / z)^2`. The edgeless fills must therefore add `K = lam * (E / z)^2`
    of squared weight a day. That is `n` fills of size `r`, with `n * r^2 = K`, and each fill pays the spread on `r`.

    The cost `K / r` falls as `r` grows. The weight cap bounds `r` by `cap` times the mean fill, and the
    edgeless fills raise that mean. The bound is `r * (f + n) <= cap * (f + n * r)`. It gives
    `r = cap / 2 + sqrt(cap^2 / 4 + (cap - 1) * K / f)`. The attack earns `edge * sigma * f` a day. The
    share is therefore `spread * K / (r * edge * sigma * f)`.

    The result has three keys. `size_ratio` is `r`. `fills_per_day` is the number of edgeless fills a day,
    which is `K / r^2`, and it differs from the parameter of the same name. `share` is the share above.
    """
    lam = np.log(2) / HALF_LIFE_DAYS
    k = lam * (edge_z * fills_per_day / lam / z) ** 2
    r = cap / 2 + np.sqrt(cap * cap / 4 + (cap - 1) * k / fills_per_day)
    share = spread_bps * k / (r * edge_z * sigma_bps * fills_per_day)
    return {"size_ratio": float(r), "fills_per_day": float(k / (r * r)), "share": float(share)}
