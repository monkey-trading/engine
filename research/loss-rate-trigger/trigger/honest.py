"""This module draws honest client flow position by position, and computes what each close realises against the house.

The cap study carries the flow of a live house-counterparty venue over by margin. It settles the flow hour by hour, in
cohorts. A loss-rate trigger reads the house's realised loss over one to sixty minutes, which hourly cohorts cannot
give. This module therefore draws the same flow as single positions on a path of 10-second bins (`paths.py`).

The flow is built as follows:

- Each flow class brings its share of the market's margin. A class is a kind, a hold class and a leverage bin. The
  class's leverage applies on the market's margin bands. The positions arrive at random over the market's open time.
- A position's notional comes from the size profile of its kind on the market's bands. The profile is counted by
  position, not by margin.
- A position's hold comes from a lognormal distribution with the class's measured mean hold and mean square-root hold.
- A position's side comes from the class's long share plus the market's hourly AR(1) deviation. The deviation leans on
  the last hour's return, as in the cap study.
- Hedged flow opens pairs. A pair has two accounts on opposite sides, with the same notional and hold. The pair ends
  when either leg is closed out.
- Every fill pays the market's size spread through its position-notional bands, on the slice that it opens or closes.
  This is the rule in protocol version `V52` and later.
- A position is closed out once its equity falls below half its margin, at the level that `closeout_buffer` sets. It loses at most
  its balance. A winning close pays the profit fee at its hold.

Each close's realised loss to the house is the client's realised profit and loss at the spread-adjusted fill prices,
less the fee that the client pays. The loss is positive when the house pays a winner, and negative when the house
collects from a loser. `net` is the sum of all these losses. `gross` is the sum of the positive ones only, which are the
house's payments to winners.

This module does not compute the trigger's reading over a window. `trigger/windows.py` does that."""

from dataclasses import dataclass

import numpy as np

from trigger.paths import BIN_S, BINS_PER_HOUR, Crossings, Path, next_open

CLOSEOUT_SHARE = 0.5  # The share of the margin below which an account is closed out. It matches `closeout_level_bps` of 5000.


@dataclass(frozen=True)
class FlowClass:
    kind: str  # Either "directional" or "hedged".
    notional_per_s: float  # The notional in US dollars opened each open second, with both legs of a pair counted.
    mu: float  # The location of the lognormal hold, in log-seconds.
    sigma: float  # The scale of the lognormal hold, as the standard deviation of its logarithm.
    min_hold_s: float  # The shortest hold in seconds.
    max_hold_s: float  # The longest hold in seconds.
    long_share: float  # The share of positions that are long.
    leverage: float  # The notional for each unit of margin, at this class's leverage on the market's bands.


@dataclass(frozen=True)
class Sizes:
    """A kind's distribution of position notionals, counted by position. The notional is log-uniform within each bin."""

    lo: np.ndarray
    hi: np.ndarray
    prob: np.ndarray

    @property
    def mean(self) -> float:
        return float((self.prob * (self.hi - self.lo) / np.log(self.hi / self.lo)).sum())

    def draw(self, rng: np.random.Generator, n: int) -> np.ndarray:
        i = rng.choice(len(self.prob), size=n, p=self.prob)
        return np.exp(rng.uniform(np.log(self.lo[i]), np.log(self.hi[i])))


@dataclass(frozen=True)
class MarketFlow:
    symbol: str
    margin_tiers: list  # The genesis's margin bands, as [{"up_to": USD, "bps": ...}, ..., {"bps": ...}].
    spread_tiers: list  # The size-spread bands, as [(up_to USD or inf, rate as a fraction), ...].
    classes: tuple
    sizes: dict  # Maps each kind to its `Sizes`.
    closeout_tiers: list | None = None  # The market's own bands, which close-outs read whenever a run sets a discount, even a discount of zero. When it is `None`, close-outs use half the balance.


def lognormal_hold(mean_h: float, mean_sqrt_h: float) -> tuple[float, float]:
    """Returns `mu` and `sigma`, in log-seconds, of a lognormal distribution.

    The distribution's mean and mean square root are the class's."""
    m1, mh = np.log(mean_h * 3600.0), np.log(mean_sqrt_h * 60.0)  # The square root of 3600 seconds is 60.
    s2 = max(4.0 * (m1 - 2.0 * mh), 0.0)
    return float(m1 - s2 / 2.0), float(np.sqrt(s2))


def staircase(notional, tiers: list) -> np.ndarray:
    """Returns the size spread that a fill of `notional` pays, as a share of the notional.

    The bands in `tiers` start from zero. Each slice of the notional pays the rate of its band (`spread_staircase`)."""
    notional = np.asarray(notional, dtype=float)
    cost = np.zeros_like(notional)
    lo = 0.0
    for up_to, rate in tiers:
        cost += np.clip(notional - lo, 0.0, up_to - lo) * rate
        lo = up_to
    return cost / np.maximum(notional, 1e-12)


