"""Computes each launch market's hourly statistics from pinned inputs, and the conditional gap sweep.

The study calibrates close-spread ceilings from hourly bars that the exposure-cap study in
`research/cap-calibration/` derives. This module reads those bars and the launch genesis, and it splits the bars into
a calibration sample, the first 78 weeks, and a validation sample, the remaining 24 weeks. For each market and
sample it computes the active hours, the hourly tail of the in-bar move, and a bootstrap interval of that tail.

The hourly bars, the genesis inventory and three files of the exposure-cap study are each pinned by a SHA-256
digest. The module raises `ValueError` when one of them differs from its pin, so a result never silently comes from
other data.

Run as a script, the module writes `results/market_statistics.json` and `results/conditional_gap_sweep.csv.gz`.

The module does not propose ceilings, which `calibrate.py` does with `ceilings.py`.
"""

import hashlib
import csv
import gzip
import io
import json
import runpy
from datetime import datetime, timedelta
from pathlib import Path

import numpy as np

ROOT = Path(__file__).resolve().parent
REPO = ROOT.parents[1]
# The engine revision that the study was computed at. `results/market_statistics.json` records it as `engine_revision`.
PIN = "41a9ef4a52cb26ac592c5a0e372f610d8d1ba067"
# The genesis file also has calendars and contract rolls that this study does not read. The pin is therefore the
# SHA-256 of the canonical JSON of what the study reads, which is the protocol parameters and the market inventory.
INVENTORY_SHA256 = "1cb6d3fc29eec527183cb9aa0b3a21f9fcc770b0bd4b777cf1eb543c9f9ef761"
# The SHA-256 of the hourly bars file `research/cap-calibration/data/derived/hourly_bars.npz`.
BARS_SHA256 = "d742bab6c751e97338bbb82d7801f22aec3a5bed7d01904b7dcdd9ed076ec522"
# The SHA-256 of each file of the exposure-cap study that produces the bars. A change to one of these files,
# including to its comments, changes its hash and makes `build` raise `ValueError`.
SOURCE_HASHES = {
    "catalogue.py": "90bda1cc31a5b885318a7d475a4095c464ee589f79fec7b78028fa9294ae1f9c",
    "derive/markets.py": "32629c08a2adcb27109f4dddd529828ccc81421fd583245e673d9108d1edd428",
    "fetch/markets.py": "11d775b4a2fb9bbb226abf79c6d8f3484b60a035e31fc0058aedcf0d41fba855",
}
# The number of weeks of the grid that form the calibration sample. The grid has 102 weeks, and the rest is the
# validation sample.
CALIBRATION_WEEKS = 78
# The seed and the number of samples of the weekly block bootstrap.
BOOTSTRAP_SEED = 147
BOOTSTRAP_SAMPLES = 200


def digest(path):
    """Returns the SHA-256 of the file at `path`, as hexadecimal text."""
    return hashlib.sha256(path.read_bytes()).hexdigest()


def verify(path, expected):
    """Returns the SHA-256 of the file at `path` when it equals `expected`, and raises `ValueError` otherwise."""
    actual = digest(path)
    if actual != expected:
        raise ValueError(f"input changed: {path}: expected {expected}, got {actual}")
    return actual


def inventory_digest(genesis_path):
    """Returns the SHA-256 of the parameters and market fields that the calibration reads from the genesis file.

    The digest leaves out each market's schedule, contracts and financing, so a change to a comment or a calendar
    does not change it.
    """
    catalogue = runpy.run_path(str(REPO / "research/cap-calibration/catalogue.py"))
    used = [{key: value for key, value in market.items() if key not in ("schedule", "contracts", "financing")}
            for market in catalogue["load_genesis"](genesis_path)["markets"]]
    params = catalogue["load_genesis"](genesis_path)["params"]
    text = json.dumps({"params": params, "markets": used}, sort_keys=True, separators=(",", ":"))
    return hashlib.sha256(text.encode()).hexdigest()


def summarize(rows, unit):
    """Returns the statistics of one market's hourly bars `rows`, in bps, for one sample.

    A closed hour, marked by the smallest `int32` in its first column, is skipped and is not filled in. The in-bar
    move is the fourth column, the bar's close against its own open. The gap is the first column, the open against
    the previous close, and the result reports it apart.

    The result has the number of active hours, the 99th percentile and the maximum of the absolute in-bar move, the
    largest absolute gap, and the bootstrap interval from `uncertainty`. When no hour is active, the result has
    zero active hours and `None` for the percentile and the gap.
    """
    active = rows[:, 0] != np.iinfo(np.int32).min
    values = rows[active].astype(np.float64) / unit
    if not len(values):
        return {"active_hours": 0, "abs_hourly_p99_bps": None, "abs_gap_max_bps": None}
    returns = np.expm1(values[:, 3]) * 10_000
    gaps = np.abs(np.expm1(values[:, 0]) * 10_000)
    return {
        "active_hours": len(values),
        "abs_hourly_p99_bps": float(np.quantile(np.abs(returns), 0.99, method="higher")),
        "abs_hourly_max_bps": float(np.max(np.abs(returns))),
        "abs_gap_max_bps": float(gaps.max()),
        "hourly_p99_week_block_bootstrap": uncertainty(rows, unit),
        "return_definition": "in-bar move: close against the bar's own open; the open-against-previous-close gap is excluded and reported separately",
        "warning": "transformed hourly proxy; not execution-scale or uncensored gap evidence",
    }


