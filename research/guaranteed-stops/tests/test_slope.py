"""Tests `gstops.slope`. The tests cover the fitted slope, the maximum distance, the rounding of the premium, and the slope stage on a small fixture."""

import numpy as np

from gstops import slope

GRID = np.array([10.0, 20, 30, 50, 75, 100, 150, 200, 300, 500, 1000])
BASE = 5.0


def loaded_from(costs: list[float]) -> np.ndarray:
    return np.array(costs, dtype=float)


def covered(loaded, at, top, base, milli) -> bool:
    """Returns whether every priced distance above the distance at index `at` and up to the distance at index `top` has a premium times 1.25 at or above its cost.

    The premium here is the continuous one, which is not rounded to a tenth of a bp.
    """
    for i in range(at + 1, top + 1):
        p = base + milli / 1e4 * (GRID[i] - GRID[at])
        if p * 1.25 < loaded[i] - 1e-9:
            return False
    return True


def test_slope_covers_every_priced_distance_and_is_minimal():
    loaded = loaded_from([4, 5, 5.2, 6.5, 9, 7, 12, 14, 20, 30, 50])
    at = 2
    for top in (4, 7, 10):
        m = slope.fit_slope(GRID, loaded, at, top, BASE)
        assert covered(loaded, at, top, BASE, m)
        assert m > 1
        assert not covered(loaded, at, top, BASE, m - 1)


def test_slope_skips_unpriced_distances():
    loaded = loaded_from([4, 5, 5.2, 6.5, np.nan, 7, 12, 14, 20, 30, 50])
    m = slope.fit_slope(GRID, loaded, 2, 7, BASE)
    assert covered(np.nan_to_num(loaded), 2, 7, BASE, m)
    assert not covered(np.nan_to_num(loaded), 2, 7, BASE, m - 1)


def test_slope_rounds_up_to_an_integer_and_floors_at_one():
    assert slope.milli_up(0.12) == 1200
    assert slope.milli_up(0.12001) == 1201
    assert slope.milli_up(0.00001) == 1
    assert slope.milli_up(0.0) == 1
    loaded = loaded_from([4, 5, 5.2, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0])  # The costs fall below the base premium.
    assert slope.fit_slope(GRID, loaded, 2, 10, BASE) == 1


def test_premium_arithmetic_is_the_proposed_engine_form():
    assert slope.premium_tenth(8.1, 2127, 30, 30) == 81
    assert slope.premium_tenth(8.1, 2127, 130, 30) == 81 + 213  # The slope term is 212.7 tenths of a bp, which rounds up to 213.
    assert slope.premium_tenth(8.1, 1, 31, 30) == 82            # Any rise in distance rounds up to a tenth of a bp.


def test_max_distance_stops_at_the_first_unpriced_distance():
    loaded = loaded_from([4, 5, 5.2, 5.3, 5.4, np.nan, 5.5, 5.6, 5.7, 5.8, 5.9])
    f = slope.fit(GRID, loaded, 2, BASE)
    assert GRID[f["top"]] == 75


def test_max_distance_stops_at_one_third_of_the_distance():
    # The costs rise steeply, so the slope that is needed at 200 bps puts the premium above a third of 200 bps.
    loaded = loaded_from([4, 5, 5.2, 8, 12, 20, 40, 120, 200, 300, 400])
    f = slope.fit(GRID, loaded, 2, BASE)
    top = GRID[f["top"]]
    assert f["premium_tenth"] / 10 <= top / 3
    wider = slope.fit_slope(GRID, loaded, 2, f["top"] + 1, BASE)
    assert slope.premium_tenth(BASE, wider, GRID[f["top"] + 1], GRID[2]) / 10 > GRID[f["top"] + 1] / 3
    assert top < 1000


def test_max_distance_stops_at_the_premium_ceiling():
    grid = np.array([100.0, 500, 1000, 2000, 3000])
    loaded = np.array([5.0, 6, 12, 16, 20])
    f = slope.fit(grid, loaded, 0, 5.0, share=10.0, ceiling=7.0)
    assert grid[f["top"]] == 500 and f["premium_tenth"] / 10 <= 7.0
    f = slope.fit(grid, np.array([5.0, 6, 7, 3000, 9]), 0, 5.0, share=10.0)
    assert grid[f["top"]] == 1000  # At 2,000 bps the cost needs a premium of 2,400 bps, which is above the premium ceiling of 1,000 bps, so the maximum distance stays at 1,000 bps.


