"""Tests of `proving.py`'s selection of runs and its line: `python -I analysis/proving_test.py`."""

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


if __name__ == "__main__":
    unittest.main()