def margin_for(notional, margin_tiers: list) -> np.ndarray:
    """Returns the margin that `notional` needs under the bands. Each slice of the notional is charged at the rate of its band."""
    tiers = [(float(t.get("up_to", np.inf)), t["bps"] / 1e4) for t in margin_tiers]
    return staircase(notional, tiers) * np.asarray(notional, dtype=float)


def count_sizes(bounds: np.ndarray, shares: np.ndarray, margin_tiers: list) -> Sizes:
    """Returns a size profile counted by position, from the cap study's profile, which is weighted by margin.

    Each bin's weight is its margin share divided by the margin that its typical position needs. The typical position
    has the geometric mean of the bin's limits as its notional."""
    lo, hi = bounds[:-1], bounds[1:]
    margin_share = np.diff(shares)
    keep = (margin_share > 0) & (hi > lo)
    lo, hi, margin_share = lo[keep], hi[keep], margin_share[keep]
    weight = margin_share / margin_for(np.sqrt(lo * hi), margin_tiers)
    return Sizes(lo=lo, hi=hi, prob=weight / weight.sum())


@dataclass
class Closes:
    """The realised loss to the house in each bin. The fields also hold the open exposure and quantity, and the bad debt."""

    net: np.ndarray
    gross: np.ndarray
    exposure: np.ndarray  # The change in the house's open notional in each bin, at entry prices.
    qty: np.ndarray  # The change in the house's open quantity in each bin, in units of the path's price.
    bad: np.ndarray  # The bad debt in each bin, which is the losses past the account's balance that the house bears.

    @classmethod
    def empty(cls, bins: int) -> "Closes":
        return cls(*(np.zeros(bins) for _ in range(5)))

    def unrealised(self, x: np.ndarray) -> np.ndarray:
        """Returns the house's unrealised profit and loss on open client positions at each bin's price."""
        return np.cumsum(self.qty) * np.exp(x) - np.cumsum(self.exposure)

    def marked(self, x: np.ndarray) -> np.ndarray:
        """Returns the house's loss in each bin, marked to market. It is the realised loss less the change in unrealised profit and loss."""
        return self.net - np.diff(self.unrealised(x), prepend=0.0)


def closeout_buffer(balance: np.ndarray, notional: np.ndarray, mf: MarketFlow) -> np.ndarray:
    """Returns the adverse move that takes an account's equity down to its close-out level.

    The move is a share of the notional, and it is measured before the spread. When `closeout_tiers` is set, the
    close-out level is half of the requirement on the market's own bands, and the buffer is the balance less that level.
    For a discounted account whose balance is its discounted margin, the buffer is smaller than half of the balance. When
    `closeout_tiers` is `None`, the buffer is half of the balance."""
    if mf.closeout_tiers is None:
        return CLOSEOUT_SHARE * balance / notional
    return (balance - CLOSEOUT_SHARE * margin_for(notional, mf.closeout_tiers)) / notional


def settle(path: Path, cross: Crossings, opened: np.ndarray, hold_bins: np.ndarray, notional: np.ndarray, side: np.ndarray,
           mf: MarketFlow, leverage: np.ndarray, fee_fn, opens_next: np.ndarray):
    """Settles the directional positions that close on the path.

    The result is a tuple of six arrays, one value for each position that closes:

    - the open bin;
    - the close bin;
    - the client's quantity, in units of the path's price;
    - the client's notional, signed by side;
    - the house's realised loss at the close;
    - the bad debt."""
    n = path.bins
    planned = opens_next[np.minimum(opened + hold_bins, n - 1)]
    on_path = (opened + hold_bins < n) & (planned < n)
    opened, planned, notional, side, leverage = opened[on_path], planned[on_path], notional[on_path], side[on_path], leverage[on_path]
    spread = staircase(notional, mf.spread_tiers)
    balance = np.maximum(margin_for(notional, mf.margin_tiers), notional / leverage)
    adverse = np.maximum(closeout_buffer(balance, notional, mf) - spread, 1e-6)
    x0 = path.x[opened]
    long = side > 0
    level = np.where(long, x0 + np.log1p(-np.minimum(adverse, 0.999)), x0 + np.log1p(adverse))
    hit = cross.first(opened, planned, level, long)
    closed = np.where(hit >= 0, hit, planned)
    raw = side * notional * np.expm1(path.x[closed] - x0) - 2 * spread * notional
    pnl = np.maximum(raw, -balance)
    fee = fee_fn((closed - opened) * BIN_S) * np.maximum(pnl, 0.0)
    return opened, closed, notional * side * np.exp(-x0), notional * side, pnl - fee, pnl - raw