def test_fallback_is_the_minimum_distance_with_slope_one():
    loaded = loaded_from([4, 5, 5.2, np.nan, 6, 7, 8, 9, 10, 11, 12])
    f = slope.fit(GRID, loaded, 2, BASE)
    assert f["top"] == 2 and f["slope_milli"] == 1
    loaded = loaded_from([4, 5, 5.2, 900, 900, 900, 900, 900, 900, 900, 900])  # Every wider distance costs too much.
    f = slope.fit(GRID, loaded, 2, BASE)
    assert f["top"] == 2 and f["slope_milli"] == 1 and f["premium_tenth"] == 50


def test_qualification_uses_the_rounded_premium():
    # At slope 5825, the continuous premium at 50 bps is 16.65, which is within 50 / 3 = 16.667. The engine form gives 16.7, which is above it.
    grid, loaded = np.array([30.0, 50]), np.array([5.0, 20.8125])
    f = slope.fit(grid, loaded, 0, 5.0)
    assert f["top"] == 0
    assert slope.fit_slope(grid, loaded, 0, 1, 5.0) == 5825
    assert slope.premium_tenth(5.0, 5825, 50, 30) == 167
    # A slightly lower loaded cost qualifies, at slope 5800 and an engine premium of 16.6.
    f = slope.fit(grid, np.array([5.0, 20.75]), 0, 5.0)
    assert f["top"] == 1 and f["premium_tenth"] == 166


def test_round_up_tenth():
    assert slope.round_up_tenth(8.00063) == 8.1
    assert slope.round_up_tenth(8.1) == 8.1
    assert slope.round_up_tenth(11.4261) == 11.5


def test_slope_rows_on_a_three_market_fixture():
    from gstops import sim, stages

    grid = sim.DISTANCES * 1e4
    costs = {"AAA": {30: 8.00063, 50: 9.0, 75: 12.0}, "BBB": {30: 8.0, 50: 9.0}, "CCC": {150: 30.0, 175: 31.0}}
    rows = []
    for sym, c in costs.items():
        for d in grid:  # The committed CSV holds 175 where the grid holds 175.00000000000003.
            rows.append({"symbol": sym, "distance_bps": int(round(d)), "loaded_bps": c.get(int(round(d)), "")})
    premium_rows = [{"symbol": s, "asset_class": "x", "min_distance_bps": m, "premium_bps": p, "max_distance_bps": m}
                    for s, m, p in (("AAA", 30.0, 8.00063), ("BBB", 30.0, 8.0), ("CCC", 150.0, 30.0))]
    out = {r["symbol"]: r for r in stages.slope_rows(premium_rows, rows)}
    a, b, c = out["AAA"], out["BBB"], out["CCC"]
    # AAA: the base premium rounds up to 8.1. The distance 75 bps binds, with (12 / 1.25 - 8.1) / 45 = 0.0333, which gives 334 milli. The unrounded base would give 356.
    assert a["base_premium_bps"] == 8.1 and a["slope_milli"] == 334 and a["max_distance_bps"] == 75.0
    assert a["premium_at_max_bps"] == 9.7 and a["priced_distances_used"] == 2
    # BBB: the distances after 50 bps are unpriced, and the costs are under the base premium, so the slope is the minimum.
    assert b["slope_milli"] == 1 and b["max_distance_bps"] == 50.0 and b["priced_distances_used"] == 1
    # CCC: the cell at 175 bps is found whichever way the floating-point grid distance is written.
    assert round(c["max_distance_bps"], 6) == 175.0 and c["slope_milli"] == 1 and c["priced_distances_used"] == 1
    assert c["premium_at_max_bps"] == 30.1 and c["fixed_premium_max_distance_bps"] == 150.0


def test_stage_slope_reads_the_premium_files_and_writes_slope_csv(tmp_path, monkeypatch):
    from gstops import io, sim, stages

    monkeypatch.setattr(io, "RESULTS", tmp_path)
    io.write_rows("premium.csv", [{"symbol": "AAA", "asset_class": "x", "min_distance_bps": 30, "premium_bps": 8.00063, "max_distance_bps": 30}])
    costs = {30: 8.00063, 50: 9.0, 75: 12.0}
    io.write_rows("premium_curves.csv", [{"symbol": "AAA", "distance_bps": int(round(d)), "loaded_bps": costs.get(int(round(d)), "")} for d in sim.DISTANCES * 1e4])
    stages.stage_slope()
    (row,) = io.read_rows("slope.csv")
    assert row["symbol"] == "AAA" and row["base_premium_bps"] == 8.1 and row["slope_milli"] == 334
    assert row["max_distance_bps"] == 75 and row["premium_at_max_bps"] == 9.7 and row["fixed_premium_max_distance_bps"] == 30
