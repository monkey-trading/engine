"""Adds this study's directory to the import path, so that the tests can import `model` and `derive` by name."""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
