#!/usr/bin/env python3
"""Writes `crates/core/tests/vectors/binary_maths.json`, the known answers that the tests hold the quotes and strike
ladders of `engine-core`'s binary options to.

The reference is the calibration study's model. It is in `research/options-calibration/opts/binary.py`, `quote.py`,
`binhouse.py` and `stage_ladder.py`, and in the header of `results/binary_proposal.toml`. The script restates the model
in mpmath 1.3.0 at 60 digits, so each answer is exact far past the 18 decimals that the engine computes at. The script
reads its parameters from the proposal's TOML file.

Each money answer is an integer scaled by 10^18, called `wide`. It is rounded to nearest, and halves round up. The
inputs are `Fixed` raw integers, which have nine decimals. The inputs come from a fixed random seed, so the file is the
same on every run.

The script leaves out a ladder case when its answer is within rounding noise of a decision. Such a decision is a tie
between two round numbers, or a ceiling that falls at an integer. The script also leaves out a ladder case whose step
has more than nine decimals. It prints how many ladder cases it left out. It leaves out no quote case.

The script does not run the engine. `crates/core/tests/binary_maths.rs` reads the file and checks the engine against it.

Run it from a virtualenv with mpmath that is outside the repository, from the repository root:
    python -I scripts/binary-vectors.py
"""
import json
import random
import tomllib
from datetime import datetime, timezone
from pathlib import Path

from mpmath import ceil, exp, floor, ln, mp, mpf, ncdf, sqrt

mp.dps = 60
UNIT = 10**9
WIDE = 10**18
MS_PER_YEAR = 365 * 86_400_000
HOUR_MS = 3_600_000
ROOT = Path(__file__).resolve().parent.parent
PROPOSAL = ROOT / "research/options-calibration/results/binary_proposal.toml"
OUT = ROOT / "crates/core/tests/vectors/binary_maths.json"
MARKETS = {"BTC-USD": 1, "ETH-USD": 2}
TICK_BPS = 10


def wide(x):
    return str(int(floor(mpf(x) * WIDE + mpf(1) / 2)))


def raw(x):
    return int(floor(mpf(x) * UNIT + mpf(1) / 2))


def ms_of(year, month, day, hour=0, minute=0, second=0, millis=0):
    d = datetime(year, month, day, hour, minute, second, tzinfo=timezone.utc)
    return int(d.timestamp()) * 1000 + millis


# ---- the model ---------------------------------------------------------------------------------------------


def ratio_at(knots, life_ms):
    """Returns the volatility ratio at a life of `life_ms`, which `quote.ratio_at` in the study also computes.

    The ratio is linear in the logarithm of the life between the knots. Outside the first and last knots, it keeps
    the ratio of the nearest one.
    """
    if life_ms <= knots[0][0]:
        return mpf(knots[0][1]) / 10**4
    if life_ms >= knots[-1][0]:
        return mpf(knots[-1][1]) / 10**4
    for (l0, r0), (l1, r1) in zip(knots, knots[1:]):
        if l0 <= life_ms < l1:
            w = (ln(life_ms) - ln(l0)) / (ln(l1) - ln(l0))
            return (mpf(r0) + (mpf(r1) - mpf(r0)) * w) / 10**4


def remaining_factor(factors, start, end):
    """Returns the root mean square of the hour factors over [start, end), divided by that of a whole day.

    The study's `quote.remaining_factor` computes the same value.
    """
    total, t = mpf(0), start
    while t < end:
        hour = t // HOUR_MS
        nxt = min((hour + 1) * HOUR_MS, end)
        total += mpf(factors[hour % 24]) ** 2 * (nxt - t)
        t = nxt
    day = sum(mpf(f) ** 2 for f in factors) / 24
    return sqrt(total / (end - start) / day)


def deviation(u, level_bps, start, end, window_ms):
    """Returns `s`, the deviation that `binary.t_eff` in the study gives.

    It is the quoted level, scaled by the volatility ratio and the hour factors, times the square root of the life less
    two thirds of the settlement window, in years.
    """
    life = end - start
    atm = mpf(level_bps) / 10**4 * ratio_at(u["vol_ratio_by_life_bps"], life) * remaining_factor(u["hour_factor_bps"], start, end)
    w = min(window_ms, life)
    return atm * sqrt((mpf(life) - 2 * mpf(w) / 3) / MS_PER_YEAR)


