"""Computes the evidence for two choices about closing a position: reversal blending and raw-unit rounding.

A reversal closes a position and opens one in the opposite direction. The choice of reversal blending is whether
a reversal pays the blended spread of its closing and opening slices, and is rejected when that spread is over the
ceiling. This module prices a grid of reversals at each stress level and compares each with the market's ceiling.

The rounding choice is whether the ceiling clamps a pure close's adjustment down to the exact bound, with no allowance
of one raw unit for upward rounding. This module compares the rounded-up charge with the exact bound for a range of
index values.

The reversal grid uses `execution.adjustment_v52`, and the rounding evidence uses `execution.adjustment`, the
`V17` path. `tests/test_execution.py` checks each against `Engine::apply` on their shared vectors.

The module does not choose ceilings, which `ceilings.py` does. `calibrate.py` calls it and writes the results.
"""

import importlib.util
import random
from pathlib import Path

SPEC = importlib.util.spec_from_file_location("execution", Path(__file__).resolve().parent / "execution.py")
EXEC = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(EXEC)
CEILINGS_SPEC = importlib.util.spec_from_file_location("ceilings", Path(__file__).resolve().parent / "ceilings.py")
CEILINGS = importlib.util.module_from_spec(CEILINGS_SPEC)
CEILINGS_SPEC.loader.exec_module(CEILINGS)

SCALE = EXEC.SCALE
# The launch stress levels as (name, minimum spread in bps, size-spread multiplier in bps, where 10,000 is 1x), and the
# top toxicity add-on in bps. `levels_from` reads the same values from the pinned parameters. The tests use these
# constants as defaults.
LEVELS = (("calm", 0, 10_000), ("elevated", 2, 20_000), ("top", 10, 40_000))
TOXICITY_BPS = 5


def levels_from(params):
    """Returns the three stress levels and the top toxicity add-on, read from the genesis protocol parameters.

    Each level is `(name, minimum spread in bps, size-spread multiplier in bps)`. Raises `ValueError` when the
    parameters do not have exactly three stress levels.
    """
    names = ("calm", "elevated", "top")
    stress = params["stress_levels"]
    if len(stress) != len(names):
        raise ValueError("expected three stress levels")
    toxicity = CEILINGS.top_toxicity_bps(params)
    return tuple((name, level["min_spread_bps"], level["size_spread_multiplier_bps"])
                 for name, level in zip(names, stress)), toxicity


# The grid of positions, in USD of notional, that the reversals close.
POSITIONS_USD = (10_000, 100_000, 500_000, 1_000_000, 2_000_000, 5_000_000)
# The size that a reversal opens, as a fraction of the position that it closes.
OPEN_FRACTIONS = (0.1, 0.5, 1.0, 2.0)
# The index price of every reversal, in USD.
MID = 100
# The seed of the random search in `pure_close_excess_atoms`.
SEED = 147


def tiers(spec):
    """Returns a market's genesis spread bands as `(upper limit in raw USD, rate in tenths of a bp)`.

    The last band has no upper limit, which is `None`. A band that is written in whole bps reads as ten tenths of
    a bp for each bp, as the activation of protocol version `V52` writes it.
    """
    return [(None if "up_to" not in tier else EXEC.raw(tier["up_to"]),
             tier["tenth_bps"] if "tenth_bps" in tier else tier["bps"] * 10)
            for tier in spec["spread_tiers"]]


def reversal(spec, level, position_usd, open_fraction, toxicity_bps=TOXICITY_BPS):
    """Returns the charge, in bps of the index, of selling through a long position of `position_usd`.

    The sale also opens a short position of `open_fraction` times the size of the long position. The charge is the
    `V52` charge with no ceiling. A ceiling clamps it when the sale is a pure close, which has `open_fraction` 0.
    The engine rejects a reversal, which has a positive `open_fraction`, when the charge is over the ceiling.
    """
    _, minimum, multiplier = level
    quantity = position_usd // MID
    opening = round(quantity * open_fraction)
    result = EXEC.adjustment_v52(mid=EXEC.raw(MID), current=EXEC.raw(quantity),
                                 quantity=EXEC.raw(quantity + opening), buy=False, tiers=tiers(spec),
                                 minimum_bps=minimum, toxicity_bps=toxicity_bps, multiplier_bps=multiplier)
    return result["adjustment_raw"] * 10_000 / EXEC.raw(MID)


