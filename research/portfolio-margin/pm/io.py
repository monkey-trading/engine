"""This module writes the study's result files in `results/` as CSV rows or JSON, and reads the JSON ones back.

The same input gives the same bytes. CSV files have Unix line endings, and their columns are the keys of the
rows in order of first appearance. A float is written with six significant digits. JSON files have sorted
keys, an indent of one space and a final newline. The module creates `results/` if it does not exist.
"""

import csv
import json
from pathlib import Path

from pm.common import RESULTS


def write_rows(name: str, rows: list[dict]) -> Path:
    """Writes `rows` to the CSV file `name` in `results/` and returns its path."""
    path = RESULTS / name
    path.parent.mkdir(parents=True, exist_ok=True)
    cols = list(dict.fromkeys(k for r in rows for k in r))
    with path.open("w", newline="") as fh:
        w = csv.DictWriter(fh, fieldnames=cols, lineterminator="\n")
        w.writeheader()
        for r in rows:
            w.writerow({k: (f"{v:.6g}" if isinstance(v, float) else v) for k, v in r.items()})
    return path


def write_json(name: str, obj) -> Path:
    """Writes `obj` to the JSON file `name` in `results/` and returns its path."""
    path = RESULTS / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(obj, indent=1, sort_keys=True) + "\n")
    return path


def read_json(name: str):
    """Returns the content of the JSON file `name` in `results/`."""
    return json.loads((RESULTS / name).read_text())
