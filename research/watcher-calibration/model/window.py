"""The challenge window and the cap: a Monte Carlo of a false checkpoint racing its watchers.

An attacker holding the signer's key posts a false checkpoint at `t0` and withdraws against it as soon as the vault
allows (#1668): nothing before `t0 + window`, then up to `cap` of the vault's USDC while the checkpoint is younger
than a day, then everything. The first challenge or proof that lands on chain holds the checkpoint, after which the
attacker takes nothing more. Each watcher lands one at its first moment of being able to see the chain and post to
it, after its detection and posting delay, and after replaying what it missed while it was blind.

A watcher is blind while its host is down or every chain provider it reads and posts through is down. Nobody can
post while Arbitrum's sequencer is down; blocks resume with a timestamp past the gap, so a window that ends inside
a sequencer outage ends before any challenge can land, and the attacker's withdrawal is taken to win the first
block. Outages are alternating renewal processes over a long horizon; each attack time is drawn uniformly over the
times the sequencer is up, or, for an attacker that watches the providers' status pages, at the start of a provider
outage.
"""

import bisect
from dataclasses import dataclass, field

import numpy as np

YEAR_S = 365 * 86400
DAY_S = 86400

# Arbitrum One's sequencer outages on record: 2021-09-14 (about 45 minutes), January 2022 (about seven hours, a
# hardware failure), June 2023 (about two hours) and 2023-12-15 (two to three hours), four in the 4.3 years from
# August 2021 to December 2025.
SEQUENCER_OUTAGES_H = (0.75, 7.0, 2.0, 2.5)
SEQUENCER_RATE_PER_YEAR = 4 / 4.3


@dataclass(frozen=True)
class Outages:
    """An alternating renewal process: outages arrive at `rate_per_year`, each lasting a draw from `durations_s`."""

    rate_per_year: float
    durations_s: object  # callable(rng, n) -> array of seconds

    def intervals(self, rng, horizon_s: float) -> list[tuple[float, float]]:
        n = rng.poisson(self.rate_per_year * horizon_s / YEAR_S)
        starts = np.sort(rng.uniform(0, horizon_s, n))
        return merge(list(zip(starts, starts + self.durations_s(rng, n))))


def lognormal(median_s: float, sigma: float):
    return lambda rng, n: median_s * np.exp(sigma * rng.standard_normal(n))


def mixture(parts):
    """Draws from each `(share, sampler)` in proportion."""
    def draw(rng, n):
        shares = np.array([p for p, _ in parts])
        which = rng.choice(len(parts), size=n, p=shares / shares.sum())
        out = np.empty(n)
        for i, (_, sampler) in enumerate(parts):
            k = int((which == i).sum())
            out[which == i] = sampler(rng, k)
        return out
    return draw


def empirical(values_s):
    return lambda rng, n: rng.choice(np.asarray(values_s, dtype=float), size=n)


SEQUENCER = Outages(SEQUENCER_RATE_PER_YEAR, empirical([h * 3600 for h in SEQUENCER_OUTAGES_H]))
# A chain provider's own outages, *estimate*: four a year of a median 30 minutes, the longest some hours.
PROVIDER = Outages(4.0, lognormal(1800, 1.0))
# A watcher's host, *estimate*: a fault a month, most restarting within minutes, one in five needing a person, a
# median of four hours.
HOST = Outages(12.0, mixture([(0.8, lognormal(300, 0.7)), (0.2, lognormal(4 * 3600, 0.8))]))


def merge(intervals):
    out = []
    for start, end in sorted(intervals):
        if out and start <= out[-1][1]:
            out[-1] = (out[-1][0], max(out[-1][1], end))
        else:
            out.append((float(start), float(end)))
    return out


def intersect(a, b):
    out, i, j = [], 0, 0
    while i < len(a) and j < len(b):
        start, end = max(a[i][0], b[j][0]), min(a[i][1], b[j][1])
        if start < end:
            out.append((start, end))
        if a[i][1] < b[j][1]:
            i += 1
        else:
            j += 1
    return out


class Down:
    """A sorted, disjoint set of down intervals, and the first up moment at or after a time."""

    def __init__(self, intervals):
        self.intervals = merge(intervals)
        self.starts = [s for s, _ in self.intervals]

    def up_from(self, t: float) -> float:
        i = bisect.bisect_right(self.starts, t) - 1
        if i >= 0 and self.intervals[i][1] > t:
            return self.intervals[i][1]
        return t

    def down_at(self, t: float) -> bool:
        return self.up_from(t) > t


