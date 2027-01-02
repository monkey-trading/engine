"""Prints the README's table of mass-event cases, with one row for each mass-event case and for the rollover.

    python -I analysis/mass.py results

Each row gives the following columns:

- the witness kind, which is the smallest witness whose step reproduces the captured post-state root. The
  kind is `pruned` when the row of the pruned witness at the 1,000-account book is `ok`, which means that the
  step's post-state root equals the captured root. Otherwise the kind is `holders`;
- the accounts given in the witness at the 1,000-account and the 4,000-account book;
- the events at 4,000 accounts;
- the SP1 cycles at 1,000 and at 4,000 accounts;
- the SP1 cycles that each account given adds, which is the slope between those two runs;
- the value of that line at 100,000 accounts;
- the RISC Zero cycles at 1,000 accounts.

The line at 100,000 accounts assumes that the accounts given grow in proportion to the book's accounts.

A case is left out when its witness at 1,000 accounts is missing or is not `ok`. A cell is empty when the
results do not hold its value. The per-account and 100,000-account cells are also empty in three cases. They
are empty when either SP1 cycle count is missing. They are empty when the 4,000-account witness is missing.
They are also empty when the two books give the same number of accounts.

The script does not run the executions. `scripts/execute.sh` does.
"""

import json
import os
import sys


def rows(path):
    return [json.loads(line) for line in open(path)] if os.path.exists(path) else []


def main():
    results = sys.argv[1]
    # The mass-event books are `m1k` and `m4k`. The books `a1k` and `a4k` are the interval books. They supply only
    # the rollover case, and are filed under the names `m1k` and `m4k`.
    books = {"m1k": "m1k", "m4k": "m4k", "a1k": "m1k", "a4k": "m4k"}
    witnesses = {}
    for book, as_book in books.items():
        for row in rows(os.path.join(results, f"witnesses-{book}.jsonl")):
            if book.startswith("m") or row["case"] == "rollover":
                witnesses[(as_book, row["case"], row["variant"])] = row
    cycles = {}
    for book, as_book in books.items():
        for run in rows(os.path.join(results, f"exec-{book}.jsonl")):
            if run.get("failed"):
                continue
            name = run["witness"].split("/")[1][: -len(".bin")]
            case, variant = name.rsplit(".", 1)
            if book.startswith("m") or case == "rollover":
                cycles[(run["zkvm"], as_book, case, variant)] = run["cycles"]
    cases = sorted({case for (_, case, _) in witnesses})
    print("| Case | Witness | Accounts given, 1,000 / 4,000 | Events at 4,000 | SP1 at 1,000 | SP1 at 4,000 | SP1 per account | SP1 at 100,000 | RISC Zero at 1,000 |")
    print("| --- | --- | --- | --- | --- | --- | --- | --- | --- |")
    for case in cases:
        variant = "pruned" if witnesses.get(("m1k", case, "pruned"), {}).get("ok") else "holders"
        small, large = witnesses.get(("m1k", case, variant)), witnesses.get(("m4k", case, variant))
        if not small or not small.get("ok"):
            continue
        s1, s4 = cycles.get(("sp1-keccak", "m1k", case, variant)), cycles.get(("sp1-keccak", "m4k", case, variant))
        r1 = cycles.get(("risc0", "m1k", case, variant))
        slope = at_100k = None
        if s1 and s4 and large and large["accounts"] != small["accounts"]:
            slope = (s4 - s1) / (large["accounts"] - small["accounts"])
            at_100k = s1 + slope * (small["accounts"] * 100_000 / small["total_accounts"] - small["accounts"])

        def m(value):
            return f"{value / 1e6:,.0f}M" if value else ""

        print(
            f"| {case} | {variant} | {small['accounts']:,} / {large['accounts'] if large else '':,} | "
            f"{large['events'] if large else ''} | {m(s1)} | {m(s4)} | "
            f"{f'{slope / 1e6:.2f}M' if slope else ''} | {f'{at_100k / 1e9:,.0f}B' if at_100k else ''} | {m(r1)} |"
        )


if __name__ == "__main__":
    main()
