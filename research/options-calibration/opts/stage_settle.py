"""This module is the `settle` stage. It compares a 30-minute average of the index with a single print at 08:00 UTC.

The stage reads the one-minute candles of both markets. It measures how far the average sits from the print, how often a
strike's answer differs between them, and how far a bad quote moves each. It writes `settlement_payoffs.csv`,
`settlement_bad_quote.csv` and `settlement.json` into `results/`.

This module does not compute the measures. `opts.settle` does. It does not measure the settlement window of the binary
bets. `opts.stage_window` does.
"""

import json

import numpy as np

from opts import io, settle
from opts.common import RESULTS

# The strikes tried, as fractions of the spot a day earlier.
STRIKES = (-0.10, -0.05, -0.02, -0.01, 0.0, 0.01, 0.02, 0.05, 0.10)
# The relative sizes of a bad quote that are tried.
BAD_ERRORS = (0.005, 0.01, 0.02, 0.05, 0.10)
# The lengths of time, in seconds, for which a bad quote is held.
BAD_SECONDS = (1, 10, 60, 600)


def q(x):
    """Returns the 50th, 90th, 99th and 100th percentiles of `x`."""
    return {k: float(np.quantile(x, v)) for k, v in (("q50", 0.5), ("q90", 0.9), ("q99", 0.99), ("q100", 1.0))}


def run():
    """Measures the settlement of each market and the effect of a bad quote, and returns `(rows, bad, summary)`.

    The rows are the payoff differences, `bad` holds the bad quote's shifts, and `summary` is the figures of each
    market.
    """
    rows, summary = [], {}
    for sym in ("BTC-USD", "ETH-USD"):
        ts, hi, lo, close = io.index_minutes(sym)
        idx = settle.settlement_times(ts)
        single, avg, keep = settle.average_and_print(close, ts, idx)
        rel = np.abs(single - avg) / single
        # The range of a minute bounds how far one print can sit from the minutes around it.
        wick = np.array([(hi[i - 30:i] - lo[i - 30:i]).max() / close[i - 1] for i in keep])
        summary[sym] = {"settlements": int(len(keep)), "abs_gap_over_spot": q(rel), "max_wick_in_window": q(wick),
                        "mean_signed_gap": float(np.mean((single - avg) / single))}
        # The reference is the spot a day before the settlement, or the print when there is less than a day of data.
        ref = np.array([close[i - 1440] if i >= 1440 else close[i - 1] for i in keep])
        for (kind, k), d in settle.payoff_gap(single, avg, STRIKES, ref).items():
            rows.append({"market": sym, "kind": kind, "strike_vs_spot_a_day_earlier": k} | d)
    bad = []
    for e in BAD_ERRORS:
        for d in BAD_SECONDS:
            s1, sa = settle.bad_quote_shift(e, 2, d)
            bad.append({"bad_quote_size": e, "held_seconds": d, "single_print_shift": s1, "average_shift": sa})
    return rows, bad, summary


def write(rows, bad, summary):
    """Writes the payoff rows, the bad quote rows and the summary into `results/`."""
    from opts.stage_bounds import write_csv

    write_csv(RESULTS / "settlement_payoffs.csv", rows)
    write_csv(RESULTS / "settlement_bad_quote.csv", bad)
    (RESULTS / "settlement.json").write_text(json.dumps(summary, indent=1))
