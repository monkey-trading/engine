"""Extracts the crypto quotes from each finished segment of the recording node's log and removes the segment, so that a
week of the log fits on the machine.

Usage: python -I fetch/extract_segments.py [--stopped] <node log dir> <quotes dir>

The script runs a pass every ten minutes. A pass handles every finished segment except the newest `KEEP`. A segment with
no whole command is skipped, and the script neither extracts nor removes it. For any other segment, the script takes
three steps. First, it writes the segment's quotes to `<quotes dir>/<first timestamp>-<segment stem>.tsv.gz`, unless
that file already exists. The file has one tab-separated line for each quote of a `Prices` command. The line holds the
command's timestamp in milliseconds, the market, the source, the quote's timestamp in milliseconds and the mid. Second,
the script reads the file back and counts its lines. Third, it removes the segment.

The newest `KEEP` segments stay on disk, so that the node's own readers never miss one. The file name uses the segment's
first command timestamp. This keeps a fresh log's segments, which are numbered from zero again, apart from an earlier
log's. `derive/quotes.py` reads these files beside the segments still on disk.

When the node stops and restarts on a fresh log, the old log's newest `KEEP` segments are still unextracted.
`derive/quotes.py` reads only the log that it is given. Run the script once with `--stopped` on the old log, after the
node has stopped and with the old log's extractor loop stopped too. With `--stopped`, the script extracts every segment,
including the newest, into the same `<quotes dir>`. It removes no segment and exits. It leaves out an unfinished last
line, which a stopped node can leave.

The script does not analyse the quotes. `derive/quotes.py` reads the extracts.
"""

import gzip
import json
import sys
import time
from pathlib import Path

KEEP = 30


def extract(segment: Path, out: Path, stopped: bool = False) -> int:
    """Writes the quotes of `segment` to `out`, reads the file back, and returns the number of quotes.

    The function parses only the lines that contain `"type":"prices"`. A parsed line that is not valid JSON raises
    JSONDecodeError. The exception applies when `stopped` is set and the line has no trailing newline. That line is the
    unfinished last line of a stopped node's log, and the function stops reading the segment there.

    The function writes the quotes through a temporary file, and reads that file back. It raises ValueError when the
    number of lines read back differs from the number of quotes. Otherwise it renames the file to `out`.
    """
    rows = []
    with segment.open() as fh:
        for line in fh:
            if '"type":"prices"' not in line:
                continue
            try:
                entry = json.loads(line)
            except json.JSONDecodeError:
                if stopped and not line.endswith("\n"):
                    break  # This is the unfinished last line of a log that was stopped.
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
    """Runs one pass over `log` and returns the number of extracts written in this pass.

    The pass handles every segment except the newest `KEEP`. It skips a segment with no whole command, without
    extracting or removing it. A segment whose extract already exists is removed but is not counted. With `stopped`, the
    pass handles every segment and removes none.
    """
    segments = sorted(p for p in log.glob("*.jsonl") if p.name != "manifest.jsonl")
    written = 0
    for segment in segments if stopped else segments[:-KEEP]:
        with segment.open() as fh:
            try:
                first = next((json.loads(line)["ts"] for line in fh if '"ts":' in line), None)
            except json.JSONDecodeError:
                if not stopped:
                    raise
                first = None  # A stopped node's newest segment can hold only an unfinished line.
        if first is None:
            continue  # The segment holds no whole command.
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
