"""Re-runs the rogue-operator study's unpriced-spell measure at the calibrated first-tier spreads.

The rogue-operator study measured paired positions across a market's unpriced spells at a zero first tier
(`research/rogue-operator/model/unprice.py`). With a first tier `s1`, every fill of the pair pays `s1` on top
of the stress level's minimum. That covers both legs, on opening and on closing. This module reuses the
measures of that study, with its spread function raised by `s1`, in the worker process that runs them.

The profit fee stays at the standard 10%, except where the `owner_unprice` stage of `run.py` sets it. A pair that stands for long enough before a spell pays the
standard fee under the proposed schedule, which is the case most favourable to the pair.

The margins are the leverage that each volume tier allows (`calib/carrot.py`). BTC-USD and ETH-USD have 1% at
full leverage, 2% at tier 1's half leverage, and 5% at a fresh wallet's fifth of the leverage. SOL-USD has 10%,
which is its own first band.

This module does not choose the spreads or the fee. `run.py` passes them in.
"""

MARGINS = {"BTC-USD": (0.01, 0.02, 0.05), "ETH-USD": (0.01, 0.02, 0.05), "SOL-USD": (0.10,)}


def hour_rows(h, s1: float) -> list[dict]:
    """Returns the unpriced-spell rows of one sampled hour `h` at the first-tier spread `s1`, as a fraction of the mid.

    For each margin of the market and each spell length, there is one `best` row and one `causal` row at each
    trigger. The `best` row gives the best spell, and the `causal` rows give the causal rule. The function raises the rogue-operator
    study's spread function by `s1` for the duration of the call, and it restores the function afterwards.
    """
    import numpy as np

    from model import hourly, stress, unprice

    base_spread = unprice.spread_at
    unprice.spread_at = lambda move: base_spread(move) + s1
    try:
        span = h.analysis
        every = h.steps(1.0)
        level = stress.min_spread(h.x[::every], 1.0)
        open_cost = 2 * (np.repeat(level, every)[: len(h.x)] + s1)
        rows = []
        for m in MARGINS[h.market]:
            for spell in hourly.SPELLS_S:
                best, _ = unprice.best_spell(h.x, span.start, span.stop - span.start, h.steps(spell), m, open_cost)
                rows.append({**hourly.base(h), "attack": "unprice", "kind": "best", "margin": m, "spell_s": spell,
                             "trigger": None, "payoff": best, "spells": int(best > 0), "paying": int(best > 0),
                             "unpriced_s": float(spell if best > 0 else 0)})
                for trig in hourly.TRIGGERS:
                    out = unprice.causal_spells(h.x, span.start, span.stop - span.start, h.step_s, h.steps(spell),
                                                h.steps(3), m, trig, open_cost)
                    rows.append({**hourly.base(h), "attack": "unprice", "kind": "causal", "margin": m, "spell_s": spell,
                                 "trigger": trig, **out})
        return rows
    finally:
        unprice.spread_at = base_spread