def reversal_rows(items, ceilings, levels=LEVELS, toxicity_bps=TOXICITY_BPS):
    """Returns one row for each market, stress level, position size and opening fraction.

    Each row gives the reversal's blended spread per unit, and the spread of a pure close of the same position,
    both in bps. The row also says whether the blended spread exceeds the market's ceiling, and whether the
    ceiling clamps the pure close. `ceilings` maps each symbol to its ceiling in bps.
    """
    rows = []
    for item in items:
        spec = item["market"]
        ceiling = ceilings[spec["symbol"]]
        for level in levels:
            for position in POSITIONS_USD:
                pure = reversal(spec, level, position, 0.0, toxicity_bps)
                for fraction in OPEN_FRACTIONS:
                    blended = reversal(spec, level, position, fraction, toxicity_bps)
                    rows.append({"symbol": spec["symbol"], "asset_class": spec["asset_class"],
                                 "stress_level": level[0], "position_usd": position,
                                 "opening_over_closing": fraction, "pure_close_bps": round(pure, 3),
                                 "pure_close_clamped": pure > ceiling,
                                 "blended_reversal_bps": round(blended, 3), "ceiling_bps": ceiling,
                                 "exceeds_ceiling": blended > ceiling})
    return rows


def rounding_rows(charge_bps=13, mids=(1, 10, 777, 7_777, 77_777, 777_777, 77_777_777, 650_000_001,
                                       150_123_456_789)):
    """Returns one row for each index value in `mids`, comparing the rounded-up charge with the exact bound.

    The charge is `charge_bps` of the index. The engine rounds the charge up to a raw unit. The exact bound is the
    charge rounded down. Each row gives the excess of the rounded-up charge, in raw units and in bps.
    The row also says whether flooring to the exact bound would make the close free, which happens when the bound
    is zero. The default `mids`
    are raw index values from very small to typical.
    """
    rows = []
    for mid in mids:
        up = EXEC.divide(mid * charge_bps, 10_000, True)
        exact = mid * charge_bps // 10_000
        rows.append({"index_raw": mid, "index_units": mid / SCALE, "nominal_charge_bps": charge_bps,
                     "rounded_up_raw": up, "floor_bound_raw": exact, "excess_atoms": up - exact,
                     "excess_bps": round((up * 10_000 - mid * charge_bps) / mid, 8),
                     "floor_makes_close_free": exact == 0})
    return rows


def pure_close_excess_atoms(trials=20_000, top_toxicity_bps=TOXICITY_BPS):
    """Returns the largest excess, in raw units, of a pure close's adjustment over its exact bound.

    The function tries `trials` random fills. It draws each index value, stress minimum, side and toxicity add-on
    from a generator seeded with `SEED`, and the add-on is at most `top_toxicity_bps`. It skips a fill that has no
    spread, and a sale at an index of one raw unit.
    """
    generator = random.Random(SEED)
    worst = 0
    for _ in range(trials):
        mid = generator.randrange(1, 10**12)
        minimum = generator.randrange(0, 11)
        toxicity = generator.randrange(0, top_toxicity_bps + 1)
        sell = bool(generator.getrandbits(1))
        if minimum + toxicity == 0 or (sell and mid == 1):
            continue
        result = EXEC.adjustment(mid=mid, current=10 * SCALE if sell else -10 * SCALE, quantity=SCALE, buy=not sell,
                                 tiers=[(None, 0)], minimum_bps=minimum, toxicity_bps=toxicity)
        bound = mid * (minimum + toxicity) // 10_000
        worst = max(worst, result["adjustment_raw"] - bound)
    return worst
