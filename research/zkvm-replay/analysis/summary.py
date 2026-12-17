"""Prints the README's cycle tables from the executions and witnesses in a results directory: each
book's `witnesses-<book>.jsonl` (the witness builder's `witnesses.jsonl`) and `exec-*.jsonl`
(`scripts/execute.sh`'s output).

    python -I analysis/summary.py results

For each case and witness kind: the cycles at each book in each zkVM, and, where a case was executed
at two book sizes, the cycles each added account costs and the value the line through them gives at
100,000 accounts.
"""

import json
import os
import sys
from collections import defaultdict


def load(results):
    sizes = {}
    names = sorted(os.listdir(results))
    for name in names:
        if name.startswith("witnesses-") and name.endswith(".jsonl"):
            book = name[len("witnesses-") : -len(".jsonl")]
            for line in open(os.path.join(results, name)):
                row = json.loads(line)
                sizes[(book, row["case"], row["variant"])] = row
    runs = defaultdict(dict)  # (case, variant) -> {(zkvm, book): cycles}
    for path in [os.path.join(results, n) for n in names if n.startswith("exec-") and n.endswith(".jsonl")]:
        for line in open(path):
            run = json.loads(line)
            if run.get("failed"):
                continue
            book, name = run["witness"].split("/")
            case, variant = name[: -len(".bin")].rsplit(".", 1)
            runs[(case, variant)][(run["zkvm"], book)] = run["cycles"]
    return sizes, runs


def main():
    sizes, runs = load(sys.argv[1])
    print("| Case | Witness | Book | Accounts given | Witness bytes | SP1 (keccak syscall) | RISC Zero |")
    print("| --- | --- | --- | --- | --- | --- | --- |")
    for (case, variant), cycles in sorted(runs.items()):
        books = sorted({book for _, book in cycles}, key=lambda b: (b[0], int(b[1:-1])))
        for book in books:
            size = sizes.get((book, case, variant), {})
            cells = [f"{cycles[(z, book)] / 1e6:,.1f}M" if (z, book) in cycles else "" for z in ("sp1-keccak", "risc0")]
            print(f"| {case} | {variant} | {book} | {size.get('accounts', '')} | {size.get('witness_bytes', ''):,} | "
                  f"{cells[0]} | {cells[1]} |")
    print()
    print("| Case | Witness | zkVM | Cycles per account given | At 100,000 accounts |")
    print("| --- | --- | --- | --- | --- |")
    for (case, variant), cycles in sorted(runs.items()):
        for zkvm in ("sp1-keccak", "risc0"):
            points = sorted(
                (sizes[(book, case, variant)]["accounts"], sizes[(book, case, variant)]["total_accounts"], c)
                for (z, book), c in cycles.items()
                if z == zkvm and (book, case, variant) in sizes and book != "a100k"
            )
            if len(points) < 2 or points[-1][0] == points[0][0]:
                continue
            (x0, total0, y0), (x1, _, y1) = points[0], points[-1]
            slope = (y1 - y0) / (x1 - x0)
            # The accounts given grow with the book: the smaller book's share, at 100,000 accounts.
            at_100k = y0 + slope * (x0 * 100_000 / total0 - x0)
            print(f"| {case} | {variant} | {zkvm} | {slope:,.0f} | {at_100k / 1e9:,.1f}B |")


if __name__ == "__main__":
    main()
