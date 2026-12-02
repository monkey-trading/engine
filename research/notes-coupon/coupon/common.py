"""Shared inputs: the genesis, the deployment's floor, the notes' bounds and the sibling studies.

The hourly house simulation and its client flow are `research/cap-calibration`'s, built at the launch
pricing by `research/launch-caps`'s `caps` package, and the farming cost is `research/spread-calibration`'s
`calib.carrot`. This study's own code is `coupon`.
"""

import re
import sys
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parents[1]
RESEARCH = HERE.parent
REPO = RESEARCH.parent
RESULTS = HERE / "results"
DATA = HERE / "data"
LAUNCH_CAPS = RESEARCH / "launch-caps"
DEPLOYMENT = REPO / "ops" / "runbooks" / "production-deployment.toml"
NOTES_SOURCE = REPO / "crates" / "core" / "src" / "notes" / "mod.rs"

DAY_MS = 86_400_000
YEAR_DAYS = 365


def use_launch_caps() -> None:
    """Puts `research/launch-caps` on the import path, for its `caps` package, which puts the cap
    study's `model` and the spread study's `calib` on it."""
    if str(LAUNCH_CAPS) not in sys.path:
        sys.path.insert(0, str(LAUNCH_CAPS))


def use_spread_calibration() -> None:
    """Puts `research/spread-calibration` on the import path as well, for its `calib` package."""
    use_launch_caps()
    from caps.common import use_spread

    use_spread()


def liquidity_floor() -> float:
    """The staking liquidity floor the deployment sets, in USD: the junior equity distributions leave."""
    with DEPLOYMENT.open("rb") as fh:
        return float(tomllib.load(fh)["init_staking"]["liquidity_floor"])


def bounds() -> dict:
    """The notes' bounds as the engine states them (`crates/core/src/notes/mod.rs`): coupon and boost in
    bps, coverage in bps of the junior equity, notices in days."""
    text = NOTES_SOURCE.read_text()

    def number(text: str) -> int:
        """A Rust integer literal, or `N * DAY_MS` as N days."""
        text = re.sub(r"(?<=\d)_(?=\d)", "", text.strip())
        return int(text.split("*")[0]) if "DAY_MS" in text else int(text)

    def span(name: str) -> tuple[int, int]:
        m = re.search(rf"pub const {name}: RangeInclusive<[^>]*> = ([^.]+)\.\.=([^;]+);", text)
        return number(m.group(1)), number(m.group(2))

    return {"coupon_bps": span("COUPON_BPS"), "boost_bps": span("BOOST_BPS"), "coverage_bps": span("COVERAGE_BPS"),
            "redemption_notice_days": span("REDEMPTION_NOTICE_MS"),
            "max_cut_notice_days": int(re.search(r"MAX_CUT_NOTICE_MS: Millis = (\d+) \* DAY_MS", text).group(1))}


def redemption_notice_days() -> int:
    """The redemption notice the production genesis sets, in days."""
    with (REPO / "config" / "production-genesis.toml").open("rb") as fh:
        return tomllib.load(fh)["genesis"]["notes"]["redemption_notice_ms"] // DAY_MS
