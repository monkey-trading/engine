"""Runs the rogue-operator study: every attack on every sampled hour, then the year's estimates.

Usage (from a virtualenv with requirements.txt, in this directory):
    python -I run.py simulate [--workers 3]   every sampled hour -> results/hourly.csv.gz
    python -I run.py report                   results/hourly.csv.gz -> results/*.csv, *.json, report.md
    python -I run.py all [--workers 3]

The `simulate` stage measures each attack on each sampled hour, in a pool of worker processes. It reads the grids
that `derive/grids.py` wrote to `data/derived/`, and the cap study's data for the client flow. It fetches
nothing. It is deterministic, because each hour's client arrivals are seeded by the hour.

The `report` stage turns the hourly measurements into the year's estimates, the tables, the figures and the
report (`model/report.py`). It also reads `results/calibration.json`, from `derive/calibrate.py` and the live
recording, when that file exists.

This script does not fetch or derive the data. `fetch/` and `derive/` do that.
"""

import argparse
import csv
import gzip
import io
import json
import sys
from multiprocessing import Pool
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from model import hourly  # noqa: E402
from model.flow import market_flows  # noqa: E402
from model.paths import load_hours  # noqa: E402

# The directory that receives every result.
RESULTS = HERE / "results"
# The file of per-hour measurements that `simulate` writes and `report` reads.
HOURLY = RESULTS / "hourly.csv.gz"
# The client flow scales to measure, as multiples of the launch flow.
FLOW_SCALES = (1.0, 10.0)


def simulate(workers: int):
    """Measures every attack on every sampled hour with `workers` processes, and writes the rows to `HOURLY`.
    The function sorts the rows and writes the file with a fixed header time, so a rerun writes the same bytes."""
    hours = load_hours()
    flows = {s: market_flows(s) for s in FLOW_SCALES}
    jobs = [(h, {s: flows[s][h.market] for s in FLOW_SCALES}) for h in hours]
    rows = []
    with Pool(workers) as pool:
        for i, out in enumerate(pool.imap_unordered(hourly.all_rows, jobs, chunksize=1), 1):
            rows += out
            if i % 10 == 0:
                print(f"{i}/{len(jobs)} hours", flush=True)
    keys = sorted({k for r in rows for k in r})
    RESULTS.mkdir(exist_ok=True)
    rows.sort(key=lambda r: (r["attack"], r["market"], r["hour"], json.dumps({k: r.get(k) for k in keys}, default=str)))
    # The modification time in the gzip header is zero, so that a rerun writes the same bytes.
    with HOURLY.open("wb") as raw, gzip.GzipFile(fileobj=raw, mode="wb", mtime=0) as gz, io.TextIOWrapper(gz, newline="") as fh:
        w = csv.DictWriter(fh, fieldnames=keys)
        w.writeheader()
        w.writerows(rows)
    print(f"{len(rows)} rows -> {HOURLY}")


def main():
    """Reads the stage from the command line and runs it."""
    parser = argparse.ArgumentParser()
    parser.add_argument("stage", choices=["simulate", "report", "all"])
    parser.add_argument("--workers", type=int, default=3)
    args = parser.parse_args()
    if args.stage in ("simulate", "all"):
        simulate(args.workers)
    if args.stage in ("report", "all"):
        from model import report

        report.main(HOURLY, RESULTS)


if __name__ == "__main__":
    main()
