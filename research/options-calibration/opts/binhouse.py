"""The house's book of binary bets against client flow, over a day, and the payout caps that bound its loss.

A path is one UTC day of the index's history, drawn at random from the hourly series (hours and the volatility index
read as `io.hour_series` does). Series settling inside the day are the 24 hourly ones, the daily one at 08:00 and, on a
Friday, the weekly one. Each has a ladder of strikes round the index at its listing, spaced `alpha` standard
deviations of its life, and clients trade it from listing to its cut-off:

- trades arrive at random times in the open life, each at a rung drawn with weights falling with its distance, with a
  log-normal size, buying the yes or the no side with a probability that follows a path-wide tilt toward yes and a
  preference for the cheaper side (the favourite-longshot habit);
- each trade pays the house's price at its time (the smile, the tail floor, the spread rule) and the series settles on
  the average of the index over its window;
- the book is scaled series by series to the largest size the per-strike and per-expiry caps allow, since the
  question is what clients could build, and the day's profit is the sum over the series that settle in it.

Positions are held to settlement with no hedging and no sell-backs, which cannot raise the worst case a cap bounds.
"""

from dataclasses import dataclass, field

import numpy as np

from opts import binary as B

KINDS = ("hourly", "daily", "weekly")
LIFE_H = {"hourly": 1.0, "daily": 24.0, "weekly": 168.0}
DAY_H = 24


@dataclass
class Rules:
    """What the proposal fixes, per kind of expiry."""
    alpha: dict = field(default_factory=lambda: {"hourly": 0.5, "daily": 0.5, "weekly": 0.5})  # rung spacing, standard deviations
    half_rungs: dict = field(default_factory=lambda: {"hourly": 4, "daily": 4, "weekly": 4})
    window_h: dict = field(default_factory=lambda: {"hourly": 10 / 60, "daily": 30 / 60, "weekly": 30 / 60})
    cutoff_h: dict = field(default_factory=lambda: {"hourly": 30 / 60, "daily": 30 / 60, "weekly": 30 / 60})
    base_spread: dict = field(default_factory=lambda: {"hourly": 0.02, "daily": 0.02, "weekly": 0.02})
    lag_bps: float = 1.68
    max_spread: float = 1.0  # a bet whose spread would be wider is refused
    floors: dict = field(default_factory=dict)  # horizon of the remaining life -> [(k, floor)], starting at (0, 0.5)
    ratio: dict = field(default_factory=dict)  # kind -> quoted ATM over the volatility index
    shape: dict = field(default_factory=dict)  # kind -> (skew, curvature)
    profile: tuple = tuple([1.0] * 24)  # hourly move by UTC hour relative to the all-hours move


@dataclass
class Mix:
    trades: dict = field(default_factory=lambda: {"hourly": 12.0, "daily": 40.0, "weekly": 40.0})  # mean trades a series
    size_sigma: float = 1.0
    tilt: tuple = (5.0, 5.0)  # Beta of a path's lean toward yes
    longshot: float = 0.4  # the lean toward the cheaper side
    near_weight: float = 1.0  # rung weights fall as exp(-|z| / near_weight)


