"""Tests `proving.py`.

The tests check five behaviours. Only runs that exited cleanly count. Runs at one cycle count average into one
point. The fitted line runs through the smallest and the largest point. One distinct cycle count gives no line.
A proof's cycles come from the book that the proof was made on.

    python -I analysis/proving_test.py
"""

import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import proving  # noqa: E402


class Proving(unittest.TestCase):
    def test_only_runs_that_exited_cleanly_count(self):
        ok = {"exit": 0}
        self.assertTrue(proving.finished(ok))
        self.assertFalse(proving.finished({"exit": -9}))
        self.assertFalse(proving.finished({"exit": 0, "stopped_by_cap": True}))
        self.assertFalse(proving.finished({"exit": 0, "stopped_by_timeout": True}))
        self.assertFalse(proving.finished({"exit": 0, "sampler_failed": "FileNotFoundError: pgrep"}))
        self.assertFalse(proving.finished({"stopped_by_cap": False}))

    def test_runs_at_one_cycle_count_average_into_one_point(self):
        points = proving.average({10: [(100.0, 10.0), (140.0, 20.0)], 30: [(300.0, 30.0)]})
        self.assertEqual(points, [(10, 120.0, 15.0), (30, 300.0, 30.0)])

    def test_the_line_runs_through_the_smallest_and_the_largest_point(self):
        line = proving.fit([(10, 100.0, 10.0), (20, 150.0, 20.0), (30, 300.0, 30.0)])
        self.assertEqual((line["fixed"], line["per"], line["low"], line["high"]), (0.0, 10.0, 10, 30))
        self.assertEqual(line["busy"], 400.0 / 40.0)

    def test_one_distinct_cycle_count_gives_no_line_instead_of_a_division_by_zero(self):
        self.assertIsNone(proving.fit(proving.average({10: [(100.0, 10.0), (110.0, 11.0)]})))
        self.assertIsNone(proving.fit([]))


    def test_cycles_come_from_the_book_the_proof_was_made_on(self):
        cycles = {("order_open", "sp1-keccak"): (25, 27)}
        sp1 = {"run": "sp1-order-a100k", "witness": "a100k/order_open.pruned.bin"}
        self.assertEqual(proving.cycles_of(sp1, cycles), (25, 27))
        self.assertIsNone(proving.cycles_of({"run": "sp1-order-a1k", "witness": "a1k/order_open.pruned.bin"}, cycles))
        self.assertIsNone(proving.cycles_of({"run": "sp1-loop", "witness": "loop/rounds-20000.bin"}, cycles))
        self.assertEqual(proving.cycles_of({"run": "sp1-order-a100k-capped"}, cycles), (25, 27))
        self.assertEqual(proving.cycles_of({"run": "risc0-loop", "user_cycles": 3, "total_cycles": 4}, cycles), (3, 4))
        self.assertIsNone(proving.cycles_of({"run": "risc0-order"}, cycles))


if __name__ == "__main__":
    unittest.main()
