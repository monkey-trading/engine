"""This module holds the rules that turn the binary stages' tables into the proposal's values, and formats the proposal.

The rules are small pure functions, such as the settlement window, the cut-off, the base spread and the payout
ceilings. The proposal is formatted as the genesis file's section.

This module does not read the stages' tables or write any file. `opts.stage_binproposal` reads the tables, calls these
rules and writes the results.
"""

import math

from opts.common import CURRENCIES

KINDS = ("hourly", "daily", "weekly")
# The expiries that the proposal lists. Hourly expiries are analysed and not listed, because at a 5-minute window their
# per-strike ceilings, about $11 for BTC and $110 for ETH, are too small to list.
LAUNCH_KINDS = ("daily", "weekly")
# The weekly grid sits half a daily rung from the daily grid, so that no strike is on both grids.
WEEKLY_OFFSET_OF_DAILY_RUNG = 0.5
LIFE_MIN = {"hourly": 60, "daily": 1440, "weekly": 10_080}
LIFE_MS = {k: v * 60_000 for k, v in LIFE_MIN.items()}
WINDOW_GRID_MIN = (1, 2, 5, 10, 15, 30, 60)
# The settlement window of the options' series, in minutes. Daily and weekly bets use the same window.
OPTION_WINDOW_MIN = 30
# A settlement window may be at most this share of a bet's life. A window of this share cuts the variance of the
# settlement average by one ninth of the variance of the bet's whole life.
MAX_WINDOW_SHARE = 1 / 6
# The push that a payout ceiling is priced at, as a share of a rung's spacing. This is an assumption. An attacker
# beside a strike needs a smaller push.
REACH = 0.25
# The divergence limit, in basis points, of `config/production-genesis.toml`. Sources further apart than this give no
# price.
DIVERGENCE_BPS = 25
BAD_QUOTE_S = 60
# The widest spread, as a width, that the lag term may ask for at the money at the median level. It sets the cut-off.
CUTOFF_SPREAD = 0.10
# A bet whose spread would be wider than this is rejected.
MAX_SPREAD = 0.20
# The shares of a rung that a push is tried at, to see how far it must move the settlement.
REACHES = (1 / 16, 1 / 8, 1 / 4, 1 / 2)
BASE_SPREAD_STEP = 0.005
BASE_SPREAD_FLOOR = 0.01
# A tail floor holds from this many standard deviations out. Inside that distance the normal price stands.
FLOOR_FROM_K = 1.0
TICK = 0.001
# A strike step is one of these tenths times a power of ten, which is 1, 2, 2.5 or 5 (`opts.binary.STEPS`).
STEP_TENTHS = [10, 20, 25, 50]
# The lives, in milliseconds, that the ratios and the floor tables belong to.
LIFE_KNOTS_MS = (("hourly", 3_600_000), ("daily", 86_400_000), ("weekly", 604_800_000))


def bps(x: float) -> int:
    return int(round(x * 1e4))


def bad_quote_shift_bps(window_min):
    """Returns the most that a bad quote moves a settlement average, in basis points of the index.

    The bad quote comes from one of two sources that is wrong by the divergence limit, `DIVERGENCE_BPS`, and is
    live for `BAD_QUOTE_S` seconds. The average's window is `window_min` minutes long.
    """
    return DIVERGENCE_BPS / 2.0 * (BAD_QUOTE_S / 60.0) / window_min


def pick_window(kind, spacing_bps):
    """Returns the settlement window of a bet of `kind`, in minutes.

    Daily and weekly bets settle over the option series' window. An hourly bet takes the shortest window that meets
    two conditions. The window is at most `MAX_WINDOW_SHARE` of the bet's life. Under it, a bad quote moves the
    average by at most `REACH` of a rung's spacing. The argument `spacing_bps` is that spacing in basis points of the
    index. When no window qualifies, the function returns the longest window that the share allows.
    """
    if kind != "hourly":
        return OPTION_WINDOW_MIN
    allowed = [w for w in WINDOW_GRID_MIN if w <= LIFE_MIN[kind] * MAX_WINDOW_SHARE]
    ok = [w for w in allowed if bad_quote_shift_bps(w) <= REACH * spacing_bps]
    return min(ok) if ok else max(allowed)


def pick_cutoff(window_min, lag_spreads):
    """Returns the shortest cut-off, in minutes, that is at least the window and has a lag spread at the money of at
    most `CUTOFF_SPREAD`.

    The argument `lag_spreads` maps a cut-off in minutes to that spread. When no cut-off qualifies, the function
    returns the longest one in `lag_spreads`.
    """
    ok = sorted(c for c, s in lag_spreads.items() if s <= CUTOFF_SPREAD and c >= window_min)
    return ok[0] if ok else max(lag_spreads)


