"""This module measures paired positions across unpriced moves at the launch rules, through tier-2 and tier-3 accounts.

The rogue-operator study (`research/rogue-operator/model/unprice.py`) measures an operator that unprices BTC-USD or
ETH-USD as a fast move starts. The operator holds a long in one account and a short in another. The losing leg's
close-out then runs only after the move, at a price that is past the leg's balance.

The trigger rule is that study's rule. The operator unprices the market once the venues have moved by `trigger` in 5
seconds. The move is counted from the engine's last index, which is `lag` (3 seconds) earlier. The operator prices the
market again once the move pays `margin / (1 - fee) + 0.3%`, or at the end of the spell.

The engine stores a source's quote only if the quote is not older than the quote that the market already holds
(`store_quotes` in `crates/core/src/marks.rs`). Once the market has priced again, no later index shows an older
price. A spell's move is therefore counted from the last repricing at the earliest.

`hour_rows` applies the launch rules as follows:

- **Accounts.** The margin is 1% (`MARGIN`). The floors of tiers 0 and 1 are higher than 1%, so each account must be
  at tier 2 or above. Each leg stays within its tier's best-price size, so every fill pays the market's first band
  `s1`.
- **The fee.** The winning leg pays the fee past the hold curve. The fee is the base less the tier's discount, which
  is 9% at tier 2 and 8% at tier 3. The calculation treats the position as if it had stood for at least 15 minutes
  before the spell, which is the least that it can pay.
- **The opening** (`OPENS`). The rogue-operator study runs the rule so that each spell opens a new pair just before
  the spell. With `trigger`, the pair opens at the stress level of the engine's last index, as `causal_spells` reads
  it. With `standing`, the pair opens at level 0. A pair that had stood for 15 minutes would have opened in a calm
  market at level 0. The rule would then need a standing pair for every spell, which is as many pairs as the spells
  in 15 minutes. The `standing` variant is therefore an upper limit of the house's loss.
- **The close** (`CLOSES`). In protocol version `V52` and later, a stress level multiplies the size spread, and a fill
  also pays the level's minimum spread (`crates/core/src/execution/mod.rs`). With `engine`, the close level is the
  level that the engine sets at the repricing (`stress.rs`). The move window keeps only the mids of the trailing 60
  seconds. Once the market has been unpriced for longer than that, the repricing reads no move. A raised level steps
  down only after its 300-second cooldown has passed since the level last changed. `close_level` reads the move as the
  move from the last index, which is the least that the window can show. With `move`, the close level is the level
  that the whole move reads as. This is the convention of the spread-calibration and loss-rate trigger studies. The
  engine reaches it only for spells inside the window. Both legs close at that level, including the loser's
  close-out.
- **Each leg** loses at most its balance. The balance is the requirement plus the spread of the opening fill, because
  the account's equity had to cover both (`check_risk`). The result is
  `leg = max(pnl - s_open - s_close - fee, -(m + s_open))`. The fee applies to the realised profit and loss at the
  spread-adjusted fills (`gaps.leg_results`).

Every other choice takes the least that the pair can pay under the trigger rule.

Two checks tie the measure to the earlier studies. `check_697` reruns the measure of
`research/spread-calibration/calib/unprice.py`. It uses the move's level for every close and the band without the
multiplier. Every move counts from 3 seconds before its spell. The opening is at the trigger's level, and the fee is tier 3's.
`check_734` reruns the measure of `research/loss-rate-trigger/trigger/pairs.py`. It uses the band with the multiplier,
the move from the last repricing, and the payoff form of the rogue-operator study.

This module does not price session gaps. `caps/gaps.py` does that.
"""

import numpy as np

from caps.gaps import leg_results

FEE_TIERS = (2, 3)  # A margin of 1% needs a tier whose margin floor is below 1%, which is tier 2 or above.
OPENS = ("trigger", "standing")
CLOSES = ("engine", "move")
MARGIN = 0.01  # The margin of 1% on BTC-USD and ETH-USD.
MARKETS = ("BTC-USD", "ETH-USD")
SPELL_S, TRIGGER = 300, 0.004  # The rule that the rogue-operator and spread-calibration studies report. The market is unpriced for up to 300 seconds once the venues move 40 basis points in 5 seconds.


