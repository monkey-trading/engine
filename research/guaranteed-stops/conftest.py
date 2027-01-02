"""Adds this directory to the import path so that the tests can import `gstops`."""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
