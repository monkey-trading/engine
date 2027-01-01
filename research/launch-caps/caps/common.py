"""This module holds the inputs that the stages share: the genesis, and the sibling studies that this study runs.

This study reads code from three sibling studies in place:

- `research/cap-calibration` provides the hourly house simulation, its client flow and its price bars.
- `research/rogue-operator` provides the trade grids and the measure of an unpriced spell.
- `research/spread-calibration` provides the fee curves and the target flow.

The first two studies both name their code `model`, so a process can use only one of them. The call `use("cap")` or
`use("rogue")` puts that study first on the import path. The call `use_spread()` adds the third study, whose code is
named `calib`. This study's own code is named `caps`.

This module does not import any of those studies. It only sets the import path for the callers."""

import sys
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parents[1]
RESEARCH = HERE.parent
STUDIES = {"rogue": RESEARCH / "rogue-operator", "cap": RESEARCH / "cap-calibration"}
SPREAD = RESEARCH / "spread-calibration"
GENESIS = RESEARCH.parent / "config" / "production-genesis.toml"
RESULTS = HERE / "results"


def use(study: str) -> Path:
    """Puts `study`'s directory first on the import path, so that `model` is its package, and returns the directory.

    The function raises `RuntimeError` when the process has already put the other study on the path."""
    path = STUDIES[study]
    if any(str(p) in sys.path for name, p in STUDIES.items() if name != study):
        raise RuntimeError(f"a process imports one sibling study's `model`, not both: {study}")
    if str(path) not in sys.path:
        sys.path.insert(0, str(path))
    return path


def use_spread() -> None:
    """Puts `research/spread-calibration` on the import path, so that its `calib` package can be imported."""
    if str(SPREAD) not in sys.path:
        sys.path.append(str(SPREAD))


def genesis() -> dict:
    """Returns the `[genesis]` section of `config/production-genesis.toml`."""
    with GENESIS.open("rb") as fh:
        return tomllib.load(fh)["genesis"]