def stress_terms(params: dict) -> dict:
    """Returns the genesis's stress terms: the move triggers in basis points, each level's minimum spread and size multiplier, the move window and the cooldown.

    The window and the cooldown are in seconds. The minimum spreads and the multipliers are returned as fractions, and
    the triggers are returned for levels 1 and above."""
    levels = params["stress_levels"]
    return {"move_bps": tuple(lvl["trigger"]["move_bps"] for lvl in levels[1:]),
            "min_spread": tuple(lvl["min_spread_bps"] / 1e4 for lvl in levels),
            "multiplier": tuple(lvl["size_spread_multiplier_bps"] / 1e4 for lvl in levels),
            "window_s": params["stress_move_window_ms"] / 1000, "cooldown_s": params["stress_cooldown_ms"] / 1000}


def level_spread(level, s1: float, terms: dict):
    """Returns the spread of one fill at stress `level` for a slice in the first band `s1`. It is the level's minimum spread plus `s1` times the level's multiplier."""
    level = np.asarray(level)
    return np.asarray(terms["min_spread"])[level] + s1 * np.asarray(terms["multiplier"])[level]


def target_level(reading_bps, terms: dict):
    """Returns the highest stress level whose move trigger the reading `reading_bps`, in basis points, reaches. It is level 0 when none is reached."""
    reading = np.asarray(reading_bps, dtype=float)
    level = np.zeros(reading.shape, dtype=np.int64)
    for k, threshold in enumerate(terms["move_bps"], start=1):
        level[reading >= threshold] = k
    return level


def levels_since(x_s: np.ndarray, terms: dict) -> tuple[np.ndarray, np.ndarray]:
    """Returns the automatic stress level at each second of a one-second path, and the seconds since the level last changed.

    The level is that of the rogue-operator study's `stress.levels`, with the genesis's triggers and cooldown."""
    from model import stress

    level = stress.levels(x_s, 1.0, move_bps=terms["move_bps"], cooldown_s=terms["cooldown_s"])
    since = np.zeros(len(level))
    for i in range(1, len(level)):
        since[i] = 0.0 if level[i] != level[i - 1] else since[i - 1] + 1.0
    return level, since


def close_level(move: float, unpriced_s: float, level0: int, since0_s: float, terms: dict) -> int:
    """Returns the stress level at the repricing after `unpriced_s` seconds without a price.

    The level was `level0` before the spell, and it had stood for `since0_s` seconds. The move reads only while the
    last mids are inside the move window, so the reading is zero once the market has been unpriced for longer than the
    window. A rise in the level happens at once. A fall waits for the cooldown, counted from the last change."""
    reading = move * 1e4 if unpriced_s <= terms["window_s"] else 0.0
    target = int(target_level(reading, terms))
    if target >= level0 or since0_s + unpriced_s >= terms["cooldown_s"]:
        return target
    return level0


