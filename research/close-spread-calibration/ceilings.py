"""Computes each market's close-spread ceiling from its price rules, its hourly tail move and the launch parameters.

A close-spread ceiling is the most that a close can pay in spread, in basis points (bps) of the index price. It is
the most that an operator could ever legitimately need to charge. The ceiling is a fixed limit on the operator's
power. It is not a forecast of price moves.

In protocol version `V52` and later, a close pays a stress minimum, a toxicity add-on and the size spread on the
slice that it closes. A liquidation does not pay the add-on. The minimum and the add-on cover one risk: the index
is stale, or differs from the true price, when a client closes. Each market's price rules limit that risk. A quote
may be `max_age_ms` old, and the quotes that the engine takes the median of may differ by `max_divergence_bps`.

`compute_index` truncates the spread of the quotes to whole bps before it compares the spread with
`max_divergence_bps`. A market with that limit can therefore accept quotes that differ by just under one bp more.
The need counts that extra bp:

    need = (max_divergence_bps + 1) + hourly tail move * sqrt(max_age_ms / 1 hour)

The ceiling is the smallest multiple of 5 bps at or above the need. The ceiling is never below the market's launch
close charge, which is the floor. The floor is the widest stress minimum plus the top toxicity add-on, plus the
market's first spread band at the widest size multiplier. In protocol version `V52` and later, the engine rejects
a ceiling below the floor.

The method is fixed on the calibration sample and tested on the later validation sample. The proposed ceiling is
then fitted again on the larger of the two samples' tails.

Gaps, closures and contract rolls change margin and close-out risk, not the need, because a price jump is not a
spread (see the README). The tail is therefore the in-bar move, which is the close against the bar's own open. The
move from the previous close to the open is left out. The two cash indices DE40 and UK100 fold their overnight
move into the bar, which overstates their tail.

This module does not read the hourly data or write results. `run.py` computes the hourly statistics, and
`calibrate.py` calls this module and writes the results.
"""

import math

# A ceiling is a multiple of this many bps.
LAUNCH_STEP_BPS = 5
# The study's limit on a ceiling, as a percentage of the market's smallest initial margin. It is an assumption of
# the study, not a rule of the engine.
BURDEN_LIMIT_PERCENT = 30
# A market with fewer active hours in the calibration sample, or in the validation sample, gets no proposed ceiling.
MIN_CALIBRATION_HOURS = 1_000
MIN_VALIDATION_HOURS = 250
HOUR_MS = 3_600_000
# The text that the results state as the tail statistic of the need.
SELECTION_STATISTIC = ("the larger of the calibration hourly p99 (upper end of its weekly block-bootstrap interval) "
                       "and the validation hourly p99")

# The caveats on each asset class's data, which every market of the class carries in its row's `evidence_flags`.
CLASS_FLAGS = {
    "crypto": ["single-venue USDT spot; USDT/USD basis unmeasured"],
    "fx": ["aggregator spot FX; no independent simultaneous quotes"],
    "index": ["front-month continuation: roll gaps zeroed by the inherited transform"],
    "commodity": ["front-month continuation: roll gaps zeroed by the inherited transform"],
    "equity": ["regular-session bars; corporate actions not audited"],
}
# The markets whose data is a proxy. Each gets low confidence and a flag that says what the proxy is.
PROXY_SYMBOLS = {"DE40": "cash index standing in for a longer-session future; overnight move folded into the bar",
                 "UK100": "cash index standing in for a longer-session future; overnight move folded into the bar"}


def top_toxicity_bps(params):
    """Returns the widest toxicity add-on, in bps, that any tier in `params` charges.

    The function reads the score tiers (`score_tiers`) of protocol version `V54` and later, and the earlier tiers
    (`tiers`), because the parameters of each version carry only their own. It returns 0 when there are no tiers.
    """
    toxicity = params["toxicity"]
    tiers = toxicity.get("tiers", []) + toxicity.get("score_tiers", [])
    return max((tier["extra_spread_bps"] for tier in tiers), default=0)


def launch_close_charge_bps(params):
    """Returns the widest stress minimum plus the top toxicity add-on, in bps.

    This is the most that a close pays before its size spread.
    """
    stress = max(level["min_spread_bps"] for level in params["stress_levels"])
    return stress + top_toxicity_bps(params)


def tenth_bps(tier):
    """Returns a spread band's rate in tenths of a bp.

    A band that is written in whole bps (`bps`) charges ten tenths of a bp for each bp.
    """
    return tier["tenth_bps"] if "tenth_bps" in tier else tier["bps"] * 10


