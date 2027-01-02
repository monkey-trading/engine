"""Compares the engine's two-venue book-mid index with the Coinbase last-trade proxy, on the live recording.

Usage: python -I derive/calibrate.py <live dir> <out calibration.json>

The engine prices each crypto market from the midpoint of Coinbase's and Kraken's book mids. The historical
sample holds only trades, so the attack models use Coinbase's last trade as a proxy for that index
(`model/paths.py`). This script measures how far the proxy is from the index, on the recording that
`fetch/record_books.py` writes.

The script reads each file in `<live dir>` named `<venue>-<YYYYmmddHH>.txt.gz`. It processes each UTC hour for
which both a Coinbase file and a Kraken file exist, and each symbol that both venues have a book for. For each
such hour and symbol, it builds four series on a grid of `STEP_MS` (50 ms) steps, each placed by the time that
the venue reports for the update: Coinbase's last trade price, Coinbase's book mid, Kraken's book mid, and the
index, which is the midpoint of the two mids. A series holds its last value between updates.

For the index and for the proxy, the script reports:
- the mean absolute move over each horizon in `HORIZONS_S`, in bps;
- the total variation at 250 ms, in bps over the hour. Latency arbitrage collects this when it pays no spread;
- the mean, over every 3 s look-back window, of the average of two distances: from the window's last value to its
  highest value, and from its lowest value to its last value, in bps. This is what skimming collects from an
  order that arrives at the end of the window.

For the index alone, the script also reports:
- the half gap between the two venues' mids, in bps of the index, as a mean and as percentiles. Choosing one
  venue in place of the midpoint moves the index by this amount;
- the share of the hour in which the gap between the mids reaches each of 16 and 24 bps. These are about the
  gaps at which the level-1 and level-2 divergence triggers fire, on the crypto markets' divergence limit of
  25 bps.

The script skips an hour and symbol for which Coinbase has no trades, or for which the recording starts or stops
inside the hour. The script writes every hour's figures and a per-symbol summary to `<out calibration.json>`, and prints the
summary. `model/report.py` reads that file. The script does not record the books, which
`fetch/record_books.py` does, and it does not run the attack models.
"""

import gzip
import json
import sys
from collections import defaultdict
from pathlib import Path

import numpy as np

STEP_MS = 50
HORIZONS_S = (0.25, 0.5, 1, 2, 3, 5, 8)
TRIGGERS_BPS = (16, 24)


def read(path: Path):
    """Returns the recording's book mids and trade prices as two dictionaries from symbol to a list of
    `(venue time in ms, value)` pairs. The function includes a book update only when its bid is positive and below its ask, and
    the update's value is the midpoint. It includes a trade only when its price is positive. A line that does not have the
    documented shape of `fetch/record_books.py`, or whose numbers do not parse, is skipped."""
    books, trades = defaultdict(list), defaultdict(list)
    with gzip.open(path, "rt") as fh:
        for line in fh:
            parts = line.split()
            try:
                if parts[0] == "B" and len(parts) == 6:
                    bid, ask = float(parts[4]), float(parts[5])
                    if 0 < bid < ask:
                        books[parts[1]].append((int(parts[3]), (bid + ask) / 2))
                elif parts[0] == "T" and len(parts) == 7:
                    price = float(parts[4])
                    if price > 0:
                        trades[parts[1]].append((int(parts[3]), price))
            except ValueError:
                continue
    return books, trades


def on_grid(rows, t0: int, steps: int):
    """Returns the natural logarithm of the last value at or before each of `steps` grid steps that start at `t0`
    ms, or `None` when `rows` is empty. Steps before the first row take the first row's value."""
    if not rows:
        return None
    rows = sorted(rows)
    ms = np.array([r[0] for r in rows])
    v = np.array([r[1] for r in rows])
    # Steps before the first row read index 0. `main` requires each venue's first book update within the hour's first
    # minute, so for the book series this fills at most that minute.
    idx = np.maximum(np.searchsorted(ms, t0 + STEP_MS * np.arange(steps), side="right") - 1, 0)
    return np.log(v[idx])


