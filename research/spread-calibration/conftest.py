"""Puts the study's directory on the import path, so that the tests can import `calib` and `run`."""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
