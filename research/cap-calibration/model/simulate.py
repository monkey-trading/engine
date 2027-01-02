"""Simulates the house's NAV hour by hour over the first months, for many random price and flow paths.

The house's exposure caps depend on its NAV, so the study needs the distribution of NAV over a run. This module
builds that distribution. Each run carries `lanes`, which are sets of floors simulated on the same price paths
and the same desired flow. Floor levels then compare without sampling noise between them.

For each hour and market, the simulation does the following, in this order:

1. Positions that reach their exit this hour settle. An exit is the planned exit after the class's hold, or a
   close-out once equity falls below 50% of margin. A close-out fills at the trigger price in continuous trading,
   or at the open when the market gaps through the trigger. A loss beyond the balance is bad debt.
2. House NAV is house cash minus clients' unrealised PnL. Each cap, per market and in total, is the larger of its
   share of NAV and its floor.
3. At the 22:00 rollover, every open position pays or receives financing on its notional at the mark.
4. New flow opens only in orders that the engine would fill. An order that grows the house's net exposure must fit
   under the market cap and the total cap. An order that shrinks the net exposure always fills. Among the orders
   that fit, the side that reduces the house's net exposure fills in full, and the crowded side fills up to the cap.
   The simulation counts the notional that does not fill as rejected.
5. Hedged flow opens offsetting pairs in two accounts. A pair leaves the house's net exposure unchanged. The engine
   checks each leg as an order in turn, so a pair opens only while the returning leg lands the exposure back within
   the caps. A pair ends when either leg is closed out, and the other leg then closes with it, or at its hold.
6. Flow held for less than an hour is churn. Churn pays the profit fee on its expected gain over its hold. Its mean
   open net notional takes the hour's price move from the hour's open. With spreads, or with a fee that falls with
   the holding time, the fee applies to the gain after both fills' spreads. The fee is the one that each hold pays,
   averaged over the class's holds (`holdfee.py`).
7. Cash moves through the vault. Exits return their proceeds to idle balances. New margin and churn's dues are
   drawn from the idle balances first, and any remainder is deposited. A share of the remaining proceeds is then
   withdrawn. Idle balances also leave at a daily rate, which is faster while NAV is below zero. A withdrawal that
   the vault cannot pay waits in a first-in-first-out queue.
"""

from dataclasses import dataclass

import numpy as np

from model import accounting, holdfee
from model import prices as pricing
from model.flow import Flow, daily_margin_path, fit_share, fit_spread, schedule_key, spread_table

KINDS = ("directional", "hedged")
# The rollover hour in UTC. London time equals UTC in winter, so this is also 22:00 London time in the winter
# launch window.
ROLLOVER_HOUR_UTC = 22
# The expected value of max(Z, 0) for a standard normal Z.
GAIN_PER_SD = 1 / np.sqrt(2 * np.pi)


@dataclass
class Scenario:
    """The settings of one simulation run. Each field's default is the baseline.

    Comments on a field give its unit and what it changes.
    """

    name: str = "baseline"
    paths: int = 1000
    seed: int = 1
    days: int = 90
    # A multiplier on the measured margin flow.
    flow_scale: float = 1.0
    # A multiplier on the measured hedged margin flow. Directional flow is unchanged.
    hedged_scale: float = 1.0
    leverage_mapping: str = "capped"
    vol_scale: float = 1.0
    block_weeks: int = 4
    # When true, each market resamples its own weeks of history.
    independent_markets: bool = False
    # When true, one client long-share process drives every market.
    common_direction: bool = False
    # When true, each market's drift over the history is removed.
    demean: bool = True
    # When true, a planned exit that falls inside a closure waits for the market to open.
    hold_through_closures: bool = True
    # The half-life, in days, of the decay of hedged flow, which follows the MONKEY mint rate. None means no decay.
    farm_half_life_days: float | None = None
    # The share of the past week's accepted margin in hedged pairs, held an hour or more, that is held through each
    # closure at maximum leverage.
    gap_pair_share: float = 0.0
    # The share of exit proceeds that is withdrawn at once.
    withdraw_on_exit: float = 0.5
    idle_withdraw_per_day: float = 0.05
    # The extra daily withdrawal rate while NAV is below zero.
    run_withdraw_per_day: float = 0.5
    batch_paths: int = 250
    # Every this many hours, a distribution sweeps the NAV above each lane's capital. Zero means no sweep.
    sweep_epoch_h: int = 0
    # When true, the run records per-hour utilisation buckets and the absolute exposure, for the stress calibration.
    utilisation_stats: bool = False
    # Per market, in `symbols` order: the spread in basis points that each fill pays on its notional, at the open
    # and at the close. None means no spread.
    spread_bps: tuple | None = None
    # Per market, in `symbols` order: size bands `((up_to, bps), ...)`. A fill pays through the bands by its
    # notional (`spread_tables`). None means the run uses `spread_bps`.
    spread_bands: tuple | None = None
    # The profit fee as a function of the holding time. None means the standard fee, 10% of the gain.
    fee_schedule: accounting.HoldFee | None = None
    # How churn's holds are chosen when the run has spreads or a `fee_schedule`. "bound" takes the least fee that
    # the class's hold moments allow. "central" takes the estimate described in `holdfee.py`.
    churn_holds: str = "bound"


@dataclass
class Markets:
    symbols: list[str]
    # The margin rate of the first margin tier.
    margin_rate: np.ndarray
    # Each market's margin band schedule (`flow.schedule_key`).
    schedule: list[str]
    cap_bps: np.ndarray
    total_cap_bps: int
    # Financing per unit of notional per rollover. A long pays `fin_long` and a short pays `fin_short`.
    fin_long: np.ndarray
    fin_short: np.ndarray
    # Each market's share of the margin flow.
    mix: np.ndarray
    open_hours_per_week: np.ndarray
    # Each market's column in the price data.
    columns: np.ndarray
    # The column of the FX market that a market converts at. It is -1 for a market quoted in USD.
    fx_columns: np.ndarray
    # True for a market whose USD value per unit is one over the FX rate, as for the yen and USD-JPY.
    fx_invert: np.ndarray
    # The share of a market's returns that follow its history's weeks. The rest are the market's own
    # (`prices.build`). None means all of them follow.
    shared: np.ndarray | None = None

    @property
    def max_leverage(self) -> np.ndarray:
        return 1.0 / self.margin_rate

    def subset(self, idx: list[int]) -> "Markets":
        return Markets(
            symbols=[self.symbols[i] for i in idx],
            margin_rate=self.margin_rate[idx],
            schedule=[self.schedule[i] for i in idx],
            cap_bps=self.cap_bps[idx],
            total_cap_bps=self.total_cap_bps,
            fin_long=self.fin_long[idx],
            fin_short=self.fin_short[idx],
            mix=self.mix[idx],
            open_hours_per_week=self.open_hours_per_week[idx],
            columns=self.columns[idx],
            fx_columns=self.fx_columns[idx],
            fx_invert=self.fx_invert[idx],
            shared=None if self.shared is None else self.shared[idx],
        )


