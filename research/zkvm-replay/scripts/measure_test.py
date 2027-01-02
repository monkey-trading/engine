"""Tests the watchdog of `measure.py`.

The tests check three cases. A host without the sampler's tools is rejected before the command starts. A run
whose sampler fails is stopped, exits with 1 and is recorded as failed. A run that the sampler watched to
the end records no failure.

    python -I scripts/measure_test.py
"""

import json
import os
import sys
import tempfile
import time
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import measure  # noqa: E402


def run_measure(command, tools=()):
    """Runs `measure.main` on `command` with a new results file, and returns the exit code and the lines written.

    The argument `tools` is the list of tools that the test reports as missing from the host.
    """
    out = os.path.join(tempfile.mkdtemp(), "out.jsonl")
    argv = ["measure.py", "test-run", "1000000", out, *command]
    with mock.patch.object(sys, "argv", argv), mock.patch.object(measure, "missing_tools", return_value=list(tools)):
        try:
            measure.main()
            code = 0
        except SystemExit as stop:
            code = stop.code
    lines = [json.loads(line) for line in open(out)] if os.path.exists(out) else []
    return code, lines


class Measure(unittest.TestCase):
    def test_a_host_without_the_sampler_s_tools_refuses_before_starting_the_command(self):
        with mock.patch.object(measure.subprocess, "Popen") as popen:
            code, lines = run_measure([sys.executable, "-c", "pass"], tools=["pgrep"])
        self.assertIn("pgrep", str(code))
        self.assertEqual(lines, [])
        popen.assert_not_called()

    def test_a_sampler_that_fails_stops_the_command_and_records_the_run_as_failed(self):
        began = time.monotonic()
        with mock.patch.object(measure, "descendants", side_effect=FileNotFoundError("pgrep")):
            code, lines = run_measure([sys.executable, "-c", "import time; time.sleep(60)"])
        self.assertEqual(code, 1)
        self.assertLess(time.monotonic() - began, 30, "the command ran on")
        self.assertEqual(len(lines), 1)
        self.assertIn("FileNotFoundError", lines[0]["sampler_failed"])
        self.assertNotEqual(lines[0]["exit"], 0)

    def test_a_run_the_sampler_watched_to_the_end_records_no_failure(self):
        # The command runs for 2.5 seconds, which is longer than the sampler's one-second interval, so the
        # sampler takes at least one sample.
        code, lines = run_measure([sys.executable, "-c", "import time; time.sleep(2.5); print('{\"cycles\": 1}')"])
        self.assertEqual(code, 0)
        self.assertEqual((lines[0]["sampler_failed"], lines[0]["cycles"], lines[0]["exit"]), (None, 1, 0))
        self.assertGreater(lines[0]["peak_footprint_mib"], 0, "no sample was taken")

if __name__ == "__main__":
    unittest.main()
