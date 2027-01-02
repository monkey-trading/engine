"""These tests check the binary house model of `opts.binhouse`.

They cover which series matter to a window, the quote's hour factors and the fair yes price. They also cover the booked
profit and loss, the worst-case measures that the caps use, the spread limit and the strike grids of the proposal.
"""

import numpy as np
import pytest

from opts import binhouse as H
from opts import quote as Q

VOL = 50.0
# A table of tail floors that sets no floor.
TABLE = {"up": [(1.0, 0.0), (5.0, 0.0)], "down": [(1.0, 0.0), (5.0, 0.0)]}


def market(n=24 * 500, vol=VOL, seed=0, start_hour=0):
    """Returns `n` hours of a random walk at the volatility `vol`, which starts `start_hour` hours after the epoch.

    The epoch is a Thursday. The volatility index is constant at `vol`.
    """
    rng = np.random.default_rng(seed)
    hours = 3_600_000 * (start_hour + np.arange(n))
    ret = rng.standard_normal(n) * vol / 100.0 * np.sqrt(1 / 8760.0)
    return H.Day(hours, ret, np.full(n + 1, vol))


def rules(spread=0.0, lag=0.0, window=(0.0, 0.0, 0.0), cutoff=0.1, ratio=1.0):
    return H.Rules(window_h=dict(zip(H.KINDS, window)), cutoff_h={k: cutoff for k in H.KINDS}, base_spread={k: spread for k in H.KINDS},
                   lag_bps=lag, floors={h: TABLE for h in H.KINDS}, ratio={k: ratio for k in H.KINDS}, shape={k: (0.0, 0.0) for k in H.KINDS})


def results(day, rl, mix=None, paths=3000, seed=1, tilt=0.5):
    u = np.random.default_rng(seed).choice(day.starts(), paths)
    rng = np.random.default_rng(seed + 1)
    eps = rng.standard_normal((paths, H.SETTLE_NOISE_SLOTS))
    mix = mix or H.Mix(longshot=0.0)
    return u, {k: H.run_kind(day, u, k, rl, mix, rng, np.full(paths, tilt), eps) for k in H.KINDS}


def test_series_that_matter_to_the_window():
    # Hour 0 is a Thursday at 00:00.
    day = market(start_hour=0)
    u = np.array([20, 21, 22])
    lb, eb, ex = H.series_table(day, u, "hourly")
    assert ex.all() and lb.shape == (3, 24) and list(eb[0] - lb[0]) == [1] * 24
    lb, eb, ex = H.series_table(day, u, "daily")
    assert ex.all() and all(day.hod[e] == 8 for e in eb[:, 0]) and list((eb - lb)[0]) == [24, 24] and (lb[:, 1] == eb[:, 0]).all()
    # The first series settles inside the window, and the second settles after it.
    assert (eb[:, 0] > u).all() and (eb[:, 0] <= u + 24).all()
    # Friday 08:00 is hour 32. It settles in a window that starts at 20, and the next weekly is then listed. The next
    # weekly is not listed for a window that starts at 0.
    _, eb, ex = H.series_table(day, np.array([20, 0]), "weekly")
    assert list(eb[:, 0]) == [32, 32] and ex.tolist() == [[True, True], [True, False]]
    assert day.dow[32] == 4 and day.hod[32] == 8


def test_the_hours_a_bet_has_left_set_its_quote():
    day = market()
    rl = rules()
    rl.profile = tuple([0.5] * 12 + [1.4] * 12)
    cum = Q.cumulative_squares(rl.profile, day.hod)
    # The time left is inside hour 2.
    quiet = Q.remaining_factor(cum, np.array([2.5]), np.array([3]))
    assert float(quiet[0]) == pytest.approx(0.5)
    # The time left is a whole day.
    whole = Q.remaining_factor(cum, np.array([24.0]), np.array([48]))
    assert float(whole[0]) == pytest.approx(np.sqrt((0.25 * 12 + 1.96 * 12) / 24))
    # The time left is half of hour 11 and all of hour 12.
    mixed = Q.remaining_factor(cum, np.array([11.5]), np.array([13]))
    assert float(mixed[0]) == pytest.approx(np.sqrt((0.5 * 0.25 + 1.96) / 1.5))


