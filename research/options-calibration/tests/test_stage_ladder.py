"""These tests check the `ladder` stage on small tables of its own.

They check how the weekly step is keyed to the daily step.
"""

import csv
import json

import numpy as np
import pytest

from opts import quote as Q
from opts import stage_bounds as SB
from opts import stage_ladder as SL

KINDS = ("hourly", "daily", "weekly")


def write(path, rows):
    with path.open("w", newline="") as fh:
        w = csv.DictWriter(fh, fieldnames=list(rows[0]))
        w.writeheader()
        w.writerows(rows)


@pytest.fixture
def tables(tmp_path, monkeypatch):
    for mod in (SL, SB):
        monkeypatch.setattr(mod, "RESULTS", tmp_path)
    n = 24 * 800
    ts = 3_600_000 * np.arange(n, dtype=np.int64)
    # The values run from 36 to 60.
    close = 36.0 + 24.0 * (np.arange(n) % 10) / 9.0
    monkeypatch.setattr(SL.io, "dvol", lambda cur, resolution: (ts, close, close))
    monkeypatch.setattr(Q.io, "dvol", lambda cur, resolution: (ts, close, close))
    short = {c: {"ratios": {"hourly": 0.6, "daily": 0.7, "weekly": 0.75}, "hour_profile": [1.0] * 24,
                 "core_over_implied": {k: 1.0 for k in KINDS}} for c in ("BTC", "ETH")}
    (tmp_path / "short.json").write_text(json.dumps(short))
    write(tmp_path / "short_shape_by_kind.csv", [{"currency": c, "kind": k, "skew": 0.0, "curv": 0.0} for c in ("BTC", "ETH") for k in KINDS])
    write(tmp_path / "jump_tails.csv", [{"currency": c, "horizon": k, "k": 1.0, "up": 0.15, "down": 0.15} for c in ("BTC", "ETH") for k in KINDS])
    derived = tmp_path / "derived"
    derived.mkdir()
    for c in ("BTC", "ETH"):
        for k in KINDS:
            np.save(derived / f"z_{c}_{k}.npy", np.linspace(-3.0, 3.0, 101))
    return derived


def test_every_weekly_row_is_a_whole_multiple_of_the_daily_row_at_its_level_and_alpha(tables):
    rows = SL.run(tables, {"BTC": 100_000.0, "ETH": 4_000.0})
    by = {(r["currency"], r["kind"], r["vol_regime"], r["alpha"], r["half_width_sd"]): r["step_usd"] for r in rows}
    weekly = [k for k in by if k[1] == "weekly"]
    assert len(weekly) == 2 * 3 * len(SL.ALPHAS) * len(SL.HALF_WIDTHS)
    for cur, _, lab, a, hw in weekly:
        w, d = by[(cur, "weekly", lab, a, hw)], by[(cur, "daily", lab, a, hw)]
        assert w >= d and w / d == pytest.approx(round(w / d))