def settle_pairs(path: Path, cross: Crossings, opened: np.ndarray, hold_bins: np.ndarray, notional: np.ndarray, mf: MarketFlow,
                 leverage: np.ndarray, fee_fn, opens_next: np.ndarray):
    """Settles the hedged pairs that close on the path.

    The result is a tuple of four arrays, one value for each pair that closes:

    - the close bin;
    - the house's loss on the long leg;
    - the house's loss on the short leg;
    - the bad debt."""
    n = path.bins
    planned = opens_next[np.minimum(opened + hold_bins, n - 1)]
    on_path = (opened + hold_bins < n) & (planned < n)
    opened, planned, notional, leverage = opened[on_path], planned[on_path], notional[on_path], leverage[on_path]
    spread = staircase(notional, mf.spread_tiers)
    balance = np.maximum(margin_for(notional, mf.margin_tiers), notional / leverage)
    adverse = np.maximum(closeout_buffer(balance, notional, mf) - spread, 1e-6)
    x0 = path.x[opened]
    big = np.iinfo(np.int64).max
    hit_long = cross.first(opened, planned, x0 + np.log1p(-np.minimum(adverse, 0.999)), np.ones(len(opened), dtype=bool))
    hit_short = cross.first(opened, planned, x0 + np.log1p(adverse), np.zeros(len(opened), dtype=bool))
    first = np.minimum(np.where(hit_long >= 0, hit_long, big), np.where(hit_short >= 0, hit_short, big))
    closed = np.where(first < big, first, planned)
    move = np.expm1(path.x[closed] - x0)
    fee_share = fee_fn((closed - opened) * BIN_S)
    legs, bad = [], 0.0
    for side in (1.0, -1.0):
        raw = side * notional * move - 2 * spread * notional
        pnl = np.maximum(raw, -balance)
        legs.append(pnl - fee_share * np.maximum(pnl, 0.0))
        bad = bad + pnl - raw
    return closed, legs[0], legs[1], bad


def deviation(returns: np.ndarray, ar1: float, slope: float, resid_sd: float, rng: np.random.Generator) -> np.ndarray:
    """Returns the market's deviation of the long share in each hour. The deviation is AR(1) and leans on the last hour's log return."""
    dev = np.zeros(len(returns))
    eps = rng.standard_normal(len(returns)) * resid_sd
    for t in range(1, len(returns)):
        dev[t] = ar1 * dev[t - 1] + slope * returns[t - 1] + eps[t]
    return dev


def simulate(path: Path, mf: MarketFlow, dev: np.ndarray, fee_fn, rng: np.random.Generator, chunk_hours: int = 168) -> Closes:
    """Settles every honest position that opens on `path`, and returns a `Closes` that holds the house's realised loss in each bin, with the open exposure and quantity, and the bad debt."""
    n = path.bins
    out = Closes.empty(n)
    cross = Crossings(path)
    opens_next = next_open(path.is_open)
    for c0 in range(0, n, chunk_hours * BINS_PER_HOUR):
        c1 = min(n, c0 + chunk_hours * BINS_PER_HOUR)
        open_bins = np.flatnonzero(path.is_open[c0:c1]) + c0
        if len(open_bins) == 0:
            continue
        for cls in mf.classes:
            sizes = mf.sizes[cls.kind]
            legs = 2 if cls.kind == "hedged" else 1
            rate = cls.notional_per_s * BIN_S / (legs * sizes.mean)
            counts = rng.poisson(rate, size=len(open_bins))
            opened = np.repeat(open_bins, counts)
            if len(opened) == 0:
                continue
            notional = sizes.draw(rng, len(opened))
            hold = np.clip(np.exp(rng.normal(cls.mu, cls.sigma, len(opened))), cls.min_hold_s, cls.max_hold_s)
            hold_bins = np.maximum(1, np.rint(hold / BIN_S).astype(np.int64))
            leverage = np.full(len(opened), cls.leverage)
            if cls.kind == "hedged":
                closed, long_leg, short_leg, bad = settle_pairs(path, cross, opened, hold_bins, notional, mf, leverage, fee_fn, opens_next)
                out.net += np.bincount(closed, weights=long_leg + short_leg, minlength=n)
                out.bad += np.bincount(closed, weights=bad, minlength=n)
                out.gross += np.bincount(closed, weights=np.maximum(long_leg, 0) + np.maximum(short_leg, 0), minlength=n)
            else:
                share = np.clip(cls.long_share + dev[opened // BINS_PER_HOUR], 0.0, 1.0)
                side = np.where(rng.random(len(opened)) < share, 1.0, -1.0)
                start, closed, units, client, loss, bad = settle(path, cross, opened, hold_bins, notional, side, mf, leverage, fee_fn, opens_next)
                out.net += np.bincount(closed, weights=loss, minlength=n)
                out.bad += np.bincount(closed, weights=bad, minlength=n)
                out.gross += np.bincount(closed, weights=np.maximum(loss, 0.0), minlength=n)
                # The house holds the other side of each client position while the position is open.
                out.exposure += np.bincount(start, weights=-client, minlength=n) - np.bincount(closed, weights=-client, minlength=n)
                out.qty += np.bincount(start, weights=-units, minlength=n) - np.bincount(closed, weights=-units, minlength=n)
    return out
