"""A Monte Carlo of a false checkpoint racing its watchers, to size the challenge window and the withdrawal cap.

An attacker that holds the signer's key posts a false checkpoint at time `t0`. The attacker withdraws against it as
soon as the vault allows. The vault allows nothing before `t0 + window`. It then allows up to `cap` of the vault's
USDC while the checkpoint is younger than a day, and everything after that. The first challenge or proof that
lands on chain holds the checkpoint, and the attacker takes nothing more after it.

Each watcher lands a challenge at the first moment that it can see the chain and post to it. That moment comes
after the watcher's detection and posting delay. It also comes after the watcher has replayed what it missed
while it was blind.

A watcher is blind in three cases. The first is while its host is down. The second is while every chain provider
that it reads and posts through is down. The third applies to a price fault only. In that case, the market data that
every watcher checks against is down. A watcher sees a checkpoint after its poll interval and the stream's lag. Its
challenge lands after an inclusion delay, which congestion lengthens.

Nobody can post while Arbitrum's sequencer is down. Blocks resume with a timestamp past the gap. A window that
ends inside a sequencer outage therefore ends before any challenge can land, and the simulation takes the
attacker's withdrawal to win the first block.

Each kind of outage starts at Poisson-distributed times over a long horizon, with durations drawn from a
distribution, and outages of one kind that overlap are merged (`Outages.intervals`).

A random attack time is drawn uniformly over the horizon less its last two days. The simulation draws twice as many
times as the number of attacks, drops the times at which the sequencer is down, and keeps the first `attacks` of
the rest. There may therefore be fewer attacks than requested. For an attacker that watches the providers' status
pages, each attack instead starts at the start of a provider outage that is not in a sequencer outage. An attacker
that times attacks to a shared market-data outage, the `data_outage` timing, starts each attack at the start of
that outage in the same way.

This module does not choose the window or the cap. `run.py` runs the simulation for each candidate and reports the
results.
"""

import bisect
from dataclasses import dataclass

import numpy as np

YEAR_S = 365 * 86400
DAY_S = 86400

# The durations of Arbitrum One's sequencer outages on record, in hours. There are four, in the 4.3 years from
# August 2021 to December 2025. The first was on 2021-09-14 and lasted about 45 minutes. The second was in January
# 2022 and lasted about seven hours, because of a hardware failure. The third was in June 2023 and lasted about two
# hours. The fourth was on 2023-12-15 and lasted two to three hours.
SEQUENCER_OUTAGES_H = (0.75, 7.0, 2.0, 2.5)
SEQUENCER_RATE_PER_YEAR = 4 / 4.3


@dataclass(frozen=True)
class Outages:
    """A source of outages that arrive at `rate_per_year`, each lasting a draw from `durations_s`.

    `durations_s` is a function that takes a random generator and a count, and returns that many durations in
    seconds.
    """

    rate_per_year: float
    durations_s: object  # callable(rng, n) -> array of seconds

    def intervals(self, rng, horizon_s: float) -> list[tuple[float, float]]:
        """Returns the outage intervals, as merged (start, end) seconds, that start within `horizon_s`."""
        n = rng.poisson(self.rate_per_year * horizon_s / YEAR_S)
        starts = np.sort(rng.uniform(0, horizon_s, n))
        return merge(list(zip(starts, starts + self.durations_s(rng, n))))


def lognormal(median_s: float, sigma: float):
    """Returns a sampler of log-normal durations with the given median in seconds and log-scale `sigma`."""
    return lambda rng, n: median_s * np.exp(sigma * rng.standard_normal(n))


def mixture(parts):
    """Returns a sampler that draws from the samplers in `parts`.

    Each element of `parts` is a (share, sampler) pair. A sampler is drawn in proportion to its share.
    """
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
    """Returns a sampler that draws uniformly from the recorded durations in `values_s`."""
    return lambda rng, n: rng.choice(np.asarray(values_s, dtype=float), size=n)


SEQUENCER = Outages(SEQUENCER_RATE_PER_YEAR, empirical([h * 3600 for h in SEQUENCER_OUTAGES_H]))
# A chain provider's own outages. This is an estimate of four a year, with a median of 30 minutes, and the longest
# lasting some hours.
PROVIDER = Outages(4.0, lognormal(1800, 1.0))
# A watcher's host. This is an estimate of a fault a month. Four in five faults restart within minutes, with a
# median of 5 minutes. One in five needs a person, with a median of four hours.
HOST = Outages(12.0, mixture([(0.8, lognormal(300, 0.7)), (0.2, lognormal(4 * 3600, 0.8))]))
# Arbitrum congestion that slows inclusion without stopping it. This is an estimate of a dozen episodes a year, with
# a median of one hour.
CONGESTION = Outages(12.0, lognormal(3600, 1.0))
# A market-data source that every watcher checks a price against. This is an estimate of an outage a month, with a
# median of 20 minutes.
DATA = Outages(12.0, lognormal(1200, 1.0))


