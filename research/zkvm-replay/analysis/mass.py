"""Prints the README's mass-event table: for each mass-event case and the rollover, the smallest witness
that gives the captured post-state root (pruned when it does, else holders), its accounts and SP1 cycles
at 1,000 and 4,000 accounts, the cycles each account adds, the line's value at 100,000 accounts, and
RISC Zero's cycles at 1,000.

    python -I analysis/mass.py results
"""

import json
import os
import sys


def rows(path):
    return [json.loads(line) for line in open(path)] if os.path.exists(path) else []


def main():
    results = sys.argv[1]
    # The mass-event books, and the rollover from the interval books under the same names.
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
