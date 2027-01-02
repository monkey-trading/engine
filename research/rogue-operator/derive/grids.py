"""Builds each sampled hour's price grids from its trades. The models read these grids as the derived dataset.

Usage: python -I derive/grids.py <raw dir> <sample.json> <out grids.npz>

The attack models need the price at every 50 ms step around each sampled hour, and the raw trades are irregular.
This script turns each hour's trades into a grid, and stores the grids in a compact file.

For each sampled hour in `sample.json` and for each of the two venues, the script reads the trades that
`fetch/history.py` pulled into `<raw dir>`. The grid holds the price of the last trade at or before each
`STEP_MS` step. It runs from `LEAD_S` before the hour to `TAIL_S` after it. Steps before the hour's first trade
take the first trade's price. Prices are integer cents, because every launch crypto pair trades in cents on both
venues.

Coinbase's grid is the proxy for the engine's index (`model/paths.py`). Kraken trades about a tenth as often as
Coinbase, so its grid is used only for the divergence check. Each row of a grid is stored as its first value
followed by the step-to-step differences, which compress well because most differences are zero.

For each grid, the script also records the number of trades and the longest time between two consecutive trades,
counting the start and end of the grid as trades. It flags the hour when that time is longer than `MAX_GAP_S`.
`<out grids.npz>` holds the grids, and a JSON file with the same name and the suffix `.json` holds these records
together with a SHA-256 hash of each trade file. The script prints the flagged hours. It does not pull the trades,
which `fetch/history.py` does, and it does not drop flagged hours.
"""

import gzip
import hashlib
import json
import sys
from pathlib import Path

import numpy as np

STEP_MS = 50
LEAD_S = 180
TAIL_S = 120
MAX_GAP_S = 60
STEPS = (LEAD_S + 3600 + TAIL_S) * 1000 // STEP_MS


def read_trades(path: Path):
    """Returns the times in ms and the prices of the trades in a gzip file of `[ms, price, size]` lines, as two
    arrays. Raises `ValueError` for a line that does not have three fields."""
    ms, price = [], []
    with gzip.open(path, "rt") as fh:
        for line in fh:
            row = json.loads(line)
            if len(row) != 3:
                raise ValueError(f"{path}: malformed row {row!r}")
            ms.append(int(row[0]))
            price.append(float(row[1]))
    return np.asarray(ms, dtype=np.int64), np.asarray(price, dtype=float)


def grid(ms: np.ndarray, price: np.ndarray, t0_ms: int):
    """Returns the price in cents at each of `STEPS` steps that start at `t0_ms`, the longest time between two
    consecutive trades in seconds, and the number of trades. Raises `ValueError` when there are no trades."""
    if len(ms) == 0:
        raise ValueError("no trades")
    order = np.argsort(ms, kind="stable")
    ms, price = ms[order], price[order]
    cents = np.rint(price * 100).astype(np.int64)
    steps = t0_ms + STEP_MS * np.arange(STEPS)
    idx = np.searchsorted(ms, steps, side="right") - 1
    out = cents[np.maximum(idx, 0)]
    edges = np.concatenate([[t0_ms], ms, [t0_ms + STEPS * STEP_MS]])
    return out, float(np.diff(edges).max() / 1000), len(ms)


def main(raw: Path, sample_path: Path, out: Path):
    """Writes the grids and their records for every sampled hour. Raises `FileNotFoundError` when a trade file is
    missing."""
    from datetime import datetime, timezone

    sample = json.loads(sample_path.read_text())
    arrays, meta = {}, []
    for venue in ("coinbase", "kraken"):
        rows = []
        for entry in sample["hours"]:
            market, hour = entry["market"], int(entry["hour"])
            name = datetime.fromtimestamp(hour, timezone.utc).strftime("%Y%m%dT%H")
            path = raw / "trades" / venue / market / f"{name}.jsonl.gz"
            if not path.exists():
                raise FileNotFoundError(f"{path}: run fetch/history.py trades first")
            ms, price = read_trades(path)
            g, gap, count = grid(ms, price, (hour - LEAD_S) * 1000)
            rows.append(np.concatenate([[g[0]], np.diff(g)]).astype(np.int32))
            meta.append({
                "venue": venue, "market": market, "hour": hour, "stratum": entry["stratum"],
                "trades": count, "max_gap_s": gap, "flagged": gap > MAX_GAP_S,
                "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
            })
        arrays[venue] = np.stack(rows)
    out.parent.mkdir(parents=True, exist_ok=True)
    np.savez_compressed(out, coinbase=arrays["coinbase"], kraken=arrays["kraken"], step_ms=STEP_MS, lead_s=LEAD_S, tail_s=TAIL_S)
    out.with_suffix(".json").write_text(json.dumps(meta, indent=1))
    flagged = [m for m in meta if m["flagged"]]
    print(f"{len(meta)} grids, {len(flagged)} flagged: " + ", ".join(f"{m['venue']} {m['market']} {m['hour']} {m['max_gap_s']:.0f}s" for m in flagged))


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3]))