def load_markets(genesis: dict, symbols: list[str], mix: np.ndarray, bars: np.ndarray, benchmark_bps: dict) -> Markets:
    by_symbol = {m["symbol"]: m for m in genesis["markets"]}
    specs = [by_symbol[s] for s in symbols]
    fin = [m["financing"] for m in specs]
    bench = np.array([benchmark_bps[f["benchmark"]] for f in fin])
    markup = np.array([f["markup_bps"] for f in fin])
    basis = np.array([f["day_basis"] for f in fin])
    open_hours = (bars[:, :, 0] != pricing.CLOSED).sum(axis=0) / (bars.shape[0] / pricing.WEEK)
    by_id = {m["id"]: m["symbol"] for m in genesis["markets"]}
    quote = [m.get("quote_currency", {"currency": "usd"}) for m in specs]
    return Markets(
        symbols=list(symbols),
        margin_rate=np.array([m["margin_tiers"][0]["bps"] / 1e4 for m in specs]),
        schedule=[schedule_key(m["margin_tiers"]) for m in specs],
        cap_bps=np.array([m["house_cap_bps"] for m in specs]),
        total_cap_bps=genesis["params"]["house_total_cap_bps"],
        fin_long=accounting.daily_financing(1, 1.0, bench, markup, basis),
        fin_short=accounting.daily_financing(-1, 1.0, bench, markup, basis),
        mix=mix,
        open_hours_per_week=open_hours,
        columns=np.arange(len(symbols)),
        fx_columns=np.array([symbols.index(by_id[q["fx_market"]]) if q["currency"] != "usd" else -1 for q in quote]),
        fx_invert=np.array([q["currency"] == "jpy" for q in quote]),
    )


@dataclass
class Prepared:
    """Everything one batch of paths needs that does not depend on the floors."""

    paths: pricing.Paths
    next_open: np.ndarray
    prev_open: np.ndarray
    # The sum of USD marks at the rollovers up to each hour, shaped (paths, hours + 1, markets).
    rollovers: np.ndarray
    # The margin flow per hour, shaped (paths, hours, markets).
    margin_rate_hour: np.ndarray
    # The notional over margin under the market's bands, shaped (kinds, buckets, markets).
    leverage: np.ndarray
    # The hours from an entry to the close-out trigger, shaped (2 sides, kinds, buckets, paths, hours, markets).
    # Zero means the trigger is not reached within the horizon.
    first_cross: np.ndarray
    # The number of hours from an entry to its latest possible settlement.
    horizon: int


def is_rollover(hour) -> np.ndarray:
    """Returns whether a rollover, at 22:00 UTC, falls at the start of `hour`.

    The rollover then falls between the previous bar's close and this bar's. Hour 0 has no previous bar, so it never
    has a rollover.
    """
    return (np.asarray(hour) % 24 == ROLLOVER_HOUR_UTC) & (np.asarray(hour) >= 1)


def rollover_marks(paths: pricing.Paths, hours: int) -> np.ndarray:
    """Returns the sum, shaped (paths, hours + 1, markets), of the USD marks at the rollovers up to each hour.

    The sum for an hour includes a rollover at that hour. A USD mark is the close times the FX rate. A position
    opened at hour t and settled at hour x pays financing at the rollovers in (t, x], on its notional at each
    rollover's mark.
    """
    mark = paths.close * paths.fx
    at_rollover = np.zeros(mark.shape[:1] + (hours + 1,) + mark.shape[2:])
    hour = np.arange(1, hours + 1)
    take = is_rollover(hour)
    at_rollover[:, 1:][:, take] = mark[:, hour[take] - 1]
    return np.cumsum(at_rollover, axis=1)


def prev_open_hour(is_open: np.ndarray) -> np.ndarray:
    """Returns the last open hour at or before each hour, shaped (paths, hours + 1, markets).

    The value is -1 when the market has had no open hour.
    """
    n_paths, hours, n_markets = is_open.shape
    out = np.full((n_paths, hours + 1, n_markets), -1, dtype=np.int32)
    last = np.full((n_paths, n_markets), -1, dtype=np.int32)
    for t in range(hours):
        last = np.where(is_open[:, t], t, last)
        out[:, t] = last
    out[:, hours] = last
    return out


def first_crossings(paths: pricing.Paths, balance: np.ndarray, margin_rate: np.ndarray, horizon: int) -> np.ndarray:
    """Returns the hours from each entry until the first bar that closes out a one-position account.

    An entry is at an hour's close. The account has `balance`, shaped (buckets, markets), per unit of notional.
    The bar closes the account out when the market is open in that hour and the account's equity is below the
    close-out level. Equity is taken at the bar's low for a long and at its high for a short. It is valued in USD at
    the hour's FX rate. The result is 0 for an entry whose account is not closed out within `horizon` hours.
    """
    close = paths.close.astype(np.float32)
    low = paths.low.astype(np.float32)
    high = paths.high.astype(np.float32)
    fx = paths.fx.astype(np.float32)
    half_margin = (0.5 * margin_rate).astype(np.float32)
    n_buckets = balance.shape[0]
    n_paths, hours, n_markets = close.shape
    out = np.zeros((2, n_buckets, n_paths, hours, n_markets), dtype=np.int16)
    for k in range(1, min(horizon, hours - 1) + 1):
        g = fx[:, k:] / fx[:, :-k]
        x_low = low[:, k:] / close[:, :-k]
        x_high = high[:, k:] / close[:, :-k]
        # The room is the equity less the close-out level, before adding the balance, per unit of entry notional.
        long_room = (x_low - 1) * g - half_margin * x_low * g
        short_room = -(x_high - 1) * g - half_margin * x_high * g
        tradeable = paths.is_open[:, k:]
        for j in range(n_buckets):
            for side, room in ((0, long_room), (1, short_room)):
                view = out[side, j, :, : hours - k]
                view[(room < -balance[j]) & tradeable & (view == 0)] = k
    return out


