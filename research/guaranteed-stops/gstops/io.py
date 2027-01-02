"""Reads and writes the study's result files, which are CSV rows and JSON, in the same format on every run."""

import csv
import json

from gstops.common import RESULTS


def write_rows(name: str, rows: list[dict]):
    """Writes `rows` to the CSV file `name` in `results/` and returns its path.

    The columns are the keys of the rows in order of first appearance. A float is written with six significant
    digits.
    """
    path = RESULTS / name
    path.parent.mkdir(parents=True, exist_ok=True)
    cols = list(dict.fromkeys(k for r in rows for k in r))
    with path.open("w", newline="") as fh:
        w = csv.DictWriter(fh, fieldnames=cols, lineterminator="\n")
        w.writeheader()
        for r in rows:
            w.writerow({k: (f"{v:.6g}" if isinstance(v, float) else v) for k, v in r.items()})
    return path


def read_rows(name: str) -> list[dict]:
    """Returns the rows of the CSV file `name` in `results/`, with each value read as an integer, a float, a boolean or text."""
    with (RESULTS / name).open() as fh:
        return [{k: _num(v) for k, v in r.items()} for r in csv.DictReader(fh)]


def _num(v: str):
    for cast in (int, float):
        try:
            return cast(v)
        except ValueError:
            pass
    return {"True": True, "False": False}.get(v, v)


def write_json(name: str, obj):
    """Writes `obj` to the JSON file `name` in `results/`, with sorted keys, and returns its path."""
    path = RESULTS / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(obj, indent=1, sort_keys=True) + "\n")
    return path


def read_json(name: str):
    """Returns the contents of the JSON file `name` in `results/`."""
    return json.loads((RESULTS / name).read_text())