class Day:
    """The market a path sees: log price at each hour boundary, the volatility index and the UTC hour of each."""

    def __init__(self, hours_ms, ret, dvol):
        self.level = np.concatenate([[0.0], np.cumsum(np.nan_to_num(ret))])  # log price at boundary j (start of hour j)
        self.ret = np.asarray(ret, float)
        self.dvol = np.asarray(dvol, float)
        self.hod = ((np.asarray(hours_ms) // 3_600_000) % 24).astype(int)
        self.dow = ((np.asarray(hours_ms) // 86_400_000 + 3) % 7).astype(int)  # Monday 0
        self.bad = np.concatenate([[0], np.cumsum(~np.isfinite(ret))])

    def starts(self, lookback=168):
        """Hour indices from which a day, and a week of history before it, has every return and index value."""
        n = len(self.ret)
        ok = []
        fin = np.isfinite(self.dvol)
        for u in range(lookback, n - DAY_H):
            if self.bad[u + DAY_H] - self.bad[u - lookback] == 0 and fin[u - lookback:u + DAY_H].all():
                ok.append(u)
        return np.array(ok, int)


def series_table(day, u, kind):
    """Listing and expiry boundaries of each path's series of a kind: (list, expiry, exists), shape (P, K)."""
    p = len(u)
    if kind == "hourly":
        k = np.arange(DAY_H)[None, :]
        lb = u[:, None] + k
        return lb, lb + 1, np.ones((p, DAY_H), bool)
    eb = u[:, None] + 1 + np.arange(DAY_H)[None, :]
    hit = day.hod[np.minimum(eb, len(day.hod) - 1)] == 8
    if kind == "weekly":
        hit &= day.dow[np.minimum(eb, len(day.dow) - 1)] == 4
    first = hit.argmax(axis=1)
    ok = hit.any(axis=1)
    e = u + 1 + first
    return (e - int(LIFE_H[kind]))[:, None], e[:, None], ok[:, None]


def run_kind(day, u, kind, rules: Rules, mix: Mix, rng, tilt, fixed=None):
    """Unit-scale trades of one kind over every path: per (path, series) the profit, the worst loss by outcome and by
    strike, and the contracts traded; arrays of shape (P, K)."""
    lb, eb, exists = series_table(day, u, kind)
    p, k = lb.shape
    life = LIFE_H[kind]
    alpha, n = rules.alpha[kind], rules.half_rungs[kind]
    r_count = 2 * n + 1
    w_h, c_h = rules.window_h[kind], rules.cutoff_h[kind]
    skew, curv = rules.shape[kind]
    rho = rules.ratio[kind]
    d_list = day.dvol[lb]
    prof = np.array(rules.profile)[day.hod[np.minimum(lb, len(day.hod) - 1)]] if kind == "hourly" else 1.0
    atm = d_list * rho * prof
    sig_list = atm / 100.0 * np.sqrt(life / 8760.0)
    j = np.arange(-n, n + 1)
    strike = np.exp(j[None, None, :] * alpha * sig_list[:, :, None])  # relative to the index at listing
    z_rung = j * alpha
    weight = np.exp(-np.abs(z_rung) / mix.near_weight)
    weight = weight / weight.sum()
    mu = mix.trades[kind] * exists
    cnt = rng.poisson(mu)
    tot = int(cnt.sum())
    flat = np.nonzero(cnt.ravel())[0]
    path_of = np.repeat(flat // k, cnt.ravel()[flat])
    ser_of = np.repeat(flat % k, cnt.ravel()[flat])
    rung = rng.choice(r_count, tot, p=weight)
    f = rng.uniform(0.0, 1.0 - c_h / life, tot)
    t_list = lb[path_of, ser_of]
    t_e = t_list + f * life
    b = np.floor(t_e).astype(int)
    frac = t_e - b
    nxt = np.minimum(b + 1, len(day.level) - 1)
    lvl = day.level[b] + frac * (day.level[nxt] - day.level[b]) - day.level[t_list]
    d_e = day.dvol[np.minimum(b, len(day.dvol) - 1)]
    prof_e = np.array(rules.profile)[day.hod[np.minimum(b, len(day.hod) - 1)]] if kind == "hourly" else 1.0
    atm_e = d_e * rho * prof_e
    if kind == "hourly":  # inside an hour the index wanders off the straight line between the hours' prices
        lvl = lvl + rng.standard_normal(tot) * (atm_e / 100.0 * np.sqrt(1 / 8760.0)) * np.sqrt(frac * (1 - frac))
    spot = np.exp(lvl)
    kstrike = strike[path_of, ser_of, rung]
    tau_y = (1.0 - f) * life / 8760.0
    wy = w_h / 8760.0
    pr = B.price(spot, kstrike, atm_e, skew, curv, tau_y, wy)
    z = B.distance_sd(spot, kstrike, atm_e, tau_y, wy)
    pr = B.floored_by_life(pr, z, tau_y * 8760.0, rules.floors)
    delta = B.delta_per_bp(spot, kstrike, atm_e, skew, curv, tau_y, wy)
    spread = np.maximum(rules.base_spread[kind], B.lag_spread(delta, rules.lag_bps))
    p_yes = np.clip(tilt[path_of] + mix.longshot * (0.5 - pr), 0.02, 0.98)
    yes = rng.random(tot) < p_yes
    size = rng.lognormal(0.0, mix.size_sigma, tot) * (spread <= rules.max_spread)  # a bet at a spread past the limit is refused
    paid = np.where(yes, pr, 1.0 - pr) + spread / 2.0
    paid = np.minimum(paid, 0.999)
    # settlement: the last print at the expiry boundary, moved to the average of its window
    last = day.level[eb[:, :]] - day.level[lb]
    r_last = day.ret[np.minimum(eb - 1, len(day.ret) - 1)]
    sig_hr = day.dvol[np.minimum(eb - 1, len(day.dvol) - 1)] * rho / 100.0 * np.sqrt(1 / 8760.0)
    sd = sig_hr * np.sqrt(np.maximum(w_h / 3.0 - w_h * w_h / 4.0, 0.0))
    s_settle = np.exp(last - r_last * w_h / 2.0 + rng.standard_normal(last.shape) * sd)
    # the rungs below the settlement: S >= K_i for i < j_star
    j_star = (strike <= s_settle[:, :, None]).sum(axis=2)
    # unit-scale book aggregates by (path, series, rung)
    cell = (path_of * k + ser_of) * r_count + rung
    size_y, size_n = np.where(yes, size, 0.0), np.where(yes, 0.0, size)
    shape3 = (p, k, r_count)
    y_q = np.bincount(cell, size_y, p * k * r_count).reshape(shape3)
    n_q = np.bincount(cell, size_n, p * k * r_count).reshape(shape3)
    prem = np.bincount(cell, size * paid, p * k * r_count).reshape(shape3)
    gross = (y_q + n_q).sum(axis=2)
    cum_y = np.concatenate([np.zeros((p, k, 1)), np.cumsum(y_q, axis=2)], axis=2)  # yes paid out if the settle is above i < j
    suf_n = np.concatenate([np.cumsum(n_q[:, :, ::-1], axis=2)[:, :, ::-1], np.zeros((p, k, 1))], axis=2)
    prem_tot = prem.sum(axis=2)[:, :, None]
    pnl_by_outcome = prem_tot - cum_y - suf_n  # the house's profit if the settle falls above rungs 0..j-1
    worst_expiry = np.maximum(-pnl_by_outcome.min(axis=2), 0.0)
    worst_strike = np.maximum(np.maximum(y_q, n_q) - prem, 0.0).max(axis=2)
    pnl = np.take_along_axis(pnl_by_outcome, j_star[:, :, None], axis=2)[:, :, 0]
    income = size * (paid - np.where(yes, pr, 1.0 - pr))
    spread_income = np.bincount(path_of * k + ser_of, income, p * k).reshape(p, k)
    m = exists.astype(float)
    return {"pnl": pnl * m, "worst_expiry": worst_expiry * m, "worst_strike": worst_strike * m, "gross": gross * m,
            "spread_income": spread_income * m, "exists": exists}


def scale_to_caps(res, cap_strike, cap_expiry):
    """Each series scaled to the first cap it meets; returns the factor, shape (P, K), and whether the expiry's cap bound.

    A book that cannot lose under a measure is not bound by it (its worst case is zero or a profit), and one that
    cannot lose under either is sized so that all its contracts on one strike would meet the strike cap.
    """
    with np.errstate(divide="ignore", invalid="ignore"):
        a = np.where(res["worst_strike"] > 0, cap_strike / res["worst_strike"], np.inf)
        b = np.where(res["worst_expiry"] > 0, cap_expiry / res["worst_expiry"], np.inf)
    lam = np.minimum(a, b)
    with np.errstate(divide="ignore", invalid="ignore"):
        lam = np.where(np.isinf(lam), np.where(res["gross"] > 0, cap_strike / res["gross"], 0.0), lam)
    return np.where(res["exists"], lam, 0.0), (b < a)


def day_totals(results, caps):
    """Sum the day's scaled profit over series per kind; `caps` is {kind: (cap_strike, cap_expiry)} in unit NAV."""
    out = {}
    for kind, res in results.items():
        lam, _ = scale_to_caps(res, *caps[kind])
        out[kind] = {"pnl": (lam * res["pnl"]).sum(axis=1), "gross": (lam * res["gross"]).sum(axis=1),
                     "spread_income": (lam * res["spread_income"]).sum(axis=1)}
    return out
