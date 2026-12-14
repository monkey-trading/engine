"""Keeps each finished segment of the recording node's log as the crypto quotes it holds, so a week fits the machine.

Usage: python -I fetch/extract_segments.py <node log dir> <quotes dir>

Every ten minutes, each finished segment but the newest `KEEP` is written to `<quotes dir>/<first stamp>-<segment
stem>.tsv.gz`, one `<command ms> <market> <source> <quote ms> <mid>` a line for each quote a `Prices` command logged,
read back and counted, and then removed. The newest `KEEP` stay, so the node's own readers never miss one. Naming each
file by its segment's first command stamp keeps a fresh log's segments, numbered from zero again, apart from an
earlier log's. `derive/quotes.py` reads these files beside the segments still on disk.
"""

import gzip
import json
import sys
import time
from pathlib import Path

KEEP = 30


def extract(segment: Path, out: Path) -> int:
    rows = []
    with segment.open() as fh:
        for line in fh:
            if '"type":"prices"' not in line:
                continue
            entry = json.loads(line)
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


def main(log: Path, quotes: Path):
    quotes.mkdir(parents=True, exist_ok=True)
    while True:
        segments = sorted(p for p in log.glob("*.jsonl") if p.name != "manifest.jsonl")
        for segment in segments[:-KEEP]:
            with segment.open() as fh:
                first = next(json.loads(line)["ts"] for line in fh if '"ts":' in line)
            out = quotes / f"{first}-{segment.stem}.tsv.gz"
            if not out.exists():
                extract(segment, out)
            segment.unlink()
        time.sleep(600)


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]))