def test_the_yes_price_is_the_share_of_history_that_finished_above_the_strike():
    # A quote that is right, with the index's own volatility and no floor, prices a strike at the share of paths that
    # end above it.
    day = market(n=24 * 12000, seed=5)
    rl = rules()
    cum = Q.cumulative_squares(rl.profile, day.hod)
    for kind, hours in (("hourly", 1), ("daily", 24)):
        lb = np.arange(200, day.n - 200, hours)
        eb = lb + hours
        sd = VOL / 100.0 * np.sqrt(hours / 8760.0)
        moved = day.level[eb] - day.level[lb]
        for z in (-1.0, -0.5, 0.0, 0.5, 1.0, 1.5):
            strike = np.full(len(lb), np.exp(z * sd))
            pr, *_ = H.yes_mid(day, rl, cum, kind, lb.astype(float), eb, np.zeros(len(lb)), strike)
            assert float(pr.mean()) == pytest.approx(float(np.mean(moved >= z * sd)), abs=0.012), (kind, z)


def test_a_miscalibrated_quote_is_priced_off_the_outcome_by_that_test():
    day = market(n=24 * 12000, seed=5)
    # The quote uses half of the volatility that the index has.
    rl = rules(ratio=0.5)
    cum = Q.cumulative_squares(rl.profile, day.hod)
    lb = np.arange(200, day.n - 200)
    sd = VOL / 100.0 * np.sqrt(1 / 8760.0)
    pr, *_ = H.yes_mid(day, rl, cum, "hourly", lb.astype(float), lb + 1, np.zeros(len(lb)), np.full(len(lb), np.exp(sd)))
    assert abs(float(pr.mean()) - float(np.mean(day.level[lb + 1] - day.level[lb] >= sd))) > 0.05


def test_one_sided_flow_at_fair_prices_leaves_the_house_no_edge_and_a_spread_with_one():
    day = market(n=24 * 8000, vol=VOL, seed=7)
    # Almost all clients buy yes, and then almost all buy no. A quote that is wrong on one side would show in one of
    # these.
    for tilt in (0.97, 0.03):
        _, res = results(day, rules(), tilt=tilt, paths=8000)
        for kind, r in res.items():
            # The weeklies share outcomes across windows, so the limit is wide.
            assert abs(r["pnl"].sum() / r["gross"].sum()) < 0.025, (tilt, kind)
    _, wide = results(day, rules(spread=0.04), tilt=0.5)
    for r in wide.values():
        # Half of the spread is paid on each contract.
        assert 0.85 * 0.02 * r["gross"].sum() < r["spread_income"].sum() <= 0.02 * r["gross"].sum() + 1e-9


def test_the_worst_case_by_outcome_bounds_the_loss_of_a_series_that_settles_in_the_window():
    day = market()
    _, res = results(day, rules(spread=0.02), tilt=0.5)
    r = res["hourly"]
    # An hourly series lives and settles inside the window.
    assert np.all(np.maximum(-r["pnl"], 0.0) <= r["worst_expiry"] + 1e-9)


def test_scaling_to_caps_sets_the_binding_measure_to_its_cap():
    day = market()
    _, res = results(day, rules(), paths=500)
    r = res["daily"]
    lam, expiry = H.scale_to_caps(r, 0.01, 0.03)
    traded = r["exists"] & (r["gross"] > 0)
    assert np.all(lam[traded] > 0) and np.all(np.isfinite(lam))
    assert (lam * r["worst_strike"]).max() <= 0.01 + 1e-12 and (lam * r["worst_expiry"]).max() <= 0.03 + 1e-12
    live = r["exists"] & (r["worst_strike"] > 0) & (r["worst_expiry"] > 0)
    bind = np.isclose(lam * r["worst_strike"], 0.01) | np.isclose(lam * r["worst_expiry"], 0.03)
    assert bind[live].all()


def test_series_that_settle_at_the_same_hour_settle_on_the_same_price():
    day = market(seed=3)
    rl = rules(window=(5 / 60, 30 / 60, 30 / 60))
    # The window that starts at 20 holds the Friday at 08:00, which is hour 32. The windows that start at 40 and 60 do
    # not.
    u = np.array([20, 40, 60])
    eps = np.random.default_rng(0).standard_normal((3, H.SETTLE_NOISE_SLOTS))
    lbd, ebd, _ = H.series_table(day, u, "daily")
    lbw, ebw, _ = H.series_table(day, u, "weekly")
    same = ebd[:, 0] == ebw[:, 0]
    assert same[0] and not same[1]
    sd = H.settlement(day, rl, "daily", lbd, ebd, u, eps)[:, 0] * np.exp(day.level[lbd[:, 0]])
    sw = H.settlement(day, rl, "weekly", lbw, ebw, u, eps)[:, 0] * np.exp(day.level[lbw[:, 0]])
    assert sd[0] == pytest.approx(sw[0])


