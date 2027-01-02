"""Prints, for each captured book, how many accounts, positions and resting orders its state holds before the
rollover.

The output is the content of `results/book-counts.txt`. For each book, the script reads
`<captures dir>/<book>/rollover/state.json`, and counts the entries of each account's `positions` and
`orders` maps. An account with no such map adds nothing to the count.

    python -I analysis/book_counts.py <captures dir> <book> ... > results/book-counts.txt

The script does not capture the books. The capture hooks in `capture/capture.rs` write the state files.
"""

import json
import os
import sys


def main():
    captures, books = sys.argv[1], sys.argv[2:]
    print("# Positions and resting orders in the launch books' captured state before the rollover (state.json).")
    print("book accounts positions resting_orders")
    for book in books:
        state = json.load(open(os.path.join(captures, book, "rollover", "state.json")))
        accounts = state["accounts"]
        positions = sum(len(account.get("positions", {})) for account in accounts.values())
        orders = sum(len(account.get("orders", {})) for account in accounts.values())
        print(book, len(accounts), positions, orders)


if __name__ == "__main__":
    main()
