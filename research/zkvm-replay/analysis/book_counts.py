"""Prints the positions and resting orders in each captured book's state before its rollover, the file
`results/book-counts.txt` holds.

    python -I analysis/book_counts.py <captures dir> <book> ... > results/book-counts.txt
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