@dataclass(frozen=True)
class Watcher:
    providers: tuple[int, ...]  # indices into the provider pool, read with failover


@dataclass(frozen=True)
class Setup:
    watchers: tuple[Watcher, ...]
    providers: int
    detect_s: float = 15.0  # the poll that sees the posted checkpoint, and the check against the watcher's own replay
    grace_s: float = 0.0  # an availability challenge waits this long for the range to be served
    post_s: float = 5.0  # signing and inclusion of the challenge on Arbitrum
    commands_per_s: float = 87.0  # the log's rate, which a blind watcher replays to catch up
    replay_per_s: float = 5000.0  # the watcher's replay rate at launch scale
    host: Outages = HOST
    provider: Outages = PROVIDER
    sequencer: Outages = SEQUENCER
    extra_down: tuple = field(default_factory=tuple)


def provider_setups(n: int, kind: str) -> tuple[tuple[Watcher, ...], int]:
    """`independent`: each watcher on providers of its own; `shared`: every watcher on one provider; `failover`:
    each on three providers of a pool of five, chosen in turn so that pairs overlap."""
    if kind == "independent":
        return tuple(Watcher((i,)) for i in range(n)), n
    if kind == "shared":
        return tuple(Watcher((0,)) for _ in range(n)), 1
    if kind == "failover":
        return tuple(Watcher(tuple((i + k) % 5 for k in range(3))) for i in range(n)), 5
    raise ValueError(kind)


def simulate(setup: Setup, windows_s, horizon_years: float, attacks: int, seed: int, timing: str = "random"):
    """Each attack's earliest landing, as seconds after the false checkpoint, over the same outages for every window.

    Returns (landings, attack times). A landing of `inf` never happens within the horizon."""
    rng = np.random.default_rng(seed)
    horizon = horizon_years * YEAR_S
    sequencer = Down(setup.sequencer.intervals(rng, horizon))
    providers = [setup.provider.intervals(rng, horizon) for _ in range(setup.providers)]
    blind = []
    for w in setup.watchers:
        all_out = providers[w.providers[0]]
        for p in w.providers[1:]:
            all_out = intersect(all_out, providers[p])
        blind.append(Down(setup.host.intervals(rng, horizon) + all_out))
    if timing == "random":
        times = rng.uniform(0, horizon - 2 * DAY_S, attacks * 2)
        times = [t for t in times if not sequencer.down_at(t)][:attacks]
    elif timing == "provider_outage":
        starts = sorted(s for p in providers for s, _ in p if s < horizon - 2 * DAY_S)
        times = [s for s in starts if not sequencer.down_at(s)]
    else:
        raise ValueError(timing)
    landings = np.empty(len(times))
    lag = setup.detect_s + setup.grace_s + setup.post_s
    catch_rate = max(setup.replay_per_s - setup.commands_per_s, 1e-9)
    for k, t0 in enumerate(times):
        best = np.inf
        for b in blind:
            up = b.up_from(t0)
            missed = up - t0
            # The log a blind watcher missed is replayed, at its rate less the log's own, before it can judge.
            ready = up + missed * setup.commands_per_s / catch_rate + lag
            # A watcher that went blind again before it was ready waits for its next up moment.
            for _ in range(20):
                again = b.up_from(ready - lag)
                if again <= ready - lag:
                    break
                ready = again + lag
            best = min(best, ready)
        landed = sequencer.up_from(best)
        landings[k] = landed - t0
    return landings, np.array(times)


def take(landings, window_s: float, cap: float, vault: float) -> np.ndarray:
    """What the attacker takes, given each attack's landing in seconds after the false checkpoint: nothing before
    the window, the cap while the checkpoint is younger than a day, and everything once it is a day old."""
    out = np.zeros_like(landings)
    out[(landings >= window_s) & (landings < DAY_S)] = cap * vault
    out[landings >= max(window_s, DAY_S)] = vault
    return out


def honest_delays(daily_withdrawals, vault: float, cap: float) -> dict:
    """How much of honest withdrawals waits a day under the cap: each day's withdrawals past `cap` of the vault are
    paid only against a checkpoint a day old. Returns the share of days the cap binds and of dollars that wait."""
    w = np.asarray(daily_withdrawals, dtype=float)
    over = np.maximum(w - cap * vault, 0.0)
    return {"days_bound": float((over > 0).mean()), "dollars_waiting": float(over.sum() / w.sum())}