def interp(table, k):
    """Returns the value of `table` at `k`, as `numpy.interp` does.

    The value is linear between points, and constant outside the first and last ones.
    """
    if k <= mpf(table[0][0]) / 10**4:
        return mpf(table[0][1]) / 10**4
    if k >= mpf(table[-1][0]) / 10**4:
        return mpf(table[-1][1]) / 10**4
    for (k0, f0), (k1, f1) in zip(table, table[1:]):
        a, b = mpf(k0) / 10**4, mpf(k1) / 10**4
        if a <= k < b:
            return (mpf(f0) + (mpf(f1) - mpf(f0)) * (k - a) / (b - a)) / 10**4


def floors(tables, life_ms, dist):
    tabs = sorted(tables, key=lambda t: t["life_ms"])

    def at(t):
        return interp(t["up_bps"], dist), interp(t["down_bps"], dist)

    if life_ms <= tabs[0]["life_ms"]:
        return at(tabs[0])
    if life_ms >= tabs[-1]["life_ms"]:
        return at(tabs[-1])
    for a, b in zip(tabs, tabs[1:]):
        if a["life_ms"] <= life_ms < b["life_ms"]:
            w = (ln(life_ms) - ln(a["life_ms"])) / (ln(b["life_ms"]) - ln(a["life_ms"]))
            (ua, da), (ub, db) = at(a), at(b)
            return ua + (ub - ua) * w, da + (db - da) * w


def yes(u, x, s, life_ms):
    """Returns the yes price that `floored_by_life` (`binhouse.yes_mid` in the study) gives.

    The price is N(x / s), the normal distribution's CDF. It is kept at least at the up floor when x / s is zero or
    below, and at most at one less the down floor otherwise. Both floors are read at the distance |x / s|.
    """
    r = x / s
    p = ncdf(r)
    up, dn = floors(u["tail_floors"], life_ms, abs(r))
    return max(p, up) if r <= 0 else min(p, 1 - dn)


def quote(u, e, spot_raw, strike_raw, level_bps, now, expiry):
    life = expiry - now
    s = deviation(u, level_bps, now, expiry, e["settlement_window_ms"])
    x = ln(mpf(spot_raw) / strike_raw)
    mid = yes(u, x, s, life)
    move = ln(1 + mpf(u["lag_move_tenth_bps"]) / 10**5)
    lag = max(abs(yes(u, x + move, s, life) - mid), abs(yes(u, x - move, s, life) - mid))
    spread = max(mpf(e["base_spread_bps"]) / 10**4, 2 * lag)
    return mid, spread


def tick_round(value, tick, up):
    q = value / tick
    return (ceil(q) if up else floor(q)) * tick


# ---- the ladders --------------------------------------------------------------------------------------------


def candidates(tenths):
    return sorted({mpf(t) * mpf(10) ** k / 10 for k in range(-8, 9) for t in tenths})


def nearest_round(tenths, x):
    """Returns the round number nearest `x` in log distance, and the gap to the runner-up.

    When two round numbers are equally near, the smaller one wins. The gap is the relative difference of the two
    distances. The caller uses it to leave out a case that is within rounding noise of a tie.
    """
    ranked = sorted((abs(ln(c / x)), c) for c in candidates(tenths))
    return ranked[0][1], (ranked[1][0] - ranked[0][0]) / max(ranked[0][0], mpf(10) ** -6)


def weekly_pick(round_number, daily):
    lo = max(1, int(floor(round_number / daily)))
    a, b = lo * daily, (lo + 1) * daily
    da, db = abs(ln(round_number / a)), abs(ln(round_number / b))
    return (b if db <= da else a), abs(da - db)


def grid_raw(spot_raw, step_raw, offset_raw, n):
    """Returns the strikes of `binary.ladder` on raw integers.

    The grid is the multiples of `step_raw`, shifted by `offset_raw`. The result holds the grid point at or below the
    spot, `n` grid points below it and `n` above it, and keeps only the strikes above zero.
    """
    base = (spot_raw - offset_raw) // step_raw
    return [k for k in ((base + j) * step_raw + offset_raw for j in range(-n, n + 1)) if k > 0]


# ---- the cases -----------------------------------------------------------------------------------------------


