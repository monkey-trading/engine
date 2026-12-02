"""The house's book of binary bets against client flow, over a day, and the payout caps that bound its loss.

A path is one 24-hour window of the index's history, drawn at random from the hourly series (hours and the volatility
index read as `io.hour_series` does). The house's loss is the change of its net worth over the window: each bet it has sold is
worth to it what it was paid less what the bet is worth now, which is its payout once it has settled and its mid price while
it is open. Series that matter to the window are the 24 hourly ones, the daily one that settles in it and the next, and the
weekly one open at its start and, if it settles in the window, the next. Each has a ladder of strikes round the index at its
listing, spaced `alpha` standard deviations of its life, and clients trade it from listing to its cut-off, or to the window's
end if that comes first:

- trades arrive at random times in the open life, each at a rung drawn with weights falling with its distance, with a
  log-normal size, buying the yes or the no side with a probability that follows a path-wide tilt toward yes and a
  preference for the cheaper side (the favourite-longshot habit);
- each trade pays the house's price at its time (the core, the tail floor, the spread rule) and a series that settles in the
  window settles on the average of the index over its window, drawn from one noise shared by every kind of series that settles
  at the same hour;
- the book is scaled series by series to the largest size the per-strike and per-expiry caps allow, since the question is what
  clients could build.

Bets are held to the window's end, with no hedging and no sell-backs: a sell-back is a trade at the mid less half the spread
that closes a position the house marks anyway.
"""

from dataclasses import dataclass, field

import numpy as np

from opts import binary as B
from opts import quote

KINDS = ("hourly", "daily", "weekly")
LIFE_H = {"hourly": 1.0, "daily": 24.0, "weekly": 168.0}
DAY_H = 24
SETTLE_NOISE_SLOTS = DAY_H + 1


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
    floors: dict = field(default_factory=dict)  # horizon of the remaining life -> {"up": [(k, floor)], "down": [...]}
    ratio: dict = field(default_factory=dict)  # kind -> the quoted level over the volatility index
    shape: dict = field(default_factory=dict)  # kind -> (skew, curvature)
    profile: tuple = tuple([1.0] * 24)  # the factor of each UTC hour, root mean square 1


@dataclass
class Mix:
    trades: dict = field(default_factory=lambda: {"hourly": 12.0, "daily": 40.0, "weekly": 40.0})  # mean trades a series life
    size_sigma: float = 1.0
    tilt: tuple = (5.0, 5.0)  # Beta of a path's lean toward yes
    longshot: float = 0.4  # the lean toward the cheaper side
    near_weight: float = 1.0  # rung weights fall as exp(-|z| / near_weight)