def stats(x: np.ndarray) -> dict:
    """Returns the figures for one log-price series `x` on the grid, each in bps. They are the mean absolute moves,
    the total variation at 250 ms and the 3 s look-back measure of the module documentation."""
    out = {}
    for h in HORIZONS_S:
        k = int(round(h * 1000 / STEP_MS))
        out[f"abs_move_bps_{h}s"] = float(np.abs(x[k:] - x[:-k]).mean() * 1e4)
    out["tv_250ms_bps"] = float(np.abs(np.diff(x[:: 250 // STEP_MS])).sum() * 1e4)
    w = 3000 // STEP_MS
    from numpy.lib.stride_tricks import sliding_window_view

    win = sliding_window_view(x, w + 1)
    out["lookback_3s_bps"] = float(((win.max(axis=1) - win[:, -1]) + (win[:, -1] - win.min(axis=1))).mean() / 2 * 1e4)
    return out


def main(live: Path, out: Path):
    """Reads the recording in `live`, writes the figures of every hour and a summary for each symbol to `out` as
    JSON, and prints the summary."""
    hours = defaultdict(dict)
    for path in sorted(live.glob("*.txt.gz")):
        venue, stamp = path.name.split(".")[0].split("-")
        hours[stamp][venue] = path
    rows = []
    for stamp, files in sorted(hours.items()):
        if set(files) != {"coinbase", "kraken"}:
            continue
        cb_books, cb_trades = read(files["coinbase"])
        kr_books, _ = read(files["kraken"])
        from datetime import datetime, timezone

        t0 = int(datetime.strptime(stamp, "%Y%m%d%H").replace(tzinfo=timezone.utc).timestamp() * 1000)
        steps = 3600 * 1000 // STEP_MS
        for sym in sorted(set(cb_books) & set(kr_books)):
            cb_mid = on_grid(cb_books[sym], t0, steps)
            kr_mid = on_grid(kr_books[sym], t0, steps)
            proxy = on_grid(cb_trades[sym], t0, steps)
            if cb_mid is None or kr_mid is None or proxy is None:
                continue
            # A recording that starts or stops inside the hour leaves the series flat at that edge. The hour is
            # therefore used only when each venue has a book update within its first minute and a book update
            # within its last minute.
            first = min(r[0] for r in cb_books[sym]), min(r[0] for r in kr_books[sym])
            last = max(r[0] for r in cb_books[sym]), max(r[0] for r in kr_books[sym])
            if max(first) > t0 + 60_000 or min(last) < t0 + 3_540_000:
                continue
            index = np.log((np.exp(cb_mid) + np.exp(kr_mid)) / 2)
            gap = np.abs(np.exp(cb_mid) - np.exp(kr_mid)) / np.exp(index) * 1e4
            row = {"hour": stamp, "symbol": sym, "index": stats(index), "proxy": stats(proxy)}
            half = gap / 2
            row["half_gap_bps"] = {"mean": float(half.mean()), **{q: float(np.percentile(half, p)) for q, p in (("p50", 50), ("p90", 90), ("p99", 99), ("max", 100))}}
            row["divergence_time_share"] = {str(t): float((gap >= t).mean()) for t in TRIGGERS_BPS}
            rows.append(row)
    summary = {}
    for sym in sorted({r["symbol"] for r in rows}):
        sel = [r for r in rows if r["symbol"] == sym]
        summary[sym] = {
            "hours": len(sel),
            "ratio_index_over_proxy": {k: float(np.mean([r["index"][k] for r in sel]) / np.mean([r["proxy"][k] for r in sel])) for k in sel[0]["index"]},
            "half_gap_bps_mean": float(np.mean([r["half_gap_bps"]["mean"] for r in sel])),
            "half_gap_bps_p99": float(np.max([r["half_gap_bps"]["p99"] for r in sel])),
            "divergence_time_share": {t: float(np.mean([r["divergence_time_share"][t] for r in sel])) for t in sel[0]["divergence_time_share"]},
        }
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps({"hours": rows, "summary": summary}, indent=1))
    print(json.dumps(summary, indent=1))


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]))