def test_a_bet_at_a_spread_past_the_limit_is_refused():
    day = market(vol=VOL, seed=9)
    rl = rules(spread=0.02)
    _, open_ = results(day, rl, paths=500)
    # The limit is under the base spread, so every bet is rejected.
    rl.max_spread = 0.015
    _, shut = results(day, rl, paths=500)
    assert all(r["gross"].sum() > 0 for r in open_.values())
    assert all(r["gross"].sum() == 0 and np.all(r["pnl"] == 0) for r in shut.values())
    # This is over the base spread but under the lag term near the strike, so only those bets are rejected.
    rl.max_spread = 0.06
    rl.lag_bps = 5.0
    _, some = results(day, rl, paths=500)
    _, all_ = results(day, H.Rules(**{**rl.__dict__, "max_spread": 1.0}), paths=500)
    assert 0 < some["hourly"]["gross"].sum() < all_["hourly"]["gross"].sum()


def test_a_bet_taken_before_the_window_is_marked_at_its_start():
    day = market(n=24 * 8000, vol=VOL, seed=11)
    _, res = results(day, rules(), tilt=0.97, paths=8000)
    r = res["weekly"]
    # The weekly that is open at the window's start was traded for days before it. The window counts only its own day
    # of those bets.
    assert r["gross"][:, 0].sum() > 0
    # A fair quote leaves the mark a martingale.
    assert abs(r["pnl"].sum() / r["gross"].sum()) < 0.025
    assert r["pnl"][:, 0].std() > 0


def test_weekly_bets_taken_before_the_window_are_marked_at_its_start_and_later_ones_are_not(monkeypatch):
    seen = []
    real = H.window_pnl
    booked = []

    def record(size, before, paid, value0, value1):
        out = real(size, before, paid, value0, value1)
        seen.append((np.asarray(before).copy(), np.asarray(paid), np.asarray(value0), np.asarray(value1)))
        # A bet books its mark at the start of the window if it was taken before it, or else its premium, less its
        # value at the end.
        booked.append((out, size * (np.where(before, value0, paid) - value1)))
        return out

    monkeypatch.setattr(H, "window_pnl", record)
    day = market(n=24 * 800, vol=VOL, seed=11)
    paths = 300
    u = np.random.default_rng(1).choice(day.starts(), paths)
    H.run_kind(day, u, "weekly", rules(), H.Mix(longshot=0.0), np.random.default_rng(2), np.full(paths, 0.5),
               np.random.default_rng(3).standard_normal((paths, H.SETTLE_NOISE_SLOTS)))
    before, paid, value0, value1 = (np.concatenate([x[i].ravel() for x in seen]) for i in range(4))
    assert before.any() and not before.all()
    assert np.all((value0 >= 0) & (value0 <= 1))
    # The mark at the window's start differs from the price paid.
    assert np.mean(value0[before] != paid[before]) > 0.9
    # It also differs from the value at the window's end.
    assert np.mean(value0[before] != value1[before]) > 0.9
    assert all(np.array_equal(a, b) for a, b in booked)


def test_the_worst_moment_and_per_strike_measures_on_three_fills():
    cell = np.zeros(3, int)
    # There are three fills. The first is yes 10 at 0.5 on rung 0. The second is no 10 at 0.5 on rung 0, which offsets
    # it. The third is yes 4 at 0.25 on rung 1.
    worst_e, worst_s = H.prefix_exposure(cell, np.array([0.0, 1.0, 2.0]), np.array([0, 0, 1]), np.array([True, False, True]),
                                         np.array([10.0, 10.0, 4.0]), np.array([0.5, 0.5, 0.25]), 1, 2)
    # After the first fill the worst loss is `10 * (1 - 0.5)`. The later fills never exceed it.
    assert worst_e[0] == pytest.approx(5.0)
    # At the first fill, the larger side of rung 0 less its premium is 10 - 5.
    assert worst_s[0] == pytest.approx(5.0)


def test_the_array_steps_match_the_scalar_rules():
    from opts import binary as B
    from opts import stage_ladder as L
    x = np.exp(np.random.default_rng(3).uniform(np.log(0.7), np.log(40_000.0), 400))
    assert H.round_steps(x).tolist() == [B.round_step(v) for v in x]
    d = np.array([B.round_step(v) for v in x[:200]])
    assert H.weekly_steps(x[200:], d).tolist() == [L.weekly_step(w, s) for w, s in zip(x[200:], d)]


