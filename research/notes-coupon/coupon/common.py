"""This module holds the inputs that the stages share: the genesis, the deployment's floor, the notes' limits and the sibling studies.

The study reads three sibling studies in place:

- `research/cap-calibration` provides the hourly house simulation and its client flow.
- `research/launch-caps` provides the `caps` package, which builds that simulation and flow at the launch pricing.
- `research/spread-calibration` provides the farming cost, in its `calib.carrot`.

This study's own code is named `coupon`.

This module does not run any simulation. `coupon/sim.py` does that."""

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

DAY_MS = 86_400_000  # The number of milliseconds in a day.
YEAR_DAYS = 365  # The number of days that the study counts in a year.


def use_launch_caps() -> None:
    """Puts `research/launch-caps` on the import path, so that its `caps` package can be imported.

    The functions `use` and `use_spread` of `caps.common` put the cap study's `model` and the spread study's `calib` on the
    path, when they are called."""
    if str(LAUNCH_CAPS) not in sys.path:
        sys.path.insert(0, str(LAUNCH_CAPS))


def use_spread_calibration() -> None:
    """Puts `research/spread-calibration` on the import path as well, so that its `calib` package can be imported."""
    use_launch_caps()
    from caps.common import use_spread

    use_spread()


def liquidity_floor() -> float:
    """Returns the staking liquidity floor that the deployment sets, in US dollars. It is the junior equity that distributions leave."""
    with DEPLOYMENT.open("rb") as fh:
        return float(tomllib.load(fh)["init_staking"]["liquidity_floor"])


def bounds() -> dict:
    """Returns the notes' limits as the engine states them in `crates/core/src/notes/mod.rs`.

    The coupon and the boost are in basis points. The coverage is in basis points of the junior equity. The notices are in
    days. Each range is a pair of its lowest and highest value, and `max_cut_notice_days` is a single value."""
    text = NOTES_SOURCE.read_text()

    def number(text: str) -> int:
        """Returns a Rust integer literal as an integer, and returns `N * DAY_MS` as `N`, which is a number of days."""
        text = re.sub(r"(?<=\d)_(?=\d)", "", text.strip())
        return int(text.split("*")[0]) if "DAY_MS" in text else int(text)

    def span(name: str) -> tuple[int, int]:
        m = re.search(rf"pub const {name}: RangeInclusive<[^>]*> = ([^.]+)\.\.=([^;]+);", text)
        return number(m.group(1)), number(m.group(2))

    return {"coupon_bps": span("COUPON_BPS"), "boost_bps": span("BOOST_BPS"), "coverage_bps": span("COVERAGE_BPS"),
            "redemption_notice_days": span("REDEMPTION_NOTICE_MS"),
            "max_cut_notice_days": int(re.search(r"MAX_CUT_NOTICE_MS: Millis = (\d+) \* DAY_MS", text).group(1))}


def redemption_notice_days() -> int:
    """Returns the redemption notice that the production genesis sets, in days."""
    with (REPO / "config" / "production-genesis.toml").open("rb") as fh:
        return tomllib.load(fh)["genesis"]["notes"]["redemption_notice_ms"] // DAY_MS