def underlyings(doc):
    out = {}
    for u in doc["genesis"]["params"]["binaries"]["underlyings"]:
        name = u["symbol"]
        body = {k: v for k, v in u.items() if k != "symbol"}
        body["market"] = MARKETS[name]
        out[name.split("-")[0]] = body
    return out


def expiry(u, kind):
    return next(e for e in u["expiries"] if e["kind"] == kind)


def main():
    doc = tomllib.loads(PROPOSAL.read_text())
    # Drops `life_ms` from each expiry's terms before they are written to the output. The proposal's terms carry it,
    # and the engine's `BinaryExpiry` has no such field.
    for underlying in doc["genesis"]["params"]["binaries"]["underlyings"]:
        for terms in underlying["expiries"]:
            terms.pop("life_ms", None)
    unders = underlyings(doc)
    rng = random.Random(1487)
    # A Friday at 08:00 UTC, the time at which a weekly expires.
    friday = ms_of(2026, 12, 11, 8)
    spots = {"BTC": [105_000, 60_000.5, 250_000, 31_337.123456789], "ETH": [3_100, 1_800.55, 5_000.25, 640.5]}
    levels = {"BTC": [1000, 2600, 3500, 5000, 6500, 8000, 12000, 17500, 25000], "ETH": [1000, 3000, 4500, 6000, 9000, 14000, 22500, 30000]}
    quotes = []
    # The lives run from one minute to seven days, and some are not whole seconds. Each life ends at the expiry, which
    # is the Friday time above or up to one hour after it.
    lives = [60_000, 5 * 60_000, 20 * 60_000, 45 * 60_000, HOUR_MS, 2 * HOUR_MS, 3 * HOUR_MS + 1234, 6 * HOUR_MS, 11 * HOUR_MS + 1,
             17 * HOUR_MS, 23 * HOUR_MS, 24 * HOUR_MS, 30 * HOUR_MS, 48 * HOUR_MS + 999, 72 * HOUR_MS, 4 * 24 * HOUR_MS + 5 * HOUR_MS,
             5 * 86_400_000, 6 * 86_400_000 + 7 * HOUR_MS, 7 * 86_400_000]
    for cur in ("BTC", "ETH"):
        u = unders[cur]
        for life in lives:
            kind = "daily" if life <= 24 * HOUR_MS else "weekly"
            e = expiry(u, kind)
            for spot in rng.sample(spots[cur], 2):
                for level in rng.sample(levels[cur], 3):
                    expiry_ms = friday if rng.random() < 0.8 else friday + rng.randrange(1, 3_600_000)
                    now = expiry_ms - life
                    s = deviation(u, level, now, expiry_ms, e["settlement_window_ms"])
                    for k in rng.sample([-7, -5.5, -4, -3, -2.2, -1.5, -1, -0.6, -0.2, -0.0001, 0, 0.0001, 0.3, 0.8, 1.2, 1.7, 2.5, 3.3, 4.5, 6, 9], 5):
                        strike = max(1, raw(mpf(spot) * exp(mpf(k) * s)))
                        spot_raw = raw(spot)
                        mid, spread = quote(u, e, spot_raw, strike, level, now, expiry_ms)
                        case = {"underlying": cur, "kind": kind, "spot": str(spot_raw), "strike": str(strike), "level_bps": level,
                                "now_ms": now, "expiry_ms": expiry_ms}
                        if spread > mpf(e["max_spread_bps"]) / 10**4:
                            case["refusal"] = "spread_too_wide"
                        else:
                            tick = mpf(TICK_BPS) / 10**4
                            low, high = tick, 1 - tick
                            ask_exact, bid_exact = mid + spread / 2, mid - spread / 2
                            case |= {
                                "mid": wide(mid), "spread": wide(spread), "ask_exact": wide(ask_exact), "bid_exact": wide(bid_exact),
                                "ask": wide(min(max(tick_round(ask_exact, tick, True), low), high)),
                                "bid": wide(min(max(tick_round(bid_exact, tick, False), low), high)),
                            }
                        quotes.append(case)
    # Inputs outside the quote's domain. Each has a zero spot, strike or level, or a life of zero or less, so the
    # engine rejects it whatever the parameters.
    domain = [
        {"spot": "0", "strike": str(raw(100_000)), "level_bps": 5000, "now_ms": friday - 86_400_000, "expiry_ms": friday},
        {"spot": str(raw(100_000)), "strike": "0", "level_bps": 5000, "now_ms": friday - 86_400_000, "expiry_ms": friday},
        {"spot": str(raw(100_000)), "strike": str(raw(100_000)), "level_bps": 0, "now_ms": friday - 86_400_000, "expiry_ms": friday},
        {"spot": str(raw(100_000)), "strike": str(raw(100_000)), "level_bps": 5000, "now_ms": friday, "expiry_ms": friday},
        {"spot": str(raw(100_000)), "strike": str(raw(100_000)), "level_bps": 5000, "now_ms": friday + 1, "expiry_ms": friday},
    ]
    for d in domain:
        quotes.append({"underlying": "BTC", "kind": "daily", **d, "refusal": "domain"})

    ladders, skipped = [], 0
    ladder_spots = {"BTC": [105_000.5, 98_765.4321, 60_000, 250_000, 12.34], "ETH": [3_100, 1_800.55, 5_000.25, 99.5, 1.2345]}
    for cur in ("BTC", "ETH"):
        u = unders[cur]
        daily, weekly = expiry(u, "daily"), expiry(u, "weekly")
        for spot in ladder_spots[cur]:
            for level in levels[cur]:
                # The listing is a Friday at 08:00 UTC, seven days before the expiry. The daily deviation covers the
                # day after the listing, and the weekly deviation covers the seven days to the expiry. Both use the
                # same level and a settlement window of zero.
                listing = friday - 7 * 86_400_000
                d_dev = deviation(u, level, listing, listing + 86_400_000, 0)
                w_dev = deviation(u, level, listing, friday, 0)
                spot_raw = raw(spot)
                sp = mpf(spot_raw) / UNIT
                d_round, d_gap = nearest_round(daily["strike_steps_tenths"], daily["rung_spacing_sd_bps"] / mpf(10**4) * d_dev * sp)
                w_round, w_gap = nearest_round(daily["strike_steps_tenths"], weekly["rung_spacing_sd_bps"] / mpf(10**4) * w_dev * sp)
                w_step, w_pick_gap = weekly_pick(w_round, d_round)
                if min(d_gap, w_gap) < mpf(10) ** -6 or w_pick_gap < mpf(10) ** -6 or d_round * UNIT != int(d_round * UNIT):
                    skipped += 1
                    continue
                def rungs(e, dev, step):
                    return int(max(1, ceil(sp * (exp(e["ladder_half_length_sd_bps"] / mpf(10**4) * dev) - 1) / step - mpf(10) ** -9))) + 1

                n_d = sp * (exp(daily["ladder_half_length_sd_bps"] / mpf(10**4) * d_dev) - 1) / d_round
                n_w = sp * (exp(weekly["ladder_half_length_sd_bps"] / mpf(10**4) * w_dev) - 1) / w_step
                if min(abs(n_d - round(n_d)), abs(n_w - round(n_w))) < mpf(10) ** -5 or w_step * UNIT != int(w_step * UNIT):
                    skipped += 1
                    continue
                d_raw, w_raw = raw(d_round), raw(w_step)
                offset = (d_raw * weekly["strike_offset_of_daily_rung_bps"]) // 10**4
                d_strikes = grid_raw(spot_raw, d_raw, 0, rungs(daily, d_dev, d_round))
                w_strikes = grid_raw(spot_raw, w_raw, offset, rungs(weekly, w_dev, w_step))
                ladders.append({
                    "underlying": cur, "spot": str(spot_raw), "level_bps": level, "listing_ms": listing, "weekly_expiry_ms": friday,
                    "daily_deviation": wide(d_dev), "weekly_deviation": wide(w_dev),
                    "daily_step": str(d_raw), "daily_strikes": [str(k) for k in d_strikes],
                    "weekly_step": str(w_raw), "weekly_offset": str(offset), "weekly_strikes": [str(k) for k in w_strikes],
                })
    doc_out = {
        "reference": "mpmath 1.3.0 at 60 digits, scripts/binary-vectors.py, the study's model in research/options-calibration",
        "price_tick_bps": TICK_BPS,
        "underlyings": unders,
        "quotes": quotes,
        "ladders": ladders,
    }
    OUT.write_text(json.dumps(doc_out, indent=0, sort_keys=True) + "\n")
    print(f"wrote {OUT}: {len(quotes)} quotes, {len(ladders)} ladders, {skipped} ladder cases left out for sitting on a decision")


main()
