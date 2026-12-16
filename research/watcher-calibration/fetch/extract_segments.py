"""Keeps each finished segment of the recording node's log as the crypto quotes it holds, so a week fits the machine.

Usage: python -I fetch/extract_segments.py [--stopped] <node log dir> <quotes dir>

Every ten minutes, each finished segment but the newest `KEEP` is written to `<quotes dir>/<first stamp>-<segment
stem>.tsv.gz`, one `<command ms> <market> <source> <quote ms> <mid>` a line for each quote a `Prices` command logged,
read back and counted, and then removed. The newest `KEEP` stay, so the node's own readers never miss one. Naming each
file by its segment's first command stamp keeps a fresh log's segments, numbered from zero again, apart from an
earlier log's. `derive/quotes.py` reads these files beside the segments still on disk.

When the node stops and restarts on a fresh log, the old log's newest `KEEP` segments are still unextracted, and
`derive/quotes.py` reads only the log it is given. Run it once with `--stopped` on the old log, after the node has
stopped, with the old log's extractor loop stopped too: it extracts every segment, the newest included, into the same
`<quotes dir>`, removes none and exits, and leaves out an unfinished last line, which a stopped node can leave.
"""

import gzip
import json
import sys
import time
from pathlib import Path

KEEP = 30


def extract(segment: Path, out: Path, stopped: bool = False) -> int:
    rows = []
    with segment.open() as fh:
        for line in fh:
            if '"type":"prices"' not in line:
                continue
            try:
                entry = json.loads(line)
            except json.JSONDecodeError:
                if stopped and not line.endswith("\n"):
                    break  # the unfinished last line of a log that was stopped
                raise
            command = entry["cmd"]
            for quote in command["quotes"]:
                rows.append(f"{entry['ts']}\t{command['market']}\t{quote['source']}\t{quote['ts']}\t{quote['mid']}\n")
    tmp = out.with_suffix(".tmp")
    with gzip.open(tmp, "wt") as fh:
        fh.writelines(rows)
    with gzip.open(tmp, "rt") as fh:
        if sum(1 for _ in fh) != len(rows):
            raise ValueError(f"{segment}: extracted count differs")
    tmp.rename(out)
    return len(rows)


def sweep(log: Path, quotes: Path, stopped: bool = False) -> int:
    """One pass over `log`: the segments but the newest `KEEP` extracted and removed, or with `stopped` every segment
    extracted and none removed. Returns the segments written."""
    segments = sorted(p for p in log.glob("*.jsonl") if p.name != "manifest.jsonl")
    written = 0
    for segment in segments if stopped else segments[:-KEEP]:
        with segment.open() as fh:
            try:
                first = next((json.loads(line)["ts"] for line in fh if '"ts":' in line), None)
            except json.JSONDecodeError:
                if not stopped:
                    raise
                first = None  # a stopped node's newest segment holds only an unfinished line
        if first is None:
            continue  # no whole command in it
        out = quotes / f"{first}-{segment.stem}.tsv.gz"
        if not out.exists():
            extract(segment, out, stopped)
            written += 1
        if not stopped:
            segment.unlink()
    return written


def main(log: Path, quotes: Path, stopped: bool = False):
    quotes.mkdir(parents=True, exist_ok=True)
    while True:
        sweep(log, quotes, stopped)
        if stopped:
            return
        time.sleep(600)


if __name__ == "__main__":
    args = [a for a in sys.argv[1:] if a != "--stopped"]
    main(Path(args[0]), Path(args[1]), "--stopped" in sys.argv[1:])