def causal_spells(x, start: int, length: int, step_s: float, spell: int, lag: int, w: int, trigger: float, goal: float, fee: float, s1: float,
                  terms: dict, level: np.ndarray, since: np.ndarray, opens: str = "trigger", closes: str = "engine") -> dict:
    """Runs the rogue-operator study's causal rule (`causal_spells` in `model/unprice.py`) on one hour at the launch rules.

    The market is unpriced once the move over the last `w` steps reaches `trigger`. It is priced again when the move
    from the last index reaches `goal`, or after `spell` steps. The last index is `lag` steps back, but no earlier
    than the last repricing. The function runs every spell that the rule starts, one after another. Each spell has a
    new pair, which opens as `opens` says and closes at the level that `closes` says.

    The results are per unit of notional on each side. `level` and `since` hold one value for each second, as
    `levels_since` returns them."""
    every = int(round(1.0 / step_s))
    end = start + length
    fired = np.flatnonzero(np.abs(np.expm1(x[start:end] - x[start - w : end - w])) >= trigger) + start
    payoffs, seconds, levels = [], 0.0, []
    k, priced_at = 0, None
    while k < len(fired):
        i = int(fired[k])
        last = i - lag if priced_at is None else max(i - lag, priced_at)
        path = np.abs(np.expm1(x[i : i + spell + 1] - x[last]))
        hit = np.flatnonzero(path >= goal)
        stop = int(hit[0]) if len(hit) else len(path) - 1
        unpriced = (i + stop - last) * step_s
        sec = min(last // every, len(level) - 1)
        if closes == "engine":
            closing = close_level(float(path[stop]), unpriced, int(level[sec]), float(since[sec]), terms)
        else:
            closing = int(target_level(float(path[stop]) * 1e4, terms))
        opening = int(level[sec]) if opens == "trigger" else 0
        s_open, s_close = float(level_spread(opening, s1, terms)), float(level_spread(closing, s1, terms))
        winner, _ = leg_results(path[stop], s_open, s_close, MARGIN, fee, 0.0)
        loser, _ = leg_results(-path[stop], s_open, s_close, MARGIN, fee, 0.0)
        payoffs.append(float(winner + loser))
        levels.append(closing)
        seconds += unpriced
        priced_at = i + stop
        k = int(np.searchsorted(fired, i + stop + 1))
    return {"payoff": float(np.sum(payoffs)), "spells": len(payoffs), "unpriced_s": seconds,
            "paying": int(np.sum(np.array(payoffs) > 0)) if payoffs else 0,
            "closing_levels": [int(np.sum(np.array(levels) == lv)) for lv in range(len(terms["min_spread"]))]}


def hour_rows(h, s1: float, fees: dict, terms: dict) -> list[dict]:
    """Returns the causal rule's rows for one sampled hour, with one row for each fee tier in `fees`, opening, close, spell and trigger.

    `fees` maps a tier to its fee."""
    from model import hourly
    from model.unprice import TARGET_OVER_BREAKEVEN, TRIGGER_WINDOW_S

    span = h.analysis
    w = h.steps(TRIGGER_WINDOW_S)
    every = h.steps(1.0)
    level, since = levels_since(h.x[::every], terms)
    rows = []
    for tier, fee in fees.items():
        for opens in OPENS:
            for closes in CLOSES:
                for spell in hourly.SPELLS_S:
                    for trig in hourly.TRIGGERS:
                        out = causal_spells(h.x, span.start, span.stop - span.start, h.step_s, h.steps(spell), h.steps(3), w, trig,
                                            MARGIN / (1 - fee) + TARGET_OVER_BREAKEVEN, fee, s1, terms, level, since, opens, closes)
                        rows.append({**hourly.base(h), "tier": tier, "fee": fee, "opens": opens, "closes": closes, "spell_s": spell, "trigger": trig, **out})
    return rows


def check_697(h, s1: float) -> float:
    """Returns the payoff of the measure in `research/spread-calibration/calib/unprice.py` on one hour, per unit of notional on each side.

    The measure uses a margin of 1%, tier 3's 8% fee, a spell of 300 seconds and a trigger of 40 basis points. The
    function replaces that module's spread and fee temporarily, and it restores them before it returns."""
    from model import stress, unprice

    base_spread, base_fee = unprice.spread_at, unprice.PROFIT_FEE
    unprice.spread_at = lambda move: base_spread(move) + s1
    unprice.PROFIT_FEE = 0.08
    try:
        span = h.analysis
        every = h.steps(1.0)
        open_cost = 2 * (np.repeat(stress.min_spread(h.x[::every], 1.0), every)[: len(h.x)] + s1)
        out = unprice.causal_spells(h.x, span.start, span.stop - span.start, h.step_s, h.steps(SPELL_S), h.steps(3), MARGIN, TRIGGER, open_cost)
        return out["payoff"]
    finally:
        unprice.spread_at, unprice.PROFIT_FEE = base_spread, base_fee


def check_734(h, s1: float, terms: dict) -> dict:
    """Returns the payoff of the measure in `research/loss-rate-trigger/trigger/pairs.py`, without its loss trigger, on one hour.

    The measure applies the rogue-operator study's rule with a spell of 300 seconds, a trigger of 40 basis points and
    tier 3's 8% fee. Each fill is priced with `level_spread`, and a close is priced at the level that the move reads.
    Each move is counted from no earlier than the last repricing. The payoff form is
    `(1 - f)(J - s_close) - min(J + s_close, m) - 2 s_open`, which is the rogue-operator study's form.

    The result maps each opening in `OPENS` to a payoff per unit of notional on each side. With `trigger`, the pairs
    are reopened before each spell at the level of the trigger's second, whereas `causal_spells` uses the level of the
    engine's lagged index. With `standing`, the pairs are opened ahead at level 0."""
    from model.unprice import TARGET_OVER_BREAKEVEN, TRIGGER_WINDOW_S

    fee = 0.08
    span, every, lag, w, spell = h.analysis, h.steps(1.0), h.steps(3), h.steps(TRIGGER_WINDOW_S), h.steps(SPELL_S)
    level, _ = levels_since(h.x[::every], terms)
    goal = MARGIN / (1 - fee) + TARGET_OVER_BREAKEVEN
    x, start, end = h.x, span.start, span.stop
    fired = np.flatnonzero(np.abs(np.expm1(x[start:end] - x[start - w : end - w])) >= TRIGGER) + start
    out = {}
    for opens in OPENS:
        total, k, priced_at = 0.0, 0, None
        while k < len(fired):
            i = int(fired[k])
            last = i - lag if priced_at is None else max(i - lag, priced_at)
            path = np.abs(np.expm1(x[i : i + spell + 1] - x[last]))
            hit = np.flatnonzero(path >= goal)
            stop = int(hit[0]) if len(hit) else len(path) - 1
            move = float(path[stop])
            close = float(level_spread(int(target_level(move * 1e4, terms)), s1, terms))
            opening = float(level_spread(int(level[min(i // every, len(level) - 1)]) if opens == "trigger" else 0, s1, terms))
            total += (1 - fee) * (move - close) - min(move + close, MARGIN) - 2 * opening
            priced_at = i + stop
            k = int(np.searchsorted(fired, i + stop + 1))
        out[opens] = total
    return out


def tables(rows: list[dict], pair_notional: float) -> list[dict]:
    """Returns one row for each fee tier, opening, close, spell and trigger.

    A row holds the house's loss a day on BTC-USD and ETH-USD, with its interval. The loss is the year's loss divided
    by 365, from the rogue-operator study's stratified estimates over the sampled hours. A row also holds the sum over
    the four stress hours of 2025-10-10, with the number of spells and the counts of the closing levels there. Every
    loss is the house's loss at `pair_notional` on each side."""
    from model.report import Year, select

    y = Year()
    sampled = [r for r in rows if r["stratum"] != "stress"]
    out = []
    for tier, opens, closes in sorted({(r["tier"], r["opens"], r["closes"]) for r in rows}):
        for spell, trig in sorted({(r["spell_s"], r["trigger"]) for r in rows}):
            sel = select(sampled, tier=tier, opens=opens, closes=closes, spell_s=spell, trigger=trig)
            est = y.total(sel, lambda r, m: r["payoff"] * pair_notional, MARKETS)
            stress = [r for r in rows if r["stratum"] == "stress" and r["tier"] == tier and r["opens"] == opens and r["closes"] == closes
                      and r["spell_s"] == spell and r["trigger"] == trig]
            out.append({"tier": tier, "fee": sel[0]["fee"], "opens": opens, "closes": closes, "spell_s": spell, "trigger_bps_5s": trig * 1e4, "per_day": est.year / 365,
                        "per_day_lo": est.year_lo / 365, "per_day_hi": est.year_hi / 365,
                        "stress_hours": sum(r["payoff"] for r in stress) * pair_notional,
                        "stress_spells": sum(r["spells"] for r in stress),
                        "stress_closing_levels": [sum(r["closing_levels"][lv] for r in stress) for lv in range(len(stress[0]["closing_levels"]))]})
    return out