def prepare(scenario: Scenario, markets: Markets, bars: np.ndarray, flow: Flow, rng: np.random.Generator, n_paths: int) -> Prepared:
    hours = scenario.days * 24
    n_weeks = -(-hours // pricing.WEEK)
    history = bars.shape[0] // pricing.WEEK
    # Collect each market's own price column, and the columns of the FX markets that it converts at.
    needed = np.unique(np.concatenate([markets.columns, markets.fx_columns[markets.fx_columns >= 0]]))
    position = {c: i for i, c in enumerate(needed)}
    if scenario.independent_markets:
        weeks = np.stack([pricing.sample_weeks(rng, n_paths, n_weeks, history, scenario.block_weeks) for _ in needed], axis=-1)
    else:
        weeks = pricing.sample_weeks(rng, n_paths, n_weeks, history, scenario.block_weeks)
    sub = bars[:, needed]
    drift = pricing.drift_per_open_hour(sub) if scenario.demean else None
    own_weeks, shared = None, None
    if markets.shared is not None and (markets.shared < 1).any() and not scenario.independent_markets:
        own_weeks = np.stack([pricing.sample_weeks(rng, n_paths, n_weeks, history, scenario.block_weeks) for _ in needed], axis=-1)
        shared = np.ones(len(needed))
        shared[[position[c] for c in markets.columns]] = markets.shared
    paths = pricing.select(
        pricing.build(sub, weeks, hours, scenario.vol_scale, drift, own_weeks, shared),
        np.array([position[c] for c in markets.columns]),
        np.array([position[c] if c >= 0 else -1 for c in markets.fx_columns]),
        markets.fx_invert,
    )
    next_open = pricing.next_open_hour(paths.is_open)
    prev_open = prev_open_hour(paths.is_open)

    day = np.arange(hours) // 24
    daily = daily_margin_path(flow, scenario.days, scenario.flow_scale)
    per_open_hour = daily[day][None, :, None] * markets.mix[None, None, :] * 7 / markets.open_hours_per_week[None, None, :]
    margin_rate_hour = np.where(paths.is_open, per_open_hour, 0.0)

    n_buckets = max(c.bucket for c in flow.classes) + 1
    leverage = np.array([[[flow.leverage.get((kind, scenario.leverage_mapping, s), np.ones(n_buckets))[b] for s in markets.schedule] for b in range(n_buckets)] for kind in KINDS])
    reopen = next_open[:, 1:] - np.arange(hours)[None, :, None]
    longest_wait = int(reopen[next_open[:, 1:] < hours].max(initial=1))
    horizon = max(c.hold_h for c in flow.classes) + longest_wait
    first_cross = first_crossings(paths, 1.0 / leverage.reshape(-1, len(markets.symbols)), markets.margin_rate, horizon)
    first_cross = first_cross.reshape((2, len(KINDS), n_buckets) + first_cross.shape[2:])

    return Prepared(paths, next_open, prev_open, rollover_marks(paths, hours), margin_rate_hour, leverage, first_cross, horizon)


def farm_decay(scenario: Scenario, hours: int) -> np.ndarray:
    """Returns the multiplier on hedged flow at each hour: 1 throughout with no half-life, else a halving each half-life."""
    if scenario.farm_half_life_days is None:
        return np.ones(hours)
    return 0.5 ** (np.arange(hours) / 24 / scenario.farm_half_life_days)


CHUNK_H = 24
# The channels of the ring buffer of scheduled settlements are:
# - the change in clients' long quantity;
# - the change in clients' short quantity;
# - the change in their cost;
# - house cash;
# - client proceeds;
# - the closing spread that is part of house cash, which exists only with size bands.
# Quantity and cost are divided by the FX index at entry (see `run_batch`).
LONG, SHORT, COST, HOUSE, PROCEEDS, CLOSE_SPREAD = range(6)
# The channels of the running totals are the fee, financing, bad debt and the mint basis.
FEE, FINANCING, BAD_DEBT, MINT = range(4)


def planned_exits(prep: Prepared, scenario: Scenario, hold_h: int, t0: int, t1: int, hours: int) -> np.ndarray:
    """Returns the planned exit hour, shaped (paths, n, markets), of positions that enter in [t0, t1) with a hold of `hold_h`.

    Without `hold_through_closures`, a planned exit that falls in a closure moves back to the last open hour, if
    that hour is after the entry.
    """
    t = np.arange(t0, t1)[None, :, None]
    target = np.minimum(np.arange(t0, t1) + hold_h, hours)
    planned = prep.next_open[:, target, :]
    if not scenario.hold_through_closures:
        last = prep.prev_open[:, target, :]
        planned = np.where(last > t, last, planned)
    return planned


def settle_at(prep: Prepared, markets: Markets, side, closed_out, exit_hour, balance, t0: int, t1: int, hours: int):
    """Returns the exit price relative to the entry price, and the FX ratio, of positions that enter in [t0, t1).

    A closed-out position exits at the close-out fill, which is the trigger price, or the open when the market
    gaps through the trigger. Any other position exits at the close of its exit bar.
    """
    paths = prep.paths
    p = np.arange(exit_hour.shape[0])[:, None, None]
    m = np.arange(exit_hour.shape[2])[None, None, :]
    at = np.minimum(exit_hour, hours - 1)
    entry = paths.close[:, t0:t1]
    g = paths.fx[p, at, m] / paths.fx[:, t0:t1]
    trigger = accounting.closeout_trigger(side, balance / g, markets.margin_rate[None, None, :])
    fill = accounting.closeout_fill(side, trigger, paths.open[p, at, m] / entry, trigger)
    return np.where(closed_out, fill, paths.close[p, at, m] / entry), g


def rollover_units(prep: Prepared, exit_hour, t0: int, t1: int, hours: int):
    """Returns, per unit of entry notional, the sum of the USD marks at the rollovers in (entry, exit].

    Multiplying the sum by the financing rate per rollover gives a position's financing.
    """
    paths = prep.paths
    p = np.arange(exit_hour.shape[0])[:, None, None]
    m = np.arange(exit_hour.shape[2])[None, None, :]
    marks = prep.rollovers[p, np.minimum(exit_hour, hours), m] - prep.rollovers[:, t0:t1]
    return marks / (paths.close[:, t0:t1] * paths.fx[:, t0:t1])


def account_exit(pnl, balance, financing, fee_bps: float = accounting.PROFIT_FEE_BPS, spread_cost=0.0):
    """Returns one account's exit, per unit of notional.

    The result is a tuple of the house cash, the client proceeds, the fee, the bad debt, and the loss that the
    account itself pays, which is the mint basis. The fee is charged on the PnL after both fills' `spread_cost`,
    which the house books when the position opens.
    """
    fee, bad, proceeds = accounting.settle(pnl, balance, financing, fee_bps, spread_cost)
    return -pnl + fee - bad, proceeds, fee, bad, np.maximum(np.maximum(-pnl, 0.0) - bad, 0.0)


def pair_exit(markets: Markets, x, g, balance, units, fee_bps: float = accounting.PROFIT_FEE_BPS, spread_cost=0.0):
    """Returns the exits of a pair's two accounts, summed, in the form of `account_exit`.

    The pair is a long and a short with the same notional and balance, closed at the same relative price `x`. Each
    account pays its own financing and loses at most its own balance.
    """
    long_leg = account_exit(accounting.realised_pnl(1, x, g), balance, markets.fin_long[None, None, :] * units, fee_bps, spread_cost)
    short_leg = account_exit(accounting.realised_pnl(-1, x, g), balance, markets.fin_short[None, None, :] * units, fee_bps, spread_cost)
    return tuple(a + b for a, b in zip(long_leg, short_leg))


def spread_tables(scenario: Scenario, markets: Markets, flow: Flow) -> dict | None:
    """Returns, for each kind, each market's size profile priced through `scenario.spread_bands` (`flow.spread_table`).

    An entry is None for a market whose kind has no size profile. The result is None when the scenario has no
    bands. Raises `ValueError` when the scenario sets both `spread_bps` and `spread_bands`, or when the bands do
    not have one set for each market.

    A fill pays the bands' staircase on its own notional. The orders that fit under a cap's room therefore pay
    their own mean spread (`order_fits`).
    """
    if scenario.spread_bands is None:
        return None
    if scenario.spread_bps is not None:
        raise ValueError("a scenario prices fills by spread_bps or by spread_bands, not both")
    if len(scenario.spread_bands) != len(markets.symbols):
        raise ValueError("spread_bands needs one set of bands per market")
    out = {}
    for kind in KINDS:
        out[kind] = []
        for key, bands in zip(markets.schedule, scenario.spread_bands):
            sizes = flow.sizes.get((kind, scenario.leverage_mapping, key))
            out[kind].append(None if sizes is None else spread_table(sizes, bands))
    return out


def fill_rates(scenario: Scenario, markets: Markets, tables: dict | None) -> dict:
    """Returns, for each kind, the spread that one fill pays per unit of notional, shaped (markets,).

    Without bands, the spread is `spread_bps` (zero when that is None). With bands, it is the mean over every order
    in the kind's size profile. A position's realised PnL loses two such spreads, and the profit fee is not charged
    on them.
    """
    n = len(markets.symbols)
    if tables is None:
        rate = np.zeros(n) if scenario.spread_bps is None else np.asarray(scenario.spread_bps, dtype=float) / 1e4
        return {kind: rate for kind in KINDS}
    return {kind: np.array([0.0 if t is None else t[1][-1] / t[2] / 1e4 for t in tables[kind]]) for kind in KINDS}


def round_trip_spread(rate: np.ndarray | None):
    """Returns both fills' spread per unit of notional, shaped (1, 1, markets), from one fill's `rate` per market.

    This is what a position's realised PnL loses to the spread. The result is 0 when `rate` is None.
    """
    return 0.0 if rate is None else 2 * np.asarray(rate, dtype=float)[None, None, :]


def churn_tables(scenario: Scenario, flow: Flow, churn: list) -> list[dict] | None:
    """Returns, for each churn class, a dict of its fee tables (`holdfee.py`) and a fee rate.

    The dict has these entries:
    - `fee` is the table that the model charges, chosen by `scenario.churn_holds`;
    - `bound` is the lower-bound table;
    - `central` is the estimate;
    - `gross_rate` is the fee rate at the class's mean hold, which applies to the gain before spreads.

    The result is None when the scenario has no spreads and no fee schedule. The model then charges the standard fee
    on the gain. Raises `ValueError` for an unknown `churn_holds`.
    """
    if scenario.spread_bps is None and scenario.spread_bands is None and scenario.fee_schedule is None:
        return None
    if scenario.churn_holds not in ("bound", "central"):
        raise ValueError(f"unknown churn holds {scenario.churn_holds}")
    fee = scenario.fee_schedule or accounting.HoldFee(points=((1.0, accounting.PROFIT_FEE_BPS / 1e4),))
    out = []
    for cls in churn:
        bound = _bound_table(fee, cls.mean_hold_h, cls.mean_sqrt_hold_h, cls.min_hold_s)
        central = _central_table(fee, flow.holding, cls.mean_hold_h, cls.mean_sqrt_hold_h, cls.min_hold_s) if flow.holding else bound
        out.append({"fee": bound if scenario.churn_holds == "bound" else central, "bound": bound, "central": central,
                    "gross_rate": float(accounting.fee_bps_at(fee, cls.mean_hold_h * 3600)) / 1e4})
    return out


_TABLES: dict = {}


def _bound_table(fee, m1, m2, min_hold_s):
    key = ("bound", fee, m1, m2, min_hold_s)
    if key not in _TABLES:
        _TABLES[key] = holdfee.bound_table(fee, m1, m2, min_hold_s)
    return _TABLES[key]


def _central_table(fee, holding, m1, m2, min_hold_s):
    key = ("central", fee, holding, m1, m2, min_hold_s)
    if key not in _TABLES:
        _TABLES[key] = holdfee.central_table(fee, holding, m1, m2, min_hold_s)
    return _TABLES[key]


def cohort_units(prep: Prepared, scenario: Scenario, markets: Markets, cls, side: int, t0: int, t1: int, hours: int, rate=None):
    """Returns, per unit of notional, the settlement of a directional cohort that enters in each hour of [t0, t1).

    The result has three parts:
    - the exit hour, shaped (paths, n, markets);
    - the ring channels, shaped (paths, n, markets, 5);
    - the total channels, shaped (paths, n, markets, 4).

    A cohort that settles past the horizon has zero channels. Its financing is charged at each rollover from the
    books, as for every open position. `rate` is one fill's spread per market (`fill_rates`).
    """
    s_i = 0 if side > 0 else 1
    k, j = KINDS.index(cls.kind), cls.bucket
    balance = 1.0 / prep.leverage[k, j][None, None, :]
    t = np.arange(t0, t1)[None, :, None]
    planned = planned_exits(prep, scenario, cls.hold_h, t0, t1, hours)
    cross = prep.first_cross[s_i, k, j][:, t0:t1].astype(np.int64)
    closed_out = (cross > 0) & (t + cross <= planned)
    exit_hour = np.where(closed_out, t + cross, planned)
    x, g = settle_at(prep, markets, side, closed_out, exit_hour, balance, t0, t1, hours)
    fin = (markets.fin_long if side > 0 else markets.fin_short)[None, None, :]
    fee_bps = accounting.fee_bps_at(scenario.fee_schedule, cls.mean_hold_h * 3600)
    house, proceeds, fee, bad, mint = account_exit(accounting.realised_pnl(side, x, g), balance, fin * rollover_units(prep, exit_hour, t0, t1, hours), fee_bps,
                                                   round_trip_spread(rate))
    valid = exit_hour < hours
    entry_usd = prep.paths.close[:, t0:t1] * prep.paths.fx[:, t0:t1]
    quantity = -1.0 / entry_usd
    ring = np.stack([quantity * (side > 0), quantity * (side < 0), -side / prep.paths.fx[:, t0:t1], house, proceeds], axis=-1)
    totals = np.stack([fee, np.zeros_like(fee), bad, mint], axis=-1)
    return np.where(valid, exit_hour, t), ring * valid[..., None], totals * valid[..., None]


def pair_units(prep: Prepared, scenario: Scenario, markets: Markets, cls, t0: int, t1: int, hours: int, rate=None):
    """Returns, per unit of each leg's notional, the settlement of hedged pairs that enter in [t0, t1).

    The result has the same three parts as `cohort_units`. A pair ends when either leg is closed out, and the
    other leg then closes with it, or at the pair's planned exit.
    """
    k, j = KINDS.index(cls.kind), cls.bucket
    balance = 1.0 / prep.leverage[k, j][None, None, :]
    t = np.arange(t0, t1)[None, :, None]
    planned = planned_exits(prep, scenario, cls.hold_h, t0, t1, hours)
    cross = [prep.first_cross[s, k, j][:, t0:t1].astype(np.int64) for s in (0, 1)]
    cross_hour = [np.where(c > 0, t + c, np.iinfo(np.int64).max) for c in cross]
    first = np.minimum(cross_hour[0], cross_hour[1])
    closed_out = first <= planned
    exit_hour = np.where(closed_out, first, planned)
    loser = np.where(cross_hour[0] <= cross_hour[1], 1.0, -1.0)
    x, g = settle_at(prep, markets, loser, closed_out, exit_hour, balance, t0, t1, hours)
    fee_bps = accounting.fee_bps_at(scenario.fee_schedule, cls.mean_hold_h * 3600)
    house, proceeds, fee, bad, mint = pair_exit(markets, x, g, balance, rollover_units(prep, exit_hour, t0, t1, hours), fee_bps,
                                                round_trip_spread(rate))
    valid = exit_hour < hours
    quantity = -1.0 / (prep.paths.close[:, t0:t1] * prep.paths.fx[:, t0:t1])
    ring = np.stack([quantity, quantity, np.zeros_like(quantity), house, proceeds], axis=-1)
    totals = np.stack([fee, np.zeros_like(fee), bad, mint], axis=-1)
    return np.where(valid, exit_hour, t), ring * valid[..., None], totals * valid[..., None]


def gap_pair_units(prep: Prepared, markets: Markets, t0: int, t1: int, hours: int):
    """Returns, per unit of each leg's notional, the settlement of pairs held through a closure.

    The pairs have the maximum leverage. This is the stress that `gap_pair_share` sets. A pair opens at an hour in
    [t0, t1) that is the last open hour before a closure. The market must reopen, within the run, at least 3 hours
    after the start of that hour. The pair closes at the open when the market reopens.

    The result is a tuple of the exit hour, the ring channels, the total channels and a mask of the hours that start
    such a closure. The channels are zero where the hour does not start one.
    """
    paths = prep.paths
    t = np.arange(t0, t1)[None, :, None]
    reopen = prep.next_open[:, t0 + 1 : t1 + 1, :]
    starts = paths.is_open[:, t0:t1] & (reopen - t >= 3) & (reopen < hours)
    exit_hour = np.where(starts, reopen, t)
    p = np.arange(exit_hour.shape[0])[:, None, None]
    m = np.arange(exit_hour.shape[2])[None, None, :]
    at = np.minimum(exit_hour, hours - 1)
    balance = markets.margin_rate[None, None, :]
    g = paths.fx[p, at, m] / paths.fx[:, t0:t1]
    x = paths.open[p, at, m] / paths.close[:, t0:t1]
    house, proceeds, fee, bad, mint = pair_exit(markets, x, g, balance, rollover_units(prep, exit_hour, t0, t1, hours))
    quantity = -1.0 / (paths.close[:, t0:t1] * paths.fx[:, t0:t1])
    ring = np.stack([quantity, quantity, np.zeros_like(quantity), house, proceeds], axis=-1)
    totals = np.stack([fee, np.zeros_like(fee), bad, mint], axis=-1)
    return exit_hour, ring * starts[..., None], totals * starts[..., None], starts


def order_fits(exposure, cap, total_cap, flow: Flow, mapping: str, schedules: list[str], tables: dict | None = None) -> dict:
    """Returns a dict of each side's share of margin in the orders that the engine fills, shaped (paths, markets, lanes).

    The sides are directional longs, directional shorts and hedged pairs, under the keys `long`, `short` and
    `pair`. An order that grows the house's net exposure fills up to the room under the market cap and the total
    cap. An order that shrinks the exposure always fills (`accounting.order_room`). Both legs of a pair must fill,
    and the returning leg is checked with the first leg on the books (`accounting.pair_room`). A kind with no
    profile rows opens nothing.

    With spread `tables` (`spread_tables`), the dict also has a `<side>_rate` entry. It is the mean spread, per
    unit of notional, that one fill of the orders that fit pays. When the room is small, only the small orders
    fill, and they pay the lower bands.
    """
    other_gross = np.abs(exposure).sum(axis=1, keepdims=True) - np.abs(exposure)
    total_room = total_cap[:, None, :] - other_gross
    room_long, room_short = accounting.order_room(exposure, cap, total_room)
    leg_room = accounting.pair_room(exposure, cap, total_room)
    fits = {}
    for name, kind, room in (("long", "directional", room_long), ("short", "directional", room_short), ("pair", "hedged", leg_room)):
        fits[name] = np.zeros(exposure.shape)
        for key in dict.fromkeys(schedules):
            cols = [i for i, s in enumerate(schedules) if s == key]
            sizes = flow.sizes.get((kind, mapping, key))
            fits[name][:, cols] = 0.0 if sizes is None else fit_share(room[:, cols], sizes)
        if tables is not None:
            paid = np.zeros(exposure.shape)
            for m, table in enumerate(tables[kind]):
                if table is not None:
                    paid[:, m] = fit_spread(room[:, m], table)
            fits[f"{name}_rate"] = np.divide(paid, fits[name] * 1e4, out=np.zeros(exposure.shape), where=fits[name] > 0)
    return fits


def run_batch(
    scenario: Scenario, markets: Markets, bars: np.ndarray, flow: Flow, floors: np.ndarray, total_floors: np.ndarray, seed: int, n_paths: int, capital: np.ndarray | None = None
) -> dict:
    """Simulates `n_paths` paths for every lane and returns the results for each path and lane.

    `floors` is shaped (lanes, markets) and `total_floors` is shaped (lanes,). The state keeps lanes on the last
    axis, so a settlement that is scheduled for one path and market writes one contiguous block of lanes.

    `capital`, shaped (lanes,), is the house's opening cash, which the simulation deposits in the vault at hour 0.
    With `scenario.sweep_epoch_h`, `capital` is also the retained NAV. At the end of every that many hours, the
    house pays out the amount by which the smaller of its NAV and its cash exceeds the capital. This models an epoch
    close, which distributes the excess over the liquidity floor (`excess_over` in `staking/excess.rs`). The engine also makes
    deductions that this model leaves out. They only keep more in the house.
    """
    rng = np.random.default_rng(seed)
    prep = prepare(scenario, markets, bars, flow, rng, n_paths)
    hours = scenario.days * 24
    n_lanes = floors.shape[0]
    n_markets = len(markets.symbols)
    paths = prep.paths
    shape = (n_paths, n_markets, n_lanes)
    lanes_shape = (n_paths, n_lanes)
    ring_len = prep.horizon + 2
    market_floors = floors.T[None]  # Shaped (1, markets, lanes).
    cap_bps = markets.cap_bps[None, :, None]

    # Clients' long and short quantity and their net cost basis are each divided by the FX index at entry. A
    # market's USD notional is then price * FX * quantity, and clients' unrealised PnL is
    # FX * (price * (long - short) - cost).
    longs = np.zeros(shape)
    shorts = np.zeros(shape)
    cost = np.zeros(shape)
    house = np.zeros(shape)  # House cash, by market.
    ring = np.zeros((n_paths, ring_len, n_markets, 6, n_lanes))
    totals = np.zeros((n_paths, n_markets, 4, n_lanes))
    vault, idle, in_positions, queue = (np.zeros(lanes_shape) for _ in range(4))
    # The capital that the house holds outside the per-market cash, less what it has distributed.
    extra = np.zeros(lanes_shape) if capital is None else np.broadcast_to(np.asarray(capital, dtype=float), (n_lanes,)) * np.ones(lanes_shape)
    vault += extra
    out_distributed = np.zeros(lanes_shape)

    # The `desired` and `refused_hedged` totals include hedged flow. The `refused` total and the week-one totals
    # cover directional flow, including churn, as `desired_directional` does.
    out = {k: np.zeros(lanes_shape) for k in ("desired", "refused", "refused_hedged", "desired_directional", "desired_week1", "refused_week1", "deposits", "withdrawn", "max_queue", "max_gross_exposure", "spread_income", "filled")}
    # Each fill's spread on its notional, for each kind and market. Without size bands, both of a position's fills
    # are charged when it opens. With size bands, the orders that fit each hour pay their own mean (`order_fits`).
    tables = spread_tables(scenario, markets, flow)
    rates = fill_rates(scenario, markets, tables)
    spread = rates["directional"]
    out["min_nav"] = np.full(lanes_shape, np.inf)
    out["min_cash"] = np.full(lanes_shape, np.inf)
    out["ever_negative"] = np.zeros(lanes_shape, dtype=bool)
    out["queued"] = np.zeros(lanes_shape, dtype=bool)
    out["first_negative_h"] = np.full(lanes_shape, -1)
    started = extra > 0  # True once the house has cash or exposure.
    out["daily_nav"] = np.zeros((n_paths, n_lanes, scenario.days), dtype=np.float32)
    refused_by_market = np.zeros(shape)
    desired_by_market = np.zeros((n_paths, n_markets))
    identity_gap = 0.0

    # The stress calibration reads these statistics (`scenario.utilisation_stats`). For each whole-percent
    # utilisation bucket, they hold the number of open hours and the house's absolute exposure in USD. Bucket 101
    # holds the hours whose cap is not positive. The engine reads such a cap as full utilisation.
    n_util_buckets = 102
    if scenario.utilisation_stats:
        util_hist = np.zeros((1, n_util_buckets, n_markets, n_lanes))
        util_expo = np.zeros((1, n_util_buckets, n_markets, n_lanes))

    capital_floor = np.zeros(lanes_shape) if capital is None else np.asarray(capital, dtype=float)[None, :]
    h_scale = scenario.hedged_scale
    decay = farm_decay(scenario, hours)
    directional = [c for c in flow.classes if c.kind == "directional" and c.hold_h > 0]
    hedged = [c for c in flow.classes if c.kind == "hedged" and c.hold_h > 0]
    cohorts = [(cls, side) for cls in directional for side in (1, -1)]
    churn = [c for c in flow.classes if c.hold_h == 0]
    fee_tables = churn_tables(scenario, flow, churn)
    if fee_tables is not None:
        two_spread = {kind: 2 * rates[kind][None, :] for kind in KINDS}
        for k in ("churn_fee", "churn_fee_central", "churn_fee_gross"):
            out[k] = np.zeros(lanes_shape)
    deviation = np.zeros((n_paths, 1 if scenario.common_direction else n_markets))
    log_close = np.log(paths.close)
    usd_mark = paths.close * paths.fx
    p_idx = np.arange(n_paths)[:, None]
    m_idx = np.arange(n_markets)[None, :]
    # Both leverage arrays are shaped (buckets, 1, markets, 1).
    directional_leverage, hedged_leverage = prep.leverage[0][:, None, :, None], prep.leverage[1][:, None, :, None]
    hedged_week = np.zeros(shape)  # The margin accepted in hedged pairs over about the past week.
    week_decay = np.exp(-1 / pricing.WEEK)
    run_rate = 1 - (1 - scenario.idle_withdraw_per_day - scenario.run_withdraw_per_day) ** (1 / 24)
    calm_rate = 1 - (1 - scenario.idle_withdraw_per_day) ** (1 / 24)

    def book(units, k, amount, need_rate, close_rate=None):
        """Adds `amount` of a cohort's notional to the books, schedules its settlement, and returns its margin.

        `amount` is shaped (paths, markets, lanes). The returned margin is the margin that the cohort posts,
        summed over markets, so it is shaped (paths, lanes). With size bands, `close_rate`, shaped (paths,
        markets, lanes), is the closing fill's spread per unit of `amount`. The house takes that spread at the
        exit from what the position leaves its client, and never takes more than that.
        """
        exit_hour, ring_unit, total_unit = units
        nonlocal totals
        slot = exit_hour[:, k] % ring_len
        ring[p_idx, slot, m_idx, :5] += amount[:, :, None, :] * ring_unit[:, k][..., None]
        totals += amount[:, :, None, :] * total_unit[:, k][..., None]
        if close_rate is not None:
            settles = (exit_hour[:, k] > t0 + k)[..., None]  # A cohort that settles past the horizon has no exit.
            close = amount * np.minimum(close_rate, np.maximum(ring_unit[:, k][..., PROCEEDS], 0.0)[..., None]) * settles
            ring[p_idx, slot, m_idx, HOUSE] += close
            ring[p_idx, slot, m_idx, PROCEEDS] -= close
            ring[p_idx, slot, m_idx, CLOSE_SPREAD] += close
        return (amount * need_rate[None, :, None]).sum(axis=1)

    for t0 in range(0, hours, CHUNK_H):
        t1 = min(t0 + CHUNK_H, hours)
        units = [cohort_units(prep, scenario, markets, cls, side, t0, t1, hours, rates["directional"]) for cls, side in cohorts]
        pairs = [pair_units(prep, scenario, markets, cls, t0, t1, hours, rates["hedged"]) for cls in hedged]
        gaps = gap_pair_units(prep, markets, t0, t1, hours) if scenario.gap_pair_share > 0 else None
        for t in range(t0, t1):
            k = t - t0
            # At a rollover, every position open across it pays financing at the mark before the rollover.
            if is_rollover(t):
                mark = usd_mark[:, t - 1][..., None]
                charge = mark * (longs * markets.fin_long[None, :, None] + shorts * markets.fin_short[None, :, None])
                house += charge
                in_positions -= charge.sum(axis=1)
                totals[:, :, FINANCING] += charge

            slot = t % ring_len
            due = ring[:, slot]  # Shaped (paths, markets, channel, lanes).
            longs += due[:, :, LONG]
            shorts += due[:, :, SHORT]
            cost += due[:, :, COST]
            exit_cash = due[:, :, HOUSE].copy()  # The copy keeps the values, because the slot is zeroed below.
            house += exit_cash
            proceeds = due[:, :, PROCEEDS].sum(axis=1)
            out["spread_income"] += due[:, :, CLOSE_SPREAD].sum(axis=1)
            due[...] = 0.0

            entry = paths.close[:, t]
            fx = paths.fx[:, t]
            exposure = (entry * fx)[..., None] * (longs - shorts)  # This is the USD notional at the mark.
            nav = (house - (exposure - fx[..., None] * cost)).sum(axis=1) + extra
            cap = accounting.exposure_cap(nav[:, None, :], cap_bps, market_floors)
            total_cap = accounting.exposure_cap(nav, markets.total_cap_bps, total_floors[None])

            # The clients' long share follows an AR(1) process around each class's measured share. It also depends on
            # the previous hour's return.
            prev_ret = log_close[:, t - 1] - log_close[:, t - 2] if t >= 2 else np.zeros((n_paths, n_markets))
            if scenario.common_direction:
                prev_ret = prev_ret.mean(axis=1, keepdims=True)
            deviation = flow.long_share_ar1 * deviation + flow.long_share_slope * prev_ret + flow.long_share_resid_sd * rng.standard_normal(deviation.shape)

            fits = order_fits(exposure, cap, total_cap, flow, scenario.leverage_mapping, markets.schedule, tables)

            margin_hour = prep.margin_rate_hour[:, t][..., None]
            wants = []
            zero = np.zeros(shape)
            desired_full = zero.copy()
            for cls in directional:
                notional = margin_hour * cls.margin_share * directional_leverage[cls.bucket]
                share = np.clip(cls.long_share + deviation, 0.0, 1.0)[..., None]
                wants += [notional * share * fits["long"], notional * (1 - share) * fits["short"]]
                desired_full += notional
            long_total = sum(wants[0::2], zero)
            short_total = sum(wants[1::2], zero)
            churn_long, churn_short, churn_hedged, hedged_full = zero.copy(), zero.copy(), zero.copy(), zero.copy()
            open_long, open_short = zero.copy(), zero.copy()  # Churn's mean open notional over the hour.
            gain_long, gain_short, gain_hedged = zero.copy(), zero.copy(), zero.copy()
            # Each churn fee estimate is a list of (long, short, hedged). The estimates are `fee`, the one charged,
            # `central`, the central estimate, and `gross`, the fee at the mean hold on the gain before spreads.
            churn_fees = {k: [zero.copy(), zero.copy(), zero.copy()] for k in ("fee", "central", "gross")}
            for c, cls in enumerate(churn):
                gain = (GAIN_PER_SD * paths.parkinson[:, t] * cls.mean_sqrt_hold_h)[..., None]
                unit = {} if fee_tables is None else {
                    "fee": holdfee.unit_fee(fee_tables[c]["fee"], paths.parkinson[:, t], two_spread[cls.kind])[..., None],
                    "central": holdfee.unit_fee(fee_tables[c]["central"], paths.parkinson[:, t], two_spread[cls.kind])[..., None],
                    "gross": fee_tables[c]["gross_rate"] * gain}
                if cls.kind == "hedged":
                    full = margin_hour * cls.margin_share * hedged_leverage[cls.bucket] * h_scale * decay[t]
                    hedged_full += full
                    churn_hedged += full * fits["pair"]
                    gain_hedged += full * fits["pair"] * gain
                    for est, u in unit.items():
                        churn_fees[est][2] += u * full * fits["pair"]
                else:
                    full = margin_hour * cls.margin_share * directional_leverage[cls.bucket]
                    share = np.clip(cls.long_share + deviation, 0.0, 1.0)[..., None]
                    longs_in, shorts_in = full * share * fits["long"], full * (1 - share) * fits["short"]
                    desired_full += full
                    churn_long += longs_in
                    churn_short += shorts_in
                    open_long += longs_in * min(cls.mean_hold_h, 1.0)
                    open_short += shorts_in * min(cls.mean_hold_h, 1.0)
                    gain_long += longs_in * gain
                    gain_short += shorts_in * gain
                    for est, u in unit.items():
                        churn_fees[est][0] += u * longs_in
                        churn_fees[est][1] += u * shorts_in

            # The crowded side fills up to the cap, and the side that reduces exposure fills in full. Churn
            # competes for room with its mean open notional over the hour.
            want_long, want_short = long_total + open_long, short_total + open_short
            long_ok, short_ok = accounting.accepted_share(exposure, cap, want_long, want_short)
            change = long_ok * want_long - short_ok * want_short
            growth = np.maximum(np.abs(exposure + change) - np.abs(exposure), 0.0)
            room_total = np.maximum(total_cap - np.abs(exposure).sum(axis=1), 0.0)
            wanted = growth.sum(axis=1)
            cut = np.where(wanted > room_total, 1.0 - room_total / np.where(wanted > 0, wanted, 1.0), 0.0)[:, None, :] * growth
            with np.errstate(divide="ignore", invalid="ignore"):
                long_ok = np.where((change > 0) & (want_long > 0), np.maximum(long_ok - cut / want_long, 0.0), long_ok)
                short_ok = np.where((change < 0) & (want_short > 0), np.maximum(short_ok - cut / want_short, 0.0), short_ok)

            # Count the desired and the rejected opening notional. Notional that does not fit counts as rejected.
            accepted = long_ok * (long_total + churn_long) + short_ok * (short_total + churn_short)
            refused = desired_full - accepted
            desired_by_market += desired_full[..., 0]
            refused_by_market += refused
            pair_legs = [margin_hour * c.margin_share * h_scale * decay[t] / 2 * hedged_leverage[c.bucket] for c in hedged]
            hedged_full = hedged_full + sum((2 * leg for leg in pair_legs), zero)
            hedged_open = churn_hedged + sum((2 * leg * fits["pair"] for leg in pair_legs), zero)
            out["desired"] += (desired_full + hedged_full).sum(axis=1)
            out["refused_hedged"] += (hedged_full - hedged_open).sum(axis=1)
            out["desired_directional"] += desired_full.sum(axis=1)
            out["refused"] += refused.sum(axis=1)
            if t < pricing.WEEK:
                out["desired_week1"] += desired_full.sum(axis=1)
                out["refused_week1"] += refused.sum(axis=1)

            # Book the accepted cohorts and pairs, and schedule their settlement.
            entry_usd = (entry * fx)[..., None]
            need = np.zeros(lanes_shape)
            filled = zero.copy()  # The opening notional accepted this hour, counting both legs of a pair.
            # With size bands, the spread that one fill of `filled` pays, each side at its own orders' mean.
            paid = zero.copy()
            for (cls, side), want, unit in zip(cohorts, wants, units):
                amount = (long_ok if side > 0 else short_ok) * want
                if side > 0:
                    longs += amount / entry_usd
                else:
                    shorts += amount / entry_usd
                cost += side * amount / fx[..., None]
                filled += amount
                rate = None if tables is None else fits["long_rate" if side > 0 else "short_rate"]
                if tables is not None:
                    paid += rate * amount
                need += book(unit, k, amount, 1.0 / prep.leverage[0, cls.bucket], rate)
            pair_margin = zero.copy()
            for cls, unit, leg in zip(hedged, pairs, pair_legs):
                leg = leg * fits["pair"]
                longs += leg / entry_usd
                shorts += leg / entry_usd
                filled += 2 * leg
                if tables is not None:
                    paid += fits["pair_rate"] * 2 * leg
                need += book(unit, k, leg, 2.0 / prep.leverage[1, cls.bucket], None if tables is None else 2 * fits["pair_rate"])
                pair_margin += 2 * leg / hedged_leverage[cls.bucket]
            if gaps is not None:
                # This is the `gap_pair_share` stress. A share of the past week's margin accepted in hedged pairs is
                # held through the closure that starts now, at the maximum leverage, in orders that fit.
                start = gaps[3][:, k][..., None]
                wanted_leg = np.where(start, scenario.gap_pair_share * hedged_week / 2 * markets.max_leverage[None, :, None], 0.0)
                leg = wanted_leg * fits["pair"]
                longs += leg / entry_usd
                shorts += leg / entry_usd
                need += book(gaps[:3], k, leg, 2.0 * markets.margin_rate)
                out["desired"] += 2 * wanted_leg.sum(axis=1)
                out["refused_hedged"] += 2 * (wanted_leg - leg).sum(axis=1)
            hedged_week = hedged_week * week_decay + pair_margin

            # Churn pays the profit fee on its expected gain over its hold. Its mean open net notional takes the
            # hour's price move from the open, converted to USD at the FX index, and excludes a reopening gap.
            # Churners fund what they owe.
            #
            # A hedged churn class is a pair in two accounts, as `pair_units` settles it. Each account pays the
            # fee on its own positive realised PnL. The expected fee per pair is therefore 10% of both legs'
            # expected gains, which is 0.2 * N * gain for a leg of notional N and a symmetric return. `pair_exit`
            # charges the same amount after the fact, as `profit_fee` in `execution/validation.rs` does.
            churn_gain = gain_long * long_ok + gain_short * short_ok + gain_hedged
            accepted = {est: v[0] * long_ok + v[1] * short_ok + v[2] for est, v in churn_fees.items()}
            churn_fee = accounting.profit_fee(churn_gain) if fee_tables is None else accepted["fee"]
            if fee_tables is not None:
                for est, name in (("fee", "churn_fee"), ("central", "churn_fee_central"), ("gross", "churn_fee_gross")):
                    out[name] += accepted[est].sum(axis=1)
            fx_ratio = paths.fx[:, t] / paths.fx[:, t - 1] if t >= 1 else 1.0
            hour_ret = accounting.realised_pnl(1, paths.close[:, t] / paths.open[:, t], fx_ratio)
            churn_pnl = (open_long * long_ok - open_short * short_ok) * hour_ret[..., None]
            filled += churn_long * long_ok + churn_short * short_ok + churn_hedged
            # Every fill pays the market's spread, on the position's notional, at the open and at the close. With
            # `spread_bps`, both are charged at the open. With size bands, a position held an hour or more pays
            # its closing spread at its exit (`book`), and churn pays both spreads within the hour.
            if tables is None:
                spread_cash = 2 * spread[None, :, None] * filled
            else:
                churn_paid = fits["long_rate"] * churn_long * long_ok + fits["short_rate"] * churn_short * short_ok + fits["pair_rate"] * churn_hedged
                spread_cash = paid + 2 * churn_paid
            churn_cash = churn_fee - churn_pnl + spread_cash  # The cash that the house receives from churn.
            house += churn_cash
            out["spread_income"] += spread_cash.sum(axis=1)
            out["filled"] += filled.sum(axis=1)
            totals[:, :, FEE] += churn_fee
            totals[:, :, MINT] += churn_gain

            # The vault first receives the exit proceeds as idle balances. New margin and churn's dues are drawn from
            # the idle balances, and the rest is deposited. Withdrawals of what is left come next, then the queue.
            owed = churn_cash.sum(axis=1)
            idle += proceeds - np.minimum(owed, 0.0)
            need += np.maximum(owed, 0.0)
            draw = np.minimum(idle, need)
            idle -= draw
            vault += need - draw
            in_positions += need - np.maximum(owed, 0.0) - proceeds - exit_cash.sum(axis=1)
            out["deposits"] += need - draw
            from_exits = scenario.withdraw_on_exit * np.minimum(np.maximum(proceeds, 0.0), idle)
            rate = np.where(nav < 0, run_rate, calm_rate)
            request = from_exits + rate * (idle - from_exits)
            idle -= request
            paid = np.where(queue > 0, 0.0, np.minimum(vault, request))
            queue += request - paid
            vault -= paid
            settle_queue = np.minimum(queue, vault)
            queue -= settle_queue
            vault -= settle_queue
            out["withdrawn"] += paid + settle_queue
            out["queued"] |= queue > 1e-6
            out["max_queue"] = np.maximum(out["max_queue"], queue)
            identity_gap = max(identity_gap, float(np.abs(vault - (idle + in_positions + queue + house.sum(axis=1) + extra)).max()))

            exposure = (entry * fx)[..., None] * (longs - shorts)
            nav = (house - (exposure - fx[..., None] * cost)).sum(axis=1) + extra
            if scenario.sweep_epoch_h and (t + 1) % scenario.sweep_epoch_h == 0:
                payout = np.maximum(np.minimum(nav, house.sum(axis=1) + extra) - capital_floor, 0.0)
                extra -= payout
                vault -= payout
                nav -= payout
                out_distributed += payout
            if scenario.utilisation_stats:
                # The stress calibration reads the book that the hour leaves behind. That is the set of positions
                # outstanding until the next hour, after the hour's settlements and opens.
                util_cap = accounting.exposure_cap(nav[:, None, :], cap_bps, market_floors)
                util_bucket = np.where(
                    util_cap > 0,
                    np.clip((np.abs(exposure) / np.where(util_cap > 0, util_cap, 1.0) * 1e4 // 100).astype(int), 0, 100),
                    101,
                )
                u_market = np.arange(n_markets)[None, :, None]
                u_lane = np.arange(n_lanes)[None, None, :]
                u_batch = np.zeros(util_bucket.shape, dtype=int)
                open_now = np.broadcast_to(paths.is_open[:, t][:, :, None], util_bucket.shape)
                np.add.at(util_hist, (u_batch, util_bucket, u_market, u_lane), open_now.astype(float))
                np.add.at(util_expo, (u_batch, util_bucket, u_market, u_lane), np.abs(exposure) * open_now)
            newly = (nav < 0) & ~out["ever_negative"]
            out["first_negative_h"] = np.where(newly, t, out["first_negative_h"])
            out["ever_negative"] |= nav < 0
            started |= (np.abs(house).sum(axis=1) > 0) | (np.abs(exposure).sum(axis=1) > 0)
            out["min_nav"] = np.minimum(out["min_nav"], np.where(started, nav, np.inf))
            out["min_cash"] = np.minimum(out["min_cash"], np.where(started, house.sum(axis=1) + extra, np.inf))
            out["max_gross_exposure"] = np.maximum(out["max_gross_exposure"], np.abs(exposure).sum(axis=1))
            if t % 24 == 23:
                out["daily_nav"][:, :, t // 24] = nav

    for name, channel in (("fee", FEE), ("financing", FINANCING), ("bad_debt", BAD_DEBT), ("mint_basis", MINT)):
        out[name] = totals[:, :, channel].sum(axis=1)
    out["nav_end"] = nav
    out["distributed"] = out_distributed
    out["pnl_by_market"] = (house - (exposure - fx[..., None] * cost)).transpose(0, 2, 1)
    out["refused_by_market"] = refused_by_market.transpose(0, 2, 1)
    out["desired_by_market"] = np.broadcast_to(desired_by_market[:, None, :], (n_paths, n_lanes, n_markets)).copy()
    out["in_positions_end"] = in_positions
    out["identity_gap"] = np.array(identity_gap)
    if scenario.utilisation_stats:
        out["util_hist"] = util_hist
        out["util_expo"] = util_expo
    return out


def run_many(tasks: list[tuple], workers: int = 1) -> list[dict]:
    """Runs several tasks and returns one merged result for each.

    A task is a tuple of (scenario, markets, bars, flow, floors, total_floors) with an optional `capital`. The
    function splits each task into batches of paths. It runs every batch in one pool of `workers` processes, and
    in the calling process when `workers` is 1 or less. Each batch's seed is a function of the scenario's seed and the
    batch's index. The merged result joins the batches along the leading axis, except `identity_gap`, which takes the
    maximum.
    """
    jobs, owner = [], []
    for n, (scenario, markets, bars, flow, floors, total_floors, *capital) in enumerate(tasks):
        for i, start in enumerate(range(0, scenario.paths, scenario.batch_paths)):
            size = min(scenario.batch_paths, scenario.paths - start)
            jobs.append((scenario, markets, bars, flow, floors, total_floors, scenario.seed * 100_003 + i, size, *capital))
            owner.append(n)
    if workers > 1:
        from concurrent.futures import ProcessPoolExecutor

        with ProcessPoolExecutor(max_workers=workers) as pool:
            parts = list(pool.map(_run_job, jobs))
    else:
        parts = [_run_job(job) for job in jobs]
    results = []
    for n in range(len(tasks)):
        mine = [part for part, o in zip(parts, owner) if o == n]
        merged = {}
        for key in mine[0]:
            if key == "identity_gap":
                merged[key] = max(float(p[key]) for p in mine)
            else:
                merged[key] = np.concatenate([p[key] for p in mine], axis=0)
        results.append(merged)
    return results


def _run_job(job):
    return run_batch(*job)
