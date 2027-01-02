"""Joins the witnesses' sizes with each zkVM's cycles, and fits the cycles of each case against the number of
accounts in the book, for the study's tables.

    python -I analysis/cycles.py results > results/cycles.csv

The results directory holds each book's `witnesses-<book>.jsonl`, which the witness builder writes as
`witnesses.jsonl`, and the `exec-*.jsonl` files that `scripts/execute.sh` writes. The script prints one CSV
row for each case, variant, book and zkVM.

The script then prints a fit for each zkVM, case and variant on standard error. The fit is
cycles = fixed + per_account x accounts, by least squares over the books that hold the case. Each line also
gives the fit's value at 100,000 accounts. A run that failed is left out of the fit. So is a run that has no
cycle count, or whose book has no `total_accounts`.

The script does not run the executions. `scripts/execute.sh` does.
"""

import csv
import json
import os
import sys

PHASES = [
    "witness_decode", "pre_root", "engine_decode", "read_leaves", "indexes", "command_decode", "apply",
    "write_leaves", "post_root", "events_hash",
]


def witnesses(root):
    out = {}
    for name in sorted(os.listdir(root)):
        if not (name.startswith("witnesses-") and name.endswith(".jsonl")):
            continue
        book = name[len("witnesses-") : -len(".jsonl")]
        for line in open(os.path.join(root, name)):
            row = json.loads(line)
            out[(book, row["case"], row["variant"])] = row
    return out


def fit(points):
    """Returns `(fixed, slope)` of the least-squares line of y on x.

    Returns `None` for fewer than two points, and also when every x is equal.
    """
    n = len(points)
    if n < 2:
        return None
    mx = sum(x for x, _ in points) / n
    my = sum(y for _, y in points) / n
    sxx = sum((x - mx) ** 2 for x, _ in points)
    if sxx == 0:
        return None
    slope = sum((x - mx) * (y - my) for x, y in points) / sxx
    return my - slope * mx, slope


def main():
    root = sys.argv[1]
    execs = [os.path.join(root, n) for n in sorted(os.listdir(root)) if n.startswith("exec-") and n.endswith(".jsonl")]
    sizes = witnesses(root)
    rows = []
    for path in execs:
        for line in open(path):
            run = json.loads(line)
            name = os.path.basename(run["witness"])[: -len(".bin")]
            case, variant = name.rsplit(".", 1)
            book = os.path.basename(os.path.dirname(run["witness"]))
            size = sizes.get((book, case, variant), {})
            row = {
                "zkvm": run["zkvm"], "book": book, "case": case, "variant": variant,
                "accounts_given": size.get("accounts"), "accounts": size.get("total_accounts"),
                "witness_bytes": size.get("witness_bytes"), "engine_bytes": size.get("engine_bytes"),
                "trie_leaves": size.get("trie_leaves"), "result": size.get("result", "ok" if size.get("ok") else None),
                "failed": bool(run.get("failed")), "cycles": run.get("cycles"),
            }
            for phase in PHASES:
                row[phase] = run.get("phases", {}).get(phase)
            rows.append(row)
    writer = csv.DictWriter(sys.stdout, fieldnames=list(rows[0].keys()))
    writer.writeheader()
    writer.writerows(rows)

    groups = {}
    for row in rows:
        if row["failed"] or row["cycles"] is None or row["accounts"] is None:
            continue
        groups.setdefault((row["zkvm"], row["case"], row["variant"]), []).append((row["accounts"], row["cycles"]))
    for (zkvm, case, variant), points in sorted(groups.items()):
        line = fit(sorted(set(points)))
        if line is None:
            continue
        fixed, slope = line
        print(f"{zkvm},{case},{variant},fixed={fixed:.0f},per_account={slope:.0f},at_100k={fixed + slope * 100_000:.3e}",
              file=sys.stderr)


if __name__ == "__main__":
    main()