def base_spread(tails):
    """Returns the base spread of one horizon's table.

    The spread is twice the largest gap, at distances `k` below `FLOOR_FROM_K`, between two prices. One is
    the normal price of a strike. The other is the share of history that finished beyond it, taken as the mean of
    the two sides, so that the sample's drift is not priced. The result is rounded up to `BASE_SPREAD_STEP` and is
    at least `BASE_SPREAD_FLOOR`. From `FLOOR_FROM_K` on, the tail floors take the price to history's share.

    The argument `tails` is the horizon's rows of `jump_tails`, with the fields `k`, `up`, `down` and
    `normal_one_side`, which is the normal's one-sided share. A bet of a longer kind passes through the life of
    every shorter table, so `opts.stage_binrules` takes the largest base over the horizons up to the bet's own.
    """
    edge = 0.0
    for r in tails:
        if r["k"] < FLOOR_FROM_K:
            edge = max(edge, abs((r["up"] + r["down"]) / 2.0 - r["normal_one_side"]))
    return max(BASE_SPREAD_FLOOR, math.ceil(2.0 * edge / BASE_SPREAD_STEP - 1e-9) * BASE_SPREAD_STEP)


def steps_compatible(weekly_step_usd, daily_step_usd):
    """Returns whether the weekly step is a whole multiple of the daily step.

    A whole multiple keeps a weekly strike a fixed distance from the daily grid when the weekly grid is shifted.
    """
    q = weekly_step_usd / daily_step_usd
    return q >= 1.0 and abs(q - round(q)) < 1e-9


