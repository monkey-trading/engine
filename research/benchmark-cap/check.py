"""Replays each benchmark's published rates through the engine's cap and writes the results.

The engine rejects a signed benchmark rate that moves more than 300 basis points a day from the last rate
that it applied. This script answers whether that cap would ever have rejected a rate that a publisher
actually published. It applies the cap to each file in `fixtures/` in date order and writes `results/refused.csv`,
which lists every rate the cap rejects, and `results/summary.md`, which holds the study's figures.

The script reimplements `engine_core::benchmark::split_by_cap` in Python for rates taken in date order. The
engine also measures each rate from the next applied rate after its date, and it rejects a different rate for a
date that has an applied rate. Neither case arises when rates arrive in date order, so the script checks only the
last applied rate.

The engine's test `crates/core/tests/benchmark_cap_history.rs` requires the engine to reject exactly the rates
in `results/refused.csv`, so the two implementations must agree.

The script does not download or parse publisher files. `fetch.py` downloads them, and `derive.py` reduces them to
`fixtures/`.
"""

import csv
from datetime import date
from decimal import Decimal
from pathlib import Path

HERE = Path(__file__).resolve().parent
FIXTURES = HERE / "fixtures"
RESULTS = HERE / "results"
BENCHMARKS = ["sofr", "estr", "sonia", "aonia", "tona"]
CAP_BPS_PER_DAY = Decimal(300)


def load(name):
    """Returns the benchmark's `(date, rate)` observations from its fixture, in the fixture's date order.

    Each rate is a `Decimal` percent a year.
    """
    with open(FIXTURES / f"{name}.csv", newline="") as file:
        return [(date.fromisoformat(day), Decimal(rate)) for day, rate in csv.reader(file)]


def replay(observations):
    """Applies the cap to a benchmark's observations in date order and returns the rates it rejects.

    The first observation is applied without a check. The engine measures a benchmark's first rate from its
    undated rate when it has one. The engine's test has none, so the engine bounds the first rate only to within
    100% a year in either direction. Every published rate is inside that range.

    The cap measures each later rate from the last applied rate. The allowed move is 300 basis points multiplied by
    the calendar days between the two dates.

    A rejected rate is not applied. The next rate is then measured from the same applied rate, over a longer
    gap, so its allowed move is larger.

    Each result is a tuple of seven values. They are the rejected rate's date and rate, the applied rate's date
    and rate, the gap in days, the move in basis points and the allowed move in basis points.
    """
    refused = []
    last_day, last_rate = observations[0]
    for day, rate in observations[1:]:
        gap = (day - last_day).days
        move, limit = abs(rate - last_rate) * 100, CAP_BPS_PER_DAY * gap
        if move > limit:
            refused.append((day, rate, last_day, last_rate, gap, move, limit))
        else:
            last_day, last_rate = day, rate
    return refused


def published_moves(observations):
    """Returns the published moves that exceed the cap, each measured from the rate published just before it.

    This count treats every published rate as if the engine had applied it. It therefore differs from
    `replay`, which measures from the last applied rate. Each result is a tuple of the later date and rate,
    the earlier date and rate, and the gap in days.
    """
    return [
        (b, y, a, x, (b - a).days)
        for (a, x), (b, y) in zip(observations, observations[1:])
        if abs(y - x) * 100 > CAP_BPS_PER_DAY * (b - a).days
    ]


def closest(observations):
    """Returns the pair of consecutive observations whose move is the largest share of its allowed move.

    Only pairs whose earlier date is after 10 June 1988 are considered. The last rate that the cap rejects is an
    AONIA rate on 10 June 1988, so the result shows how near the cap each benchmark has come after that date.
    """
    pairs = [pair for pair in zip(observations, observations[1:]) if pair[0][0] > date(1988, 6, 10)]
    return max(pairs, key=lambda p: abs(p[1][1] - p[0][1]) * 100 / (CAP_BPS_PER_DAY * (p[1][0] - p[0][0]).days))


def main():
    """Writes `results/refused.csv` and `results/summary.md`, and prints the summary table.

    `refused.csv` lists each rate that the replay rejects. `summary.md` gives, for each benchmark, the number of
    observations, the replay's rejections, the published moves past the cap, and the closest move after
    10 June 1988.
    """
    RESULTS.mkdir(exist_ok=True)
    with open(RESULTS / "refused.csv", "w", newline="") as file:
        writer = csv.writer(file, lineterminator="\n")
        writer.writerow(["benchmark", "date", "rate_pct", "last_applied_date", "last_applied_pct", "gap_days", "move_bps", "limit_bps"])
        summary = ["| Benchmark | Observations | From | To | Refused in replay | Published moves past the cap | Closest move after 10 June 1988 |", "| --- | ---: | --- | --- | ---: | ---: | --- |"]
        for name in BENCHMARKS:
            observations = load(name)
            refused = replay(observations)
            for day, rate, last_day, last_rate, gap, move, limit in refused:
                writer.writerow([name.upper(), day, rate, last_day, last_rate, gap, format(move.normalize(), "f"), limit])
            (a, x), (b, y) = closest(observations)
            gap = (b - a).days
            move = abs(y - x) * 100
            near = f"{a} {x}% to {b} {y}%: {format(move.normalize(), 'f')} bps of {CAP_BPS_PER_DAY * gap}"
            summary.append(
                f"| {name.upper()} | {len(observations)} | {observations[0][0]} | {observations[-1][0]} | {len(refused)} | {len(published_moves(observations))} | {near} |"
            )
    (RESULTS / "summary.md").write_text("\n".join(summary) + "\n")
    print("\n".join(summary))


if __name__ == "__main__":
    main()