class Day:
    """The market a path sees: log price at each hour boundary, the volatility index and the UTC hour and weekday of each."""

    def __init__(self, hours_ms, ret, dvol, tail=400):
        n = len(ret)
        self.n = n
        self.level = np.concatenate([[0.0], np.cumsum(np.nan_to_num(ret))])  # log price at boundary j (start of hour j)
        self.ret = np.asarray(ret, float)
        self.dvol = np.asarray(dvol, float)
        first = int(hours_ms[0]) // 3_600_000
        hour = first + np.arange(n + tail)  # the calendar goes on past the data, for a series that ends after it
        self.hod = (hour % 24).astype(int)
        self.dow = ((hour // 24 + 3) % 7).astype(int)  # Monday 0
        self.bad = np.concatenate([[0], np.cumsum(~np.isfinite(ret))])

    def starts(self, lookback=168):
        """Hour indices from which a day, and a week of history before it, has every return and index value."""
        fin = np.isfinite(self.dvol)
        return np.array([u for u in range(lookback, self.n - DAY_H)
                         if self.bad[u + DAY_H] - self.bad[u - lookback] == 0 and fin[u - lookback:u + DAY_H + 1].all()], int)


def series_table(day, u, kind):
    """Listing and expiry boundaries of the series of a kind that matter to the window from `u` to `u + 24`, shape (P, K)."""
    p = len(u)
    if kind == "hourly":
        lb = u[:, None] + np.arange(DAY_H)[None, :]
        return lb, lb + 1, np.ones((p, DAY_H), bool)
    life = int(LIFE_H[kind])
    j = u[:, None] + 1 + np.arange(life)[None, :]
    hit = day.hod[j] == 8
    if kind == "weekly":
        hit &= day.dow[j] == 4
    ea = u + 1 + hit.argmax(axis=1)  # the first expiry after the window starts
    exists = np.ones((p, 2), bool)
    if kind == "weekly":
        exists[:, 1] = ea <= u + DAY_H  # the next weekly is listed only when this one settles in the window
    return np.stack([ea - life, ea], axis=1), np.stack([ea, ea + life], axis=1), exists


def spot_at(day, lb, t, rng=None, bridge_sd=None):
    """Log price at fractional hour `t` relative to the price at `lb`: straight between the hours' prices, and a Brownian bridge
    of standard deviation `bridge_sd` over the hour inside the hour, so that the index at a time inside an hour has the variance of
    a move to it and the quote at that time prices what the rest of the hour will do."""
    b = np.minimum(np.floor(t).astype(int), day.n)
    fr = t - np.floor(t)
    nxt = np.minimum(b + 1, day.n)
    lvl = day.level[b] + fr * (day.level[nxt] - day.level[b]) - day.level[np.minimum(lb, day.n)]
    if bridge_sd is not None:
        lvl = lvl + rng.standard_normal(lvl.shape) * bridge_sd * np.sqrt(fr * (1.0 - fr))
    return lvl


def hour_sd(day, rules, t):
    """The standard deviation of the log index over the hour that holds `t`, on the hourly quote: what the path inside an hour
    wanders by."""
    b = np.minimum(np.floor(t).astype(int), day.n)
    return day.dvol[b] * rules.ratio["hourly"] * np.asarray(rules.profile)[day.hod[b]] / 100.0 * np.sqrt(1.0 / 8760.0)


def level_at(day, rules, cum, kind, t, eb):
    """The quoted level at fractional hour `t` of a series that ends at boundary `eb`: the index at the hour, times the kind's
    ratio and the factor of the hours it has left."""
    return day.dvol[np.minimum(np.floor(t).astype(int), day.n)] * rules.ratio[kind] * quote.remaining_factor(cum, t, eb)


def yes_mid(day, rules, cum, kind, t, eb, lvl, strike):
    """The yes price at `t` of a bet on `strike` (relative to the index at listing), without a spread: the core, then its floor."""
    atm = level_at(day, rules, cum, kind, t, eb)
    tau_h = eb - t
    tau_y = tau_h / 8760.0
    wy = rules.window_h[kind] / 8760.0
    skew, curv = rules.shape[kind]
    spot = np.exp(lvl)
    pr = B.price(spot, strike, atm, skew, curv, tau_y, wy, median=True)
    z = B.distance_sd(spot, strike, atm, tau_y, wy)
    return B.floored_by_life(pr, z, tau_h, rules.floors), spot, atm, tau_y, wy


def settlement(day, rules, kind, lb, eb, u, eps):
    """The settlement price relative to the index at listing, of every series that has settled by the window's end: the last
    print moved to the average of the kind's window by the bridge's mean and the noise `eps` shared by every series that ends
    at that hour."""
    n = day.n
    w_h = rules.window_h[kind]
    e1 = np.minimum(eb - 1, n - 1)
    last = day.level[np.minimum(eb, n)] - day.level[np.minimum(lb, n)]
    r_last = day.ret[e1]
    sig_hr = day.dvol[e1] * rules.ratio["hourly"] * np.asarray(rules.profile)[day.hod[e1]] / 100.0 * np.sqrt(1.0 / 8760.0)
    sd = sig_hr * np.sqrt(np.maximum(w_h / 3.0 - w_h * w_h / 4.0, 0.0))
    noise = np.take_along_axis(eps, np.clip(eb - u[:, None], 0, DAY_H), axis=1)
    return np.exp(last - r_last * w_h / 2.0 + noise * sd)


def run_kind(day, u, kind, rules: Rules, mix: Mix, rng, tilt, eps):
    """Unit-scale trades of one kind over every path: per (path, series) the window's change of the house's net worth, the worst
    loss by outcome and by strike, the contracts traded in the window and the spread paid on them; arrays of shape (P, K)."""
    lb, eb, exists = series_table(day, u, kind)
    p, k = lb.shape
    life = LIFE_H[kind]
    alpha, n = rules.alpha[kind], rules.half_rungs[kind]
    r_count = 2 * n + 1
    c_h = rules.cutoff_h[kind]
    cum = quote.cumulative_squares(rules.profile, day.hod)
    t0 = u[:, None].astype(float)
    t1 = t0 + DAY_H
    end_open = (eb - c_h).astype(float)  # a bet is taken until here, or to the window's end if that is first
    stop = np.minimum(t1, end_open)
    span = np.maximum(stop - lb, 0.0)
    cnt = rng.poisson(mix.trades[kind] * exists * span / (end_open - lb))
    tot = int(cnt.sum())
    flat = np.nonzero(cnt.ravel())[0]
    path_of = np.repeat(flat // k, cnt.ravel()[flat])
    ser_of = np.repeat(flat % k, cnt.ravel()[flat])
    lbt, ebt = lb[path_of, ser_of], eb[path_of, ser_of]
    # the ladder, relative to the index at listing, spaced by the standard deviation of the whole life
    atm_list = level_at(day, rules, cum, kind, lb.astype(float), eb)
    sig_list = atm_list / 100.0 * np.sqrt(life / 8760.0)
    j = np.arange(-n, n + 1)
    strike = np.exp(j[None, None, :] * alpha * sig_list[:, :, None])
    weight = np.exp(-np.abs(j * alpha) / mix.near_weight)
    rung = rng.choice(r_count, tot, p=weight / weight.sum())
    kstrike = strike[path_of, ser_of, rung]
    t_e = lbt + rng.random(tot) * span[path_of, ser_of]
    # entry: the price at the trade's time, with the spread the lag term and the base ask
    ebf = ebt.astype(float)
    lvl_e = spot_at(day, lbt, t_e, rng, hour_sd(day, rules, t_e))
    pr, spot_e, atm_e, tau_y, wy = yes_mid(day, rules, cum, kind, t_e, ebf, lvl_e, kstrike)
    skew, curv = rules.shape[kind]
    delta = B.delta_per_bp(spot_e, kstrike, atm_e, skew, curv, tau_y, wy, median=True)
    spread = np.maximum(rules.base_spread[kind], B.lag_spread(delta, rules.lag_bps))
    p_yes = np.clip(tilt[path_of] + mix.longshot * (0.5 - pr), 0.02, 0.98)
    yes = rng.random(tot) < p_yes
    size = rng.lognormal(0.0, mix.size_sigma, tot) * (spread <= rules.max_spread)  # a bet at a spread past the limit is refused
    paid = np.minimum(np.where(yes, pr, 1.0 - pr) + spread / 2.0, 0.999)
    # worth to the client at the window's end: the payout of a series that has settled, else the mid price
    t1t = t1[path_of, 0]
    s_settle = settlement(day, rules, kind, lb, eb, u, eps)
    settled = ebt <= t1t
    pays = (s_settle[path_of, ser_of] >= kstrike).astype(float)
    pr1, *_ = yes_mid(day, rules, cum, kind, np.minimum(t1t, ebf - 1e-9), ebf, spot_at(day, lbt, np.minimum(t1t, ebf)), kstrike)
    yes_value = np.where(settled, pays, pr1)
    value1 = np.where(yes, yes_value, 1.0 - yes_value)
    # worth at the window's start, of a bet taken before it
    before = t_e < u[path_of]
    pr0, *_ = yes_mid(day, rules, cum, kind, u[path_of].astype(float), ebf, spot_at(day, lbt, u[path_of].astype(float)), kstrike)
    value0 = np.where(yes, pr0, 1.0 - pr0)
    window = size * (np.where(before, value0, paid) - value1)
    cell = (path_of * k + ser_of)
    pnl = np.bincount(cell, window, p * k).reshape(p, k)
    in_window = ~before
    income = np.bincount(cell, np.where(in_window, size * (paid - np.where(yes, pr, 1.0 - pr)), 0.0), p * k).reshape(p, k)
    traded = np.bincount(cell, np.where(in_window, size, 0.0), p * k).reshape(p, k)
    # the book at the end of its open time: what the caps bound, whatever the window
    book = cell * r_count + rung
    shape3 = (p, k, r_count)
    y_q = np.bincount(book, np.where(yes, size, 0.0), p * k * r_count).reshape(shape3)
    n_q = np.bincount(book, np.where(yes, 0.0, size), p * k * r_count).reshape(shape3)
    prem = np.bincount(book, size * paid, p * k * r_count).reshape(shape3)
    cum_y = np.concatenate([np.zeros((p, k, 1)), np.cumsum(y_q, axis=2)], axis=2)  # yes paid if the settle is above rungs 0..j-1
    suf_n = np.concatenate([np.cumsum(n_q[:, :, ::-1], axis=2)[:, :, ::-1], np.zeros((p, k, 1))], axis=2)
    pnl_by_outcome = prem.sum(axis=2)[:, :, None] - cum_y - suf_n
    m = exists.astype(float)
    return {"pnl": pnl * m, "worst_expiry": np.maximum(-pnl_by_outcome.min(axis=2), 0.0) * m,
            "worst_strike": np.maximum(np.maximum(y_q, n_q) - prem, 0.0).max(axis=2) * m, "gross": traded * m,
            "spread_income": income * m, "exists": exists}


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
    """Sum the window's change of net worth over the series of each key of `results` ({key: run_kind's arrays}); `caps` is
    {key: (cap_strike, cap_expiry)} in unit NAV."""
    out = {}
    for key, res in results.items():
        lam, _ = scale_to_caps(res, *caps[key])
        out[key] = {"pnl": (lam * res["pnl"]).sum(axis=1), "gross": (lam * res["gross"]).sum(axis=1),
                    "spread_income": (lam * res["spread_income"]).sum(axis=1)}
    return out