def merge(intervals):
    """Returns the intervals sorted, with overlapping and touching intervals joined."""
    out = []
    for start, end in sorted(intervals):
        if out and start <= out[-1][1]:
            out[-1] = (out[-1][0], max(out[-1][1], end))
        else:
            out.append((float(start), float(end)))
    return out


def intersect(a, b):
    """Returns the intervals that lie in both `a` and `b`, which are each sorted and disjoint."""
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
    """A sorted, disjoint set of down intervals, with queries about when the set is up or down."""

    def __init__(self, intervals):
        self.intervals = merge(intervals)
        self.starts = [s for s, _ in self.intervals]

    def up_from(self, t: float) -> float:
        """Returns the first moment at or after `t` when the set is up."""
        i = bisect.bisect_right(self.starts, t) - 1
        if i >= 0 and self.intervals[i][1] > t:
            return self.intervals[i][1]
        return t

    def down_at(self, t: float) -> bool:
        """Returns whether the set is down at `t`."""
        return self.up_from(t) > t

    def first_down_in(self, a: float, b: float) -> float | None:
        """Returns the first moment in [a, b] when the set is down, or None when it is up throughout."""
        i = bisect.bisect_right(self.starts, a) - 1
        if i >= 0 and self.intervals[i][1] > a:
            return a
        if i + 1 < len(self.starts) and self.starts[i + 1] <= b:
            return self.starts[i + 1]
        return None

    def down_since(self, t: float) -> float:
        """Returns when the outage that covers `t` began, or `t` itself while the set is up."""
        i = bisect.bisect_right(self.starts, t) - 1
        if i >= 0 and self.intervals[i][1] > t:
            return self.intervals[i][0]
        return t


@dataclass(frozen=True)
class Watcher:
    """One watcher, described by the chain providers that it uses."""

    providers: tuple[int, ...]  # indices into the provider pool, read with failover


@dataclass(frozen=True)
class Setup:
    """The settings of one simulation.

    The settings are the watchers, and the delays and outages that they face.

    Times are in seconds. The delays `stream_s`, `post_s` and `congested_post_s` are log-normal. Each is the median,
    and the field that follows it (`stream_sigma`, `post_sigma` or `congested_post_sigma`) is the log-scale.
    """

    watchers: tuple[Watcher, ...]
    providers: int
    poll_s: float = 15.0  # A watcher reads the vault's new checkpoints at most this often. The wait is uniform.
    stream_s: float = 1.0  # The median lag of the signed stream, or of the archive's tail, behind the checkpoint.
    stream_sigma: float = 1.0
    grace_s: float = 0.0  # An availability challenge waits this long for the range to be served.
    post_s: float = 2.0  # The median time to sign the challenge and have it included on Arbitrum.
    post_sigma: float = 0.7
    congested_post_s: float = 60.0  # The median time to have the challenge included during congestion.
    congested_post_sigma: float = 1.0
    commands_per_s: float = 87.0  # The log's rate, in commands a second. A blind watcher replays these to catch up.
    replay_per_s: float = 5000.0  # The watcher's replay rate at launch scale, in commands a second.
    host: Outages = HOST
    provider: Outages = PROVIDER
    sequencer: Outages = SEQUENCER
    congestion: Outages = CONGESTION
    # For a price fault, the market data that a watcher checks quotes against. With `data_shared` true, all watchers
    # share one source, and an outage of it blinds them all at once. With `data_shared` false, each watcher has a data
    # path of its own.
    data: Outages | None = None
    data_shared: bool = True


def provider_setups(n: int, kind: str) -> tuple[tuple[Watcher, ...], int]:
    """Returns the watchers for `n` watchers, and the number of providers in the pool, for a kind of provider setup.

    Raises `ValueError` for a kind that is not one of the three below.

    The kinds are as follows.
    - `independent`: each watcher uses a provider of its own.
    - `shared`: every watcher uses one provider.
    - `failover`: each watcher uses three providers of a pool of five, chosen in turn so that pairs overlap.
    """
    if kind == "independent":
        return tuple(Watcher((i,)) for i in range(n)), n
    if kind == "shared":
        return tuple(Watcher((0,)) for _ in range(n)), 1
    if kind == "failover":
        return tuple(Watcher(tuple((i + k) % 5 for k in range(3))) for i in range(n)), 5
    raise ValueError(kind)


