from types import SimpleNamespace

import numpy as np

from gstops import io, sim, stages

# stressed-to-normal cost ratio of each fake market at each stress quantile (levels 1 and 2)
RATIO = {"AAA": {0.98: 1.0, 0.995: 3.0}, "BBB": {0.98: 1.0, 0.995: 1.0}, "CCC": {0.98: 1.0, 0.995: 3.0}}
LOADED = {"AAA": 9.9, "BBB": 1e6, "CCC": 9.9}   # bps at every distance; BBB's meets no share of any distance
CLASS = {"AAA": "a", "BBB": "b", "CCC": "a"}
BASE = {"AAA": 30, "BBB": 100, "CCC": 30}         # normal minimum distances in bps
SLOPED = {"AAA": 30, "BBB": 1000, "CCC": 1000}    # `slope.csv` maxima
FIXED = {"AAA": 100, "BBB": 100, "CCC": 100}      # `premium.csv` maxima, which differ from them


def fixture(tmp_path, monkeypatch):
    monkeypatch.setattr(io, "RESULTS", tmp_path)
    syms = list(CLASS)
    io.write_rows("premium.csv", [{"symbol": s, "share_used": 1 / 3, "min_distance_bps": BASE[s], "max_distance_bps": FIXED[s]} for s in syms])
    io.write_rows("slope.csv", [{"symbol": s, "max_distance_bps": SLOPED[s]} for s in syms])
    io.write_rows("premium_curves.csv", [{"symbol": s, "distance_bps": round(d * 1e4, 4), "loaded_bps": LOADED[s]} for s in syms for d in sim.DISTANCES])
    monkeypatch.setattr(stages.tracks, "hourly_tracks", lambda: [SimpleNamespace(symbol=s, asset_class=CLASS[s]) for s in syms])
    monkeypatch.setattr(stages.inputs, "spreads_bps", lambda markets: {s: 0.0 for s in syms})
    monkeypatch.setattr(stages, "launch_markets", lambda: [{"symbol": s, "min_level_distance_bps": 0} for s in syms])
    monkeypatch.setattr(stages, "stress_mask", lambda q: q)
    monkeypatch.setattr(stages, "point_curve", lambda t, q, spread: (np.ones(len(sim.DISTANCES)) * (1.0 if q is None else RATIO[t.symbol][q]), 5))


def test_stress_stage_reads_the_proposed_maxima_and_refuses_by_the_rule(tmp_path, monkeypatch):
    fixture(tmp_path, monkeypatch)
    stages.stage_stress()
    rows = {(r["symbol"], r["level"]): r for r in io.read_rows("stress_widening_markets.csv")}
    # AAA level 1 widens to exactly its maximum, 30 bps: not refused; level 2 widens to 100 bps, over it
    assert rows["AAA", 1]["min_distance_bps"] == 30 and rows["AAA", 1]["max_distance_bps"] == 30 and rows["AAA", 1]["refused"] is False
    assert rows["AAA", 2]["min_distance_bps"] == 100 and rows["AAA", 2]["refused"] is True
    # BBB has no priced distance, so it takes the grid's widest, equal to its maximum, and is refused as unpriced
    assert rows["BBB", 1]["priced"] is False and rows["BBB", 1]["min_distance_bps"] == 1000
    assert rows["BBB", 1]["max_distance_bps"] == 1000 and rows["BBB", 1]["refused"] is True
    # CCC is as AAA but with a wide maximum, which the fixed-premium file would have narrowed to 100
    assert rows["CCC", 2]["max_distance_bps"] == 1000 and rows["CCC", 2]["refused"] is False
    classes = {(r["asset_class"], r["level"]): r for r in io.read_rows("stress_widening.csv")}
    assert (classes["a", 1]["markets"], classes["a", 1]["refused"], classes["a", 2]["refused"]) == (2, 0, 1)
    assert (classes["b", 1]["unpriced"], classes["b", 1]["refused"], classes["b", 2]["refused"]) == (1, 1, 1)
    # the proposed multiples: class a at level 2 is 3.5x its 30 bps, 105 bps, over AAA's 30 and under CCC's 1,000
    assert classes["a", 2]["proposed_multiple"] == 3.5 and classes["a", 2]["refused_at_proposed"] == 1
    assert classes["a", 1]["refused_at_proposed"] == 0 and classes["b", 1]["refused_at_proposed"] == 0