def grid_rules(shift=0.5):
    rl = rules()
    rl.alpha = {k: 0.5 for k in H.KINDS}
    rl.grid = H.Grid(spot_usd=100_000.0, phase_usd=0.0, weekly_shift=shift)
    return rl


def listed(day, rl, kind, u, phase=None):
    lb, eb, _ = H.series_table(day, u, kind)
    cum = Q.cumulative_squares(rl.profile, day.hod)
    sig = H.level_at(day, rl, cum, lb.astype(float), eb) / 100.0 * np.sqrt(H.LIFE_H[kind] / 8760.0)
    phase = np.full(len(u), 0.5) if phase is None else phase
    strikes = H.grid_strikes(day, rl, cum, kind, u, phase, lb, 5, sig)
    price = (rl.grid.spot_usd + (phase[:, None] - 0.5) * rl.grid.phase_usd) * np.exp(day.level[lb] - day.level[u][:, None])
    # The strikes are in dollars.
    return strikes * price[..., None]


def test_the_strikes_are_on_the_grids_of_the_proposal():
    day = market(vol=60.0)
    u = day.starts(192)[:300]
    rl = grid_rules()
    daily, weekly = listed(day, rl, "daily", u), listed(day, rl, "weekly", u)
    step_d, step_w = np.diff(daily, axis=-1)[..., :1], np.diff(weekly, axis=-1)[..., :1]
    # The rungs are evenly spaced.
    assert np.allclose(np.diff(daily, axis=-1), step_d) and np.allclose(np.diff(weekly, axis=-1), step_w)
    # The daily strikes are multiples of the step.
    assert np.allclose(daily / step_d, np.round(daily / step_d))
    # The step is a round number.
    assert set(np.unique(np.round(step_d)).tolist()) <= {b * 10.0 ** e for b in (1, 2, 2.5, 5) for e in range(0, 5)}
    # The days of a week use the daily step that the weekly was listed with. Where a weekly and a daily belong to one
    # week, the weekly step is a whole number of daily steps. The weekly strikes sit half a daily rung above a
    # multiple of the weekly step.
    cum = Q.cumulative_squares(rl.profile, day.hod)
    lb_d, lb_w = H.series_table(day, u, "daily")[0], H.series_table(day, u, "weekly")[0]
    same_week = (lb_d - (((day.dow[lb_d] - 4) % 7) * 24 + day.hod[lb_d] - 8) % 168) == lb_w
    assert same_week.any()
    ratio = (step_w / step_d)[same_week]
    assert np.allclose(ratio, np.round(ratio)) and (np.round(ratio) >= 1).all()
    off = (weekly[..., :1] / step_w - 0.5 * step_d / step_w)[same_week]
    assert np.allclose(off, np.round(off))
    del cum


def test_changing_the_weekly_offset_changes_the_weekly_strikes_and_no_daily_ones():
    day = market(vol=60.0)
    u = day.starts(192)[:200]
    a, b = grid_rules(0.5), grid_rules(0.0)
    assert np.allclose(listed(day, a, "daily", u), listed(day, b, "daily", u))
    wa, wb = listed(day, a, "weekly", u), listed(day, b, "weekly", u)
    assert not np.allclose(wa, wb)
    # The steps are the same, and the lattice has moved.
    assert np.allclose(np.diff(wa, axis=-1), np.diff(wb, axis=-1))
    # It moved by half a daily rung, so no weekly strike keeps its place.
    assert np.all(np.abs(wa - wb) > 0)


def test_the_strikes_the_house_prices_and_settles_on_follow_the_weekly_offset(monkeypatch):
    day = market(vol=60.0)
    u = day.starts(192)[:300]

    def strikes_priced(shift, kind):
        seen = []
        real = H.yes_mid
        monkeypatch.setattr(H, "yes_mid", lambda *a: seen.append(np.array(a[-1])) or real(*a))
        rng = np.random.default_rng(9)
        eps = rng.standard_normal((len(u), H.SETTLE_NOISE_SLOTS))
        H.run_kind(day, u, kind, grid_rules(shift), H.Mix(longshot=0.0), rng, np.full(len(u), 0.5), eps)
        monkeypatch.setattr(H, "yes_mid", real)
        return np.concatenate(seen)

    assert not np.allclose(strikes_priced(0.5, "weekly"), strikes_priced(0.0, "weekly"))
    assert np.allclose(strikes_priced(0.5, "daily"), strikes_priced(0.0, "daily"))
