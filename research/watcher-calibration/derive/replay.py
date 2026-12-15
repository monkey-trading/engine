"""The replay's rate at launch scale, from `sequencer::recovery_scale::bench::replay_bench`'s output.

The bench builds the launch book (100,000 accounts, `crates/core/tests/common/launch_book/`), writes an hour of
launch flow, or of ten times it, through a node's sequencer, and times `engine replay`'s replay of the log
(`crates/node/src/sequencer/recovery_scale/bench.rs`). Each run prints a `BENCH replay` line; this keeps the median
run of each file.

Usage: python -I derive/replay.py <out json> <name>=<bench output> [...]
"""

import json
import re
import statistics
import sys
from pathlib import Path

LINE = re.compile(r"BENCH replay commands=(\d+) checkpoints=(\d+) s=([\d.]+) commands_per_s=(\d+) cpu_s=([\d.]+)")
SEALS = re.compile(r"BENCH replay_start pid=\d+ seals=(\S+)")


def parse(text: str) -> dict:
    runs = [tuple(float(x) for x in m.groups()) for m in LINE.finditer(text)]
    if not runs:
        raise ValueError("no BENCH replay line")
    seals = SEALS.search(text)
    rate = statistics.median(r[3] for r in runs)
    run = min(runs, key=lambda r: abs(r[3] - rate))
    return {"commands": int(run[0]), "checkpoints": int(run[1]), "seconds": run[2], "commands_per_s": rate,
            "cpu_s": run[4], "runs": len(runs), "seals": seals.group(1) if seals else None}


if __name__ == "__main__":
    out = {}
    for arg in sys.argv[2:]:
        name, path = arg.split("=", 1)
        out[name] = parse(Path(path).read_text())
    Path(sys.argv[1]).write_text(json.dumps(out, indent=1, sort_keys=True) + "\n")