def simulate(setup: Setup, windows_s, horizon_years: float, attacks: int, seed: int, timing: str = "random"):
    """Returns each attack's earliest landing, in seconds after the false checkpoint.

    The landings do not depend on the window, and the function never reads `windows_s`. A caller applies `take`
    with each window to the same landings. The `timing` is `random`, `provider_outage` or `data_outage`, and it
    sets when the attacks start. `data_outage` needs a shared data source.

    Raises `ValueError` for a `timing` that is not one of the three, and for `data_outage` without a shared data
    source.

    Returns (landings, attack times).
    """
    # Each source of outages, and each watcher's delays, draws from a random stream of its own. Settings that differ
    # in their watchers, providers or data paths therefore see the same sequencer, the same hosts and the same
    # attacks, so their rare misses are comparable.
    def stream(*kind):
        return np.random.default_rng([seed, *kind])

    horizon = horizon_years * YEAR_S
    sequencer = Down(setup.sequencer.intervals(stream(2), horizon))
    providers = [setup.provider.intervals(stream(3, i), horizon) for i in range(setup.providers)]
    shared = setup.data.intervals(stream(4), horizon) if setup.data else []
    blind = []
    for i, w in enumerate(setup.watchers):
        all_out = providers[w.providers[0]]
        for p in w.providers[1:]:
            all_out = intersect(all_out, providers[p])
        data = shared if setup.data_shared else (setup.data.intervals(stream(5, i), horizon) if setup.data else [])
        blind.append(Down(setup.host.intervals(stream(6, i), horizon) + all_out + data))
    if timing == "random":
        times = stream(1).uniform(0, horizon - 2 * DAY_S, attacks * 2)
        times = [t for t in times if not sequencer.down_at(t)][:attacks]
    elif timing == "provider_outage":
        starts = sorted(s for p in providers for s, _ in p if s < horizon - 2 * DAY_S)
        times = [s for s in starts if not sequencer.down_at(s)]
    elif timing == "data_outage":
        if not (setup.data and setup.data_shared):
            raise ValueError("an attack timed to a data outage needs the shared data source")
        times = [s for s, _ in shared if s < horizon - 2 * DAY_S and not sequencer.down_at(s)]
    else:
        raise ValueError(timing)
    congestion = Down(setup.congestion.intervals(stream(7), horizon))
    delays = []
    for i in range(len(setup.watchers)):
        rng = stream(8, i)
        detect = rng.uniform(0, setup.poll_s, len(times)) + setup.stream_s * np.exp(
            setup.stream_sigma * rng.standard_normal(len(times)))
        post = setup.post_s * np.exp(setup.post_sigma * rng.standard_normal(len(times)))
        jammed = setup.congested_post_s * np.exp(setup.congested_post_sigma * rng.standard_normal(len(times)))
        delays.append((detect, post, jammed))
    landings = np.empty(len(times))
    for k, t0 in enumerate(times):
        best = min(ready_at(b, t0, setup, delays[i][0][k], delays[i][1][k], delays[i][2][k], congestion)
                   for i, b in enumerate(blind))
        landings[k] = sequencer.up_from(best) - t0
    return landings, np.array(times)


def ready_at(blind: Down, t0: float, setup: Setup, detect_s: float, post_s: float, jammed_post_s: float,
             congestion: Down) -> float:
    """Returns the time at which a watcher lands its challenge of a checkpoint posted at `t0`.

    A watcher that is blind at `t0` first replays the log, from when it went blind to the checkpoint's seq, at its
    replay rate. It then detects the checkpoint, after `detect_s` and the grace. It then posts, taking
    `jammed_post_s` in place of `post_s` if Arbitrum is congested when it posts.

    A watcher that is blind again before it lands waits for its next up moment. If it was blinded during the
    replay, it keeps what it has replayed and replays the rest. If it was blinded after the replay, it has read past
    the checkpoint, so it only detects and posts again. After 50 such interruptions, the function returns the last
    estimate without checking it.
    """
    up = blind.up_from(t0)
    remaining = (t0 - blind.down_since(t0)) * setup.commands_per_s / setup.replay_per_s
    ready = up
    for _ in range(50):
        start = up + remaining
        posting = start + detect_s + setup.grace_s
        ready = posting + (jammed_post_s if congestion.down_at(posting) else post_s)
        down = blind.first_down_in(up, ready)
        if down is None:
            return ready
        remaining = max(remaining - (down - up), 0.0)
        up = blind.up_from(down)
    return ready


def take(landings, window_s: float, cap: float, vault: float) -> np.ndarray:
    """Returns what the attacker takes for each attack, given each attack's landing in seconds after the checkpoint.

    The attacker takes nothing before the window ends. It takes `cap` of the vault from then until the checkpoint
    is a day old, and the whole vault after that.
    """
    out = np.zeros_like(landings)
    out[(landings >= window_s) & (landings < DAY_S)] = cap * vault
    out[landings >= max(window_s, DAY_S)] = vault
    return out


def honest_delays(daily_withdrawals, vault: float, cap: float) -> dict:
    """Returns how much of the honest withdrawals waits a day under the cap.

    Each day's withdrawals beyond `cap` of the vault are paid only against a checkpoint that is a day old. The
    result has the share of days on which the cap limits withdrawals (`days_bound`) and the share of withdrawn
    dollars that wait (`dollars_waiting`).
    """
    w = np.asarray(daily_withdrawals, dtype=float)
    over = np.maximum(w - cap * vault, 0.0)
    return {"days_bound": float((over > 0).mean()), "dollars_waiting": float(over.sum() / w.sum())}
