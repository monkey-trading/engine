"""Locates the launch markets and the two sibling studies that this study builds on.

The study needs the tick-level price paths, the stratified sample of hours and the attack models of
`research/rogue-operator`. It also needs the hourly bars, the client flow and the house simulation of
`research/cap-calibration`. Both of those studies name their Python package `model`. A process can
therefore import only one of them. `use("rogue")` or `use("cap")` puts the chosen study first on the
import path. This study's own code is the `calib` package.

This module does not load any study's data. The scripts that need the data load it themselves.
"""

import sys
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parents[1]
RESEARCH = HERE.parent
STUDIES = {"rogue": RESEARCH / "rogue-operator", "cap": RESEARCH / "cap-calibration"}
GENESIS = RESEARCH.parent / "config" / "production-genesis.toml"
CRYPTO = ("BTC-USD", "ETH-USD", "SOL-USD")


def use(study: str) -> Path:
    """Puts `study`'s directory first on the import path, so that `model` is that study's package.

    Returns the study's directory. Raises `RuntimeError` when the other study's directory is already on the
    import path, because the two studies' `model` packages cannot be imported by one process.
    """
    path = STUDIES[study]
    other = [p for name, p in STUDIES.items() if name != study]
    if any(str(p) in sys.path for p in other):
        raise RuntimeError(f"a process imports one sibling study's `model`, not both: {study}")
    if str(path) not in sys.path:
        sys.path.insert(0, str(path))
    return path


def genesis_markets() -> list[dict]:
    """Returns the markets of the production genesis, one table for each `[[genesis.markets]]` entry."""
    with GENESIS.open("rb") as fh:
        return tomllib.load(fh)["genesis"]["markets"]