def uncertainty(rows, unit):
    """Returns the weekly block bootstrap interval of the hourly 99th percentile of the absolute in-bar move.

    The function draws whole weeks of 168 hours with replacement, for `BOOTSTRAP_SAMPLES` samples, and takes the
    99th percentile of each sample. The interval is from the 2.5th to the 97.5th percentile of those estimates.
    It is exploratory. It is not a guarantee about risk.

    Returns `None` when `rows` is shorter than one week, is not a whole number of weeks, or has no active hour in any
    sample.
    """
    if len(rows) < 168 or len(rows) % 168:
        return None
    weeks = rows.reshape(-1, 168, 4)
    generator = np.random.default_rng(BOOTSTRAP_SEED)
    estimates = []
    for _ in range(BOOTSTRAP_SAMPLES):
        sampled = weeks[generator.integers(0, len(weeks), size=len(weeks))].reshape(-1, 4)
        active = sampled[sampled[:, 0] != np.iinfo(np.int32).min].astype(np.float64)
        if len(active):
            returns = np.abs(np.expm1(active[:, 3] / unit)) * 10_000
            estimates.append(float(np.quantile(returns, 0.99, method="higher")))
    if not estimates:
        return None
    return {
        "p025_bps": float(np.quantile(estimates, 0.025, method="lower")),
        "p975_bps": float(np.quantile(estimates, 0.975, method="higher")),
        "replicates": len(estimates),
        "seed": BOOTSTRAP_SEED,
        "replicate_sha256": hashlib.sha256(json.dumps(estimates, separators=(",", ":")).encode()).hexdigest(),
        "limitation": "week-block stationarity assumed; not unseen-tail, proxy or missing-feed uncertainty",
    }


def build():
    """Returns the statistics of every launch market, after it has checked each input against its pin.

    Each market has the statistics of the calibration and the validation samples. The result also has the input
    hashes, the genesis protocol parameters and the dates that split the samples.

    Raises `ValueError` when an input differs from its pin, or when the hourly grid does not have the pinned shape
    or lacks a launch market.
    """
    genesis = REPO / "config/production-genesis.toml"
    bars_path = REPO / "research/cap-calibration/data/derived/hourly_bars.npz"
    actual = inventory_digest(genesis)
    if actual != INVENTORY_SHA256:
        raise ValueError(f"genesis inventory changed: expected {INVENTORY_SHA256}, got {actual}")
    hashes = {"genesis_inventory": actual, "genesis_file_informational": digest(genesis),
              "bars": verify(bars_path, BARS_SHA256)}
    for relative, expected in SOURCE_HASHES.items():
        hashes[relative] = verify(REPO / "research/cap-calibration" / relative, expected)
    catalogue = runpy.run_path(str(REPO / "research/cap-calibration/catalogue.py"))
    markets = catalogue["launch_markets"](genesis)
    cutoff = CALIBRATION_WEEKS * 168
    with np.load(bars_path, allow_pickle=False) as data:
        symbols = data["symbols"].tolist()
        bars = data["bars"]
        unit = float(data["unit"])
        # The pinned bars also hold markets that the launch genesis defers, so each launch market reads the column
        # of its own symbol.
        wanted = [m["symbol"] for m in markets]
        if bars.shape != (102 * 168, len(symbols), 4) or not set(wanted) <= set(symbols):
            raise ValueError("market inventory or hourly grid does not match pinned source")
        columns = [symbols.index(symbol) for symbol in wanted]
        if not np.isfinite(unit) or unit <= 0:
            raise ValueError("invalid log-return unit")
        results = []
        for index, market in zip(columns, markets):
            source, ticker, proxy_note = market.pop("series")
            results.append({
                "market": market,
                "source": source,
                "ticker": ticker,
                "instrument_note": proxy_note,
                "resolution": "1h transformed log returns, units 1e-6; grid UTC",
                "calibration": summarize(bars[:cutoff, index], unit),
                "validation": summarize(bars[cutoff:, index], unit),
            })
        return {
            "engine_revision": PIN,
            "input_sha256": hashes,
            "week0_utc": str(data["week0"]),
            "validation_start_utc": (datetime.fromisoformat(str(data["week0"]))
                                     + timedelta(weeks=CALIBRATION_WEEKS)).isoformat(),
            "end_exclusive_utc": (datetime.fromisoformat(str(data["week0"]))
                                  + timedelta(weeks=102)).isoformat(),
            "calibration_weeks": CALIBRATION_WEEKS,
            "validation_weeks": 102 - CALIBRATION_WEEKS,
            "split_rule": "chronological; grid established before any parameter selection",
            "protocol_params": catalogue["load_genesis"](genesis)["params"],
            "markets": results,
        }


if __name__ == "__main__":
    output = ROOT / "results/market_statistics.json"
    result = build()
    output.parent.mkdir(exist_ok=True)
    output.write_text(json.dumps(result, indent=2, allow_nan=False) + "\n")
    sweep = runpy.run_path(str(ROOT / "sweep.py"))
    ceilings = runpy.run_path(str(ROOT / "ceilings.py"))
    with (ROOT / "results/conditional_gap_sweep.csv.gz").open("wb") as raw_output, \
            gzip.GzipFile(filename="", mode="wb", fileobj=raw_output, mtime=0) as compressed, \
            io.TextIOWrapper(compressed, encoding="utf-8", newline="") as handle:
        writer = None
        count = 0
        for market in result["markets"]:
            params = result["protocol_params"]
            toxicity = ceilings["top_toxicity_bps"](params)
            rows = sweep["frontier"](market, params["profit_fee_bps"], params["closeout_level_bps"], toxicity)
            if writer is None:
                writer = csv.DictWriter(handle, fieldnames=list(rows[0]), lineterminator="\n")
                writer.writeheader()
            writer.writerows(rows)
            count += len(rows)
    print(f"{len(result['markets'])} markets audited; statistics written: {output}")
    print(f"{count} conditional gap/cost scenarios; no scenario frequency is a probability")
