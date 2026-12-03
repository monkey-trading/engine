"""The rules that turn the binary stages' tables into the proposal's values, and the proposal in genesis format."""

import math

from opts.common import CURRENCIES

KINDS = ("hourly", "daily", "weekly")
LAUNCH_KINDS = ("daily", "weekly")  # the expiries the proposal lists: hourly is analysed here and deferred, its ceilings being a few dollars
WEEKLY_OFFSET_OF_DAILY_RUNG = 0.5  # the weekly grid sits half a daily rung from the daily one, so that no strike is on both
LIFE_MIN = {"hourly": 60, "daily": 1440, "weekly": 10_080}
LIFE_MS = {k: v * 60_000 for k, v in LIFE_MIN.items()}
WINDOW_GRID_MIN = (1, 2, 5, 10, 15, 30, 60)
OPTION_WINDOW_MIN = 30  # the option series' settlement average (#640): the daily and weekly bets settle as they do
MAX_WINDOW_SHARE = 1 / 6  # a window longer than this share of a bet's life takes up to a ninth of its variance
REACH = 0.25  # of a rung's spacing: the push a payout ceiling is priced at, an assumption (an attacker beside a strike needs less)
DIVERGENCE_BPS = 25  # config/production-genesis.toml: sources further apart than this give no price
BAD_QUOTE_S = 60
CUTOFF_SPREAD = 0.10  # the widest spread, a width, the lag term may ask at the money at the median level, which sets the cut-off
MAX_SPREAD = 0.20  # a bet whose spread would be wider is refused
REACHES = (1 / 16, 1 / 8, 1 / 4, 1 / 2)  # of a rung, tried for how far a push must move the settlement
BASE_SPREAD_STEP = 0.005
BASE_SPREAD_FLOOR = 0.01
FLOOR_FROM_K = 1.0  # a tail floor holds from this many standard deviations out; inside it the normal price stands
TICK = 0.001
STEP_TENTHS = [10, 20, 25, 50]  # a strike step is one of these tenths times a power of ten: 1, 2, 2.5 or 5 (opts.binary.STEPS)
LIFE_KNOTS_MS = (("hourly", 3_600_000), ("daily", 86_400_000), ("weekly", 604_800_000))  # the lives the ratios and the floor tables belong to


def bps(x: float) -> int:
    return int(round(x * 1e4))


def bad_quote_shift_bps(window_min):
    """The most a source that is wrong by the divergence limit and live for `BAD_QUOTE_S` seconds moves an average."""
    return DIVERGENCE_BPS / 2.0 * (BAD_QUOTE_S / 60.0) / window_min


def pick_window(kind, spacing_bps):
    """The settlement window, minutes. Daily and weekly bets settle as the option series do. An hourly one takes the
    shortest window within `MAX_WINDOW_SHARE` of its life under which a bad quote moves the average by no more than
    `REACH` of a rung's spacing (`spacing_bps`, in bps of the index)."""
    if kind != "hourly":
        return OPTION_WINDOW_MIN
    allowed = [w for w in WINDOW_GRID_MIN if w <= LIFE_MIN[kind] * MAX_WINDOW_SHARE]
    ok = [w for w in allowed if bad_quote_shift_bps(w) <= REACH * spacing_bps]
    return min(ok) if ok else max(allowed)


def pick_cutoff(window_min, lag_spreads):
    """The shortest cut-off, minutes, no shorter than the window, whose lag spread at the money is within `CUTOFF_SPREAD`.
    `lag_spreads` maps cut-off minutes to that spread."""
    ok = sorted(c for c, s in lag_spreads.items() if s <= CUTOFF_SPREAD and c >= window_min)
    return ok[0] if ok else max(lag_spreads)


def base_spread(tails):
    """The base spread of one horizon's table (a bet of a longer kind passes through every shorter table's life, so its base is the
    largest over the horizons up to its own): twice the largest gap, inside the first floor's distance, between the normal price of a strike and
    the share of history that finished beyond it (the mean of the two sides, so the sample's drift is not priced), rounded up,
    and at least `BASE_SPREAD_FLOOR`. Beyond that distance the tail floors take the price to history's share. `tails` is the
    horizon's rows of jump_tails: k, up, down and the normal's one-sided share."""
    edge = 0.0
    for r in tails:
        if r["k"] < FLOOR_FROM_K:
            edge = max(edge, abs((r["up"] + r["down"]) / 2.0 - r["normal_one_side"]))
    return max(BASE_SPREAD_FLOOR, math.ceil(2.0 * edge / BASE_SPREAD_STEP - 1e-9) * BASE_SPREAD_STEP)


def steps_compatible(weekly_step_usd, daily_step_usd):
    """Whether the weekly step is a whole multiple of the daily step, which is what keeps a weekly strike a fixed distance from the
    daily grid when the weekly grid is shifted."""
    q = weekly_step_usd / daily_step_usd
    return q >= 1.0 and abs(q - round(q)) < 1e-9


def daily_strikes_in_reach(push_usd, daily_rung_usd, offset_share=WEEKLY_OFFSET_OF_DAILY_RUNG, compatible=True):
    """The most daily strikes a push of `push_usd` can flip beside a weekly strike it flips. The push is an interval of that length
    (ends included) containing the weekly strike; the weekly strike lies `offset_share` of a daily rung from the daily grid, or on it
    when the steps are not compatible (the grids may then coincide anywhere)."""
    near = (offset_share if compatible else 0.0) * daily_rung_usd
    tol = 1e-9 * daily_rung_usd
    points = [-near + k * daily_rung_usd for k in range(-int(push_usd // daily_rung_usd) - 2, int(push_usd // daily_rung_usd) + 3)]  # relative to the weekly strike
    starts = [x for x in points if -push_usd - tol <= x <= tol] + [-push_usd, 0.0]
    return max(sum(1 for x in points if a - tol <= x <= a + push_usd + tol) for a in starts)


def weekly_ceiling_net_of_daily(weekly_gross_ceiling_usdc, daily_ceiling_usdc, push_usd, daily_rung_usd, compatible=True):
    """The weekly strike's ceiling less the daily strikes the same push can reach, each at the daily ceiling, so that the payout of
    everything one push flips stays within what the push costs (never below zero), as two significant figures."""
    n = daily_strikes_in_reach(push_usd, daily_rung_usd, compatible=compatible)
    return payout_ceiling(max(weekly_gross_ceiling_usdc - n * daily_ceiling_usdc, 0.0))


def payout_ceiling(cost_usd, window_min=1):
    """The most one strike may pay: the cheapest push that moves the settlement by `REACH` of a rung, once for each minute of
    the window it must be held through (the book refills at least that often), rounded down to two significant figures."""
    x = cost_usd * window_min
    if x <= 0:
        return 0.0
    scale = 10.0 ** (math.floor(math.log10(x)) - 1)
    return float(math.floor(x / scale) * scale)


def tenth_bps(share: float) -> int:
    """A share of NAV in tenths of a basis point, rounded down: a cap errs tight."""
    return int(math.floor(share * 100_000))


def toml(p: dict) -> str:
    """`p` is {"tick": float, "underlyings": {cur: {...}}}, built by the stage."""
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
