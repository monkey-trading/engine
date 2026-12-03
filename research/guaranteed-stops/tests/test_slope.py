import numpy as np

from gstops import slope

GRID = np.array([10.0, 20, 30, 50, 75, 100, 150, 200, 300, 500, 1000])
BASE = 5.0


def loaded_from(costs: list[float]) -> np.ndarray:
    return np.array(costs, dtype=float)


def covered(loaded, at, top, base, milli, milli_slope_ok=True) -> bool:
    """Every priced distance in (dmin, top] has premium x 1.25 at or above its cost, with the continuous premium."""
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
    loaded = loaded_from([4, 5, 5.2, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0])  # costs fall below the base
    assert slope.fit_slope(GRID, loaded, 2, 10, BASE) == 1


def test_premium_arithmetic_is_the_engines():
    assert slope.premium_tenth(8.1, 2127, 30, 30) == 81
    assert slope.premium_tenth(8.1, 2127, 130, 30) == 81 + 213  # ceil(212.7)
    assert slope.premium_tenth(8.1, 1, 31, 30) == 82            # any rise rounds up to a tenth


def test_max_distance_stops_at_the_first_unpriced_distance():
    loaded = loaded_from([4, 5, 5.2, 5.3, 5.4, np.nan, 5.5, 5.6, 5.7, 5.8, 5.9])
    f = slope.fit(GRID, loaded, 2, BASE)
    assert GRID[f["top"]] == 75


def test_max_distance_stops_at_one_third_of_the_distance():
    # costs rise steeply: the slope needed at 200 puts its premium over a third of 200
    loaded = loaded_from([4, 5, 5.2, 8, 12, 20, 40, 120, 200, 300, 400])
    f = slope.fit(GRID, loaded, 2, BASE)
    top = GRID[f["top"]]
    assert f["premium_tenth"] / 10 <= top / 3
    wider = slope.fit_slope(GRID, loaded, 2, f["top"] + 1, BASE)
    assert slope.premium_tenth(BASE, wider, GRID[f["top"] + 1], GRID[2]) / 10 > GRID[f["top"] + 1] / 3 or f["top"] + 1 > 10
    assert top < 1000


def test_max_distance_stops_at_the_premium_ceiling():
    grid = np.array([100.0, 500, 1000, 2000, 3000])
    loaded = np.array([5.0, 6, 12, 16, 20])
    f = slope.fit(grid, loaded, 0, 5.0, share=10.0, ceiling=7.0)
    assert grid[f["top"]] == 500 and f["premium_tenth"] / 10 <= 7.0
    f = slope.fit(grid, np.array([5.0, 6, 7, 3000, 9]), 0, 5.0, share=10.0)
    assert grid[f["top"]] == 1000  # the ceiling of 1,000 bps ends it before 2,000


def test_fallback_is_the_minimum_distance_with_slope_one():
    loaded = loaded_from([4, 5, 5.2, np.nan, 6, 7, 8, 9, 10, 11, 12])
    f = slope.fit(GRID, loaded, 2, BASE)
    assert f["top"] == 2 and f["slope_milli"] == 1
    loaded = loaded_from([4, 5, 5.2, 900, 900, 900, 900, 900, 900, 900, 900])  # every wider distance costs too much
    f = slope.fit(GRID, loaded, 2, BASE)
    assert f["top"] == 2 and f["slope_milli"] == 1 and f["premium_tenth"] == 50