def daily_strikes_in_reach(push_usd, daily_rung_usd, offset_share=WEEKLY_OFFSET_OF_DAILY_RUNG, compatible=True):
    """Returns the most daily strikes that a push of `push_usd` can flip beside a weekly strike that it flips.

    The push is an interval of that length, with its ends included, that contains the weekly strike. The weekly
    strike lies `offset_share` of a daily rung from the daily grid. When `compatible` is false, the steps are not
    whole multiples, the grids may coincide anywhere, and the function places the weekly strike on the daily grid.
    """
    near = (offset_share if compatible else 0.0) * daily_rung_usd
    tol = 1e-9 * daily_rung_usd
    # The daily strikes' positions relative to the weekly strike.
    points = [-near + k * daily_rung_usd for k in range(-int(push_usd // daily_rung_usd) - 2, int(push_usd // daily_rung_usd) + 3)]
    starts = [x for x in points if -push_usd - tol <= x <= tol] + [-push_usd, 0.0]
    return max(sum(1 for x in points if a - tol <= x <= a + push_usd + tol) for a in starts)


def weekly_ceiling_net_of_daily(weekly_gross_ceiling_usdc, daily_ceiling_usdc, push_usd, daily_rung_usd, compatible=True):
    """Returns the weekly strike's ceiling less the payouts of the daily strikes that the same push can reach.

    Each daily strike counts at the daily ceiling. The result holds the payout of everything that one push flips
    within what the push costs. It is never below zero, and it has two significant figures.
    """
    n = daily_strikes_in_reach(push_usd, daily_rung_usd, compatible=compatible)
    return payout_ceiling(max(weekly_gross_ceiling_usdc - n * daily_ceiling_usdc, 0.0))


def payout_ceiling(cost_usd, window_min=1):
    """Returns the most that one strike may pay, in USDC, rounded down to two significant figures.

    The result is `cost_usd` times `window_min`. The argument `cost_usd` is the cost of the cheapest push that moves
    the settlement by `REACH` of a rung, and `window_min` is the number of minutes of the window. The push must be
    held through each minute, because the book refills at least that often. The function returns 0 when the
    product is not positive.
    """
    x = cost_usd * window_min
    if x <= 0:
        return 0.0
    scale = 10.0 ** (math.floor(math.log10(x)) - 1)
    return float(math.floor(x / scale) * scale)


def tenth_bps(share: float) -> int:
    """Returns a share of NAV in tenths of a basis point, rounded down. Rounding down makes a cap tighter."""
    return int(math.floor(share * 100_000))


def toml(p: dict) -> str:
    """Returns the proposal in genesis format.

    The argument `p` is `{"tick": float, "underlyings": {currency: {...}}}`, which `opts.stage_binproposal` builds.
    """
    lines = [
        "# Proposed by research/options-calibration for the owner's decision; not applied. The section and its keys are",
        "# a proposal: the binary feature fixes the table the engine reads. A level is in basis points of 1.0 (45 vol points is",
        "# 4500), a price or spread in basis points of the 1 USDC a contract pays (a 2 cent spread is 200). A cap is a share of",
        "# house NAV in tenths of a basis point and, in USDC, a ceiling that holds whatever the NAV. A payout cap bounds what the house",
        "# could lose on a series, its payout less the premiums it collected, checked after every fill: over one strike for its larger",
        "# side, or over all of an expiry's strikes whichever way it settles. A USDC ceiling bounds the gross payout of a strike's",
        "# larger side, whatever the premiums. The settlement window and the USDC ceilings hold while the index stays inside the band,",
        "# at a quoted level at or above the 10th percentile (about nine hours in ten),",
        "# `spot_band_low_usd` to `spot_band_high_usd` of each kind in results/binary_rules.json. Times are milliseconds.",
        "# The quoted level of a bet is the 30-day volatility index times the ratio of its life left (`vol_ratio_by_life_bps`, straight",
        "# between its lives in the log of the life, held at its ends; the median move of the index is a normal's at that level), times the",
        "# root mean square of `hour_factor_bps` over the UTC hours the bet has left, over its value for a whole day. A yes price is the",
        "# normal's chance that the settlement ends at or above the strike with no drift of the log index, N(ln(S/K)/s), where s is the",
        "# level's deviation over the life left less two thirds of the settlement window (the average's variance). A yes price is then",
        "# floored by `tail_floors` at the strike's distance in standard deviations of that level, the tables of the lives either side of the",
        "# bet's life weighted by the log of it: `up_bps` is the least a yes price is worth above the index and `down_bps` is one less its",
        "# greatest below it, each holding at its first value inside its first distance. The price is quoted with the larger of",
        "# `base_spread_bps` and twice the lag term, the largest change of the floored price for `lag_move_tenth_bps` of index move either",
        "# way: a spread is the width between what a client pays and what the client sells back at, and half of it is paid on the way in. A",
        "# bet whose spread would exceed `max_spread_bps` is refused. A ladder's strike step is the round number in `strike_steps_tenths`",
        "# nearest `rung_spacing_sd_bps` of a standard deviation of the bet's life at its listing, and it holds the rungs that cover",
        "# `ladder_half_length_sd_bps` of them either side of the index. A weekly step is the whole number of daily steps nearest that round",
        "# number in log distance, a tie taking the larger (it is then not always in `strike_steps_tenths`), and the days of a week keep",
        "# the daily step the weekly was listed with, so that the shift below holds all week; the daily ceilings hold while the index",
        "# stays inside that step's band for the week. Each expiry has a grid of its own: the weekly grid is shifted by",
        "# `strike_offset_of_daily_rung_bps` of a daily rung, so that a daily push reaches no weekly strike (the weekly step is a whole multiple of the daily step), and the",
        "# weekly ceiling is net of the daily strikes a weekly push still reaches. Hourly expiries are not listed.",
        "[genesis.params.binaries]",
        f"price_tick_bps = {bps(p['tick'])}",
        "",
    ]
    for cur in CURRENCIES:
        u = p["underlyings"][cur]
        lines += [
            "[[genesis.params.binaries.underlyings]]",
            f'symbol = "{cur}-USD"',
            f"lag_move_tenth_bps = {u['lag_tenth_bps']}",
            f"atm_vol_floor_bps = {bps(u['level_floor_pts'] / 100)}",
            f"atm_vol_ceiling_bps = {bps(u['level_ceiling_pts'] / 100)}",
            f"max_step_per_minute_bps = {bps(u['step_minute_pts'] / 100)}",
            f"max_step_per_hour_bps = {bps(u['step_hour_pts'] / 100)}",
            f"staleness_ms = {u['staleness_ms']}",
            f"vol_ratio_by_life_bps = [{', '.join(f'[{life}, {bps(u['vol_ratio'][h])}]' for h, life in LIFE_KNOTS_MS)}]",
            f"hour_factor_bps = [{', '.join(str(bps(f)) for f in u['hour_factor'])}]",
            "",
        ]
        for horizon, life in LIFE_KNOTS_MS:
            t = u["tail_floors"][horizon]
            lines += [
                "[[genesis.params.binaries.underlyings.tail_floors]]",
                f"life_ms = {life}",
                f"up_bps = [{', '.join(f'[{bps(k)}, {bps(f)}]' for k, f in t['up'])}]",
                f"down_bps = [{', '.join(f'[{bps(k)}, {bps(f)}]' for k, f in t['down'])}]",
                "",
            ]
        for kind in LAUNCH_KINDS:
            e = u["expiries"][kind]
            lines += [
                "[[genesis.params.binaries.underlyings.expiries]]",
                f'kind = "{kind}"',
                f"life_ms = {LIFE_MS[kind]}",
                f"settlement_window_ms = {e['window_min'] * 60_000}",
                f"cutoff_ms = {e['cutoff_min'] * 60_000}",
                f"rung_spacing_sd_bps = {bps(e['alpha'])}",
                f"strike_steps_tenths = {STEP_TENTHS}" if kind == "daily" else "strike_step_whole_multiple_of_daily = true",
                f"ladder_half_length_sd_bps = {bps(e['half_width_sd'])}",
                f"base_spread_bps = {bps(e['base_spread'])}",
                f"max_spread_bps = {bps(MAX_SPREAD)}",
                f"max_strike_payout_tenth_bps = {e['cap_strike_tenth_bps']}",
                f"max_expiry_payout_tenth_bps = {e['cap_expiry_tenth_bps']}",
                f"strike_offset_of_daily_rung_bps = {bps(WEEKLY_OFFSET_OF_DAILY_RUNG) if kind == 'weekly' else 0}",
                f"max_strike_payout_usdc = \"{e['payout_ceiling_usdc']:.0f}\"",
                "",
            ]
    return "\n".join(lines)