def launch_close_charge_tenth_bps(params, market):
    """Returns the floor of a market's ceiling, in tenths of a bp, in protocol version `V52` and later.

    The floor is `launch_close_charge_bps` plus the market's first spread band at the widest size multiplier. The
    band's part is rounded up to a whole tenth of a bp. The engine computes the same value in
    `close_spread::launch_close_charge_tenth_bps`.
    """
    multiplier = max(level["size_spread_multiplier_bps"] for level in params["stress_levels"])
    first = tenth_bps(market["spread_tiers"][0])
    return launch_close_charge_bps(params) * 10 + -(-first * multiplier // 10_000)


def floor_bps(charge_tenth_bps):
    """Returns the smallest whole-bp ceiling that the engine accepts over a launch close charge.

    The charge is in tenths of a bp. The result is the smallest `ceiling` for which `ceiling * 10 >= charge`.
    """
    return -(-charge_tenth_bps // 10)


def horizon_scale(max_age_ms):
    """Returns the factor that scales an hourly move to the longest age that a quote may have.

    The factor is the square root of `max_age_ms` divided by one hour. Raises `ValueError` when `max_age_ms` is not
    positive.
    """
    if max_age_ms <= 0:
        raise ValueError("a quote's maximum age must be positive")
    return math.sqrt(max_age_ms / HOUR_MS)


def need_bps(divergence_bps, hourly_tail_bps, max_age_ms):
    """Returns the need in bps: the divergence limit plus one bp, plus the hourly tail scaled to the quote age.

    The engine truncates the divergence to whole bps before it compares, so the limit admits quotes that are up to
    just under `divergence_bps + 1` bps apart.
    """
    return divergence_bps + 1 + hourly_tail_bps * horizon_scale(max_age_ms)


def round_up(value_bps, floor, step=LAUNCH_STEP_BPS):
    """Returns the smallest multiple of `step` at or above `value_bps`, or `floor` when `value_bps` is not above it.

    The floor is in whole bps. A value that is no more than 1e-12 steps above a multiple of `step` stays on that
    multiple.
    """
    if value_bps <= floor:
        return floor
    return int(math.ceil(value_bps / step - 1e-12)) * step


def exceedance(rows, unit, divergence_bps, max_age_ms, ceiling_bps):
    """Returns the share of active hours whose need would exceed `ceiling_bps`, or `None` when no hour is active.

    `rows` holds one market's hourly bars, as four integer log returns a row in units of `unit`. The fourth return
    is the in-bar move. An hour is closed, and is not counted, when its first return is the smallest `int32`.
    """
    import numpy as np
    active = rows[:, 0] != np.iinfo(np.int32).min
    values = rows[active].astype(np.float64) / unit
    if not len(values):
        return None
    moves = np.abs(np.expm1(values[:, 3])) * 10_000
    needs = need_bps(divergence_bps, moves, max_age_ms)
    return float(np.mean(needs > ceiling_bps))


def propose(item, params):
    """Returns the results row for one market, from its statistics `item` and the genesis parameters `params`.

    The row has status `blocked_pending_evidence`, no proposed ceiling and confidence `none` in three cases. The
    calibration sample may have no bootstrap interval. It may have fewer than `MIN_CALIBRATION_HOURS` active hours.
    The validation sample may have fewer than `MIN_VALIDATION_HOURS`.

    Otherwise the calibration need uses the upper end of the bootstrap interval of the hourly p99, and the
    validation need uses the validation sample's hourly p99. The proposed ceiling rounds up the larger of the two
    needs. A market in `PROXY_SYMBOLS` has low confidence, and every other market has moderate confidence.
    """
    market = item["market"]
    rules = market["price_rules"]
    charge = launch_close_charge_tenth_bps(params, market)
    floor = floor_bps(charge)
    margin = market["margin_tiers"][0]["bps"]
    calibration, validation = item["calibration"], item["validation"]
    interval = calibration.get("hourly_p99_week_block_bootstrap")
    row = {
        "market_id": market["id"], "symbol": market["symbol"], "asset_class": market["asset_class"],
        "source": item.get("source"), "ticker": item.get("ticker"), "instrument_note": item.get("instrument_note"),
        "max_age_ms": rules["max_age_ms"], "max_divergence_bps": rules["max_divergence_bps"],
        "min_initial_margin_bps": margin, "launch_close_charge_tenth_bps": charge, "floor_bps": floor,
        "calibration_active_hours": calibration["active_hours"],
        "validation_active_hours": validation["active_hours"],
        "evidence_flags": CLASS_FLAGS[market["asset_class"]] + (
            ["proxy: " + PROXY_SYMBOLS[market["symbol"]]] if market["symbol"] in PROXY_SYMBOLS else []),
    }
    if (interval is None or calibration["active_hours"] < MIN_CALIBRATION_HOURS
            or validation["active_hours"] < MIN_VALIDATION_HOURS):
        return row | {"status": "blocked_pending_evidence", "proposed_ceiling_bps": None,
                      "confidence": "none"}
    divergence, age = rules["max_divergence_bps"], rules["max_age_ms"]
    calibration_need = need_bps(divergence, interval["p975_bps"], age)
    calibration_ceiling = round_up(calibration_need, floor)
    validation_need = need_bps(divergence, validation["abs_hourly_p99_bps"], age)
    validation_max = need_bps(divergence, validation["abs_hourly_max_bps"], age)
    need = max(calibration_need, validation_need)
    ceiling = round_up(need, floor)
    doubled = round_up(need_bps(divergence, 2 * max(interval["p975_bps"], validation["abs_hourly_p99_bps"]), age),
                       floor)
    proxy = market["symbol"] in PROXY_SYMBOLS
    return row | {
        "status": "proposed_low_confidence" if proxy else "proposed",
        "confidence": "low" if proxy else "moderate",
        "calibration_hourly_p99_bps": calibration["abs_hourly_p99_bps"],
        "calibration_hourly_p99_upper_bps": interval["p975_bps"],
        "validation_hourly_p99_bps": validation["abs_hourly_p99_bps"],
        "calibration_need_bps": calibration_need, "validation_need_bps": validation_need,
        "need_bps": need, "calibration_only_ceiling_bps": calibration_ceiling,
        "validation_covered_by_calibration_ceiling": calibration_ceiling >= validation_need,
        "validation_max_need_bps": validation_max,
        "proposed_ceiling_bps": ceiling,
        "ceiling_binding_constraint": "launch charge" if need <= floor else "reference-risk need",
        "ceiling_percent_of_min_margin": ceiling / margin * 100,
        "within_burden_limit": ceiling / margin * 100 <= BURDEN_LIMIT_PERCENT,
        "ceiling_if_volatility_doubled_bps": doubled,
    }
