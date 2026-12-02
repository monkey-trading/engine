import numpy as np

from opts import binhouse as H


def market(n=24 * 400, vol=50.0, seed=0, start_hour=0):
    rng = np.random.default_rng(seed)
    hours = (start_hour * 3_600_000) + 3_600_000 * np.arange(n)
    ret = rng.standard_normal(n) * vol / 100.0 * np.sqrt(1 / 8760.0)
    return H.Day(hours, ret, np.full(n + 1, vol))


def rules(spread=0.0, lag=0.0, window=(0.0, 0.0, 0.0), cutoff=0.1):
    flo = {"up": [(1.0, 0.0), (5.0, 0.0)], "down": [(1.0, 0.0), (5.0, 0.0)]}
    return H.Rules(window_h=dict(zip(H.KINDS, window)), cutoff_h={k: cutoff for k in H.KINDS},
                   base_spread={k: spread for k in H.KINDS}, lag_bps=lag, floors={k: flo for k in H.KINDS},
                   ratio={k: 1.0 for k in H.KINDS}, shape={k: (0.0, 0.0) for k in H.KINDS})


def results(day, rl, mix=None, paths=3000, seed=1):
    u = day.starts()
    u = np.random.default_rng(seed).choice(u, paths)
    rng = np.random.default_rng(seed + 1)
    tilt = np.full(paths, 0.5)
    return u, {k: H.run_kind(day, u, k, rl, mix or H.Mix(longshot=0.0), rng, tilt) for k in H.KINDS}


def test_series_exist_as_the_day_has_them():
    day = market(start_hour=0)
    u = np.array([200, 201, 202])  # hours 8, 9, 10 of a day
    _, _, ex = H.series_table(day, u, "hourly")
    assert ex.all() and ex.shape == (3, 24)
    lb, eb, ex = H.series_table(day, u, "daily")
    assert ex.all()
    assert all(day.hod[e] == 8 for e in eb[:, 0]) and list((eb - lb)[:, 0]) == [24, 24, 24]
    # 2000-01-01 style: hour 0 is a Thursday here (epoch day 0), so Friday 08:00 is boundary 32
    _, eb, ex = H.series_table(day, np.array([24 * 7 + 20, 24 * 7 + 0]), "weekly")
    assert list(ex[:, 0]) == [True, False] or ex.sum() <= 1


def test_fair_prices_leave_the_house_with_no_edge_and_a_spread_with_one():
    day = market(vol=50.0)
    u, res = results(day, rules(spread=0.0))
    mean = np.mean([r["pnl"].sum(axis=1).mean() for r in res.values()])
    gross = np.mean([r["gross"].sum(axis=1).mean() for r in res.values()])
    assert abs(mean) < 0.03 * gross  # fair price, fair flow: the mean profit is noise next to the volume traded
    _, wide = results(day, rules(spread=0.04))
    inc = np.mean([r["spread_income"].sum(axis=1).mean() for r in wide.values()])
    g2 = np.mean([r["gross"].sum(axis=1).mean() for r in wide.values()])
    assert 0.85 * 0.02 * g2 < inc <= 0.02 * g2 + 1e-9  # half the spread a contract traded, less where a price hits its ceiling


def test_the_worst_case_by_outcome_bounds_the_realised_loss():
    day = market()
    u, res = results(day, rules(spread=0.02))
    for r in res.values():
        loss = np.maximum(-r["pnl"], 0.0)
        assert np.all(loss <= r["worst_expiry"] + 1e-9)


def test_scaling_to_caps_sets_the_binding_measure_to_its_cap():
    day = market()
    u, res = results(day, rules(), paths=500)
    r = res["daily"]
    lam, expiry = H.scale_to_caps(r, 0.01, 0.03)
    assert np.all(lam[r["exists"]] > 0) and (lam[r["exists"]] <= np.inf).all()
    got_s = (lam * r["worst_strike"]).max()
    got_e = (lam * r["worst_expiry"]).max()
    assert got_s <= 0.01 + 1e-12 and got_e <= 0.03 + 1e-12
    live = r["exists"] & (r["worst_strike"] > 0) & (r["worst_expiry"] > 0)
    bind = np.isclose(lam * r["worst_strike"], 0.01) | np.isclose(lam * r["worst_expiry"], 0.03)
    assert bind[live].all()


def test_averaging_window_does_not_change_the_fair_price_of_its_own_settlement():
    day = market(vol=60.0)
    _, res = results(day, rules(window=(0.25, 0.25, 0.25)), paths=3000)
    mean = np.mean([r["pnl"].sum(axis=1).mean() for r in res.values()])
    gross = np.mean([r["gross"].sum(axis=1).mean() for r in res.values()])
    assert abs(mean) < 0.03 * gross


def test_a_bet_at_a_spread_past_the_limit_is_refused():
    day = market(vol=50.0, seed=9)
    rl = rules(spread=0.02)
    _, open_ = results(day, rl, paths=500)
    rl.max_spread = 0.015  # under the base spread: every bet is refused
    _, shut = results(day, rl, paths=500)
    assert all(r["gross"].sum() > 0 for r in open_.values())
    assert all(r["gross"].sum() == 0 and np.all(r["pnl"] == 0) for r in shut.values())
    rl.max_spread = 0.05  # over the base but under the lag term near the strike: only those bets are refused
    rl.lag_bps = 5.0
    _, some = results(day, rl, paths=500)
    assert 0 < some["hourly"]["gross"].sum() < results(day, H.Rules(**{**rl.__dict__, "max_spread": 1.0}), paths=500)[1]["hourly"]["gross"].sum()
