"""Lists the launch markets from the production genesis and the public price series that stands in for each.

The genesis file is the source of truth for margins, caps and financing. `SERIES` maps each launch
symbol to the public series that stands in for the symbol's venue price. Where the series differs
from the venue, `SERIES` also gives the reason.

This module fetches no data. `fetch/markets.py` pulls the series, and `derive/markets.py` builds the
model's datasets from them.
"""

import tomllib
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
GENESIS = REPO / "config" / "production-genesis.toml"

# Maps each launch symbol to a tuple of the source, the ticker and a note.
SERIES = {
    "BTC-USD": ("binance", "BTCUSDT", "Binance spot, USDT quote"),
    "ETH-USD": ("binance", "ETHUSDT", "Binance spot, USDT quote"),
    "SOL-USD": ("binance", "SOLUSDT", "Binance spot, USDT quote"),
    "EUR-USD": ("yahoo", "EURUSD=X", "spot FX"),
    "GBP-USD": ("yahoo", "GBPUSD=X", "spot FX"),
    "USD-JPY": ("yahoo", "JPY=X", "spot FX"),
    "AUD-USD": ("yahoo", "AUDUSD=X", "spot FX"),
    "US500": ("yahoo", "ES=F", "CME E-mini S&P 500 front month"),
    "US100": ("yahoo", "NQ=F", "CME E-mini Nasdaq-100 front month"),
    "US30": ("yahoo", "YM=F", "CBOT E-mini Dow front month"),
    "DE40": ("yahoo", "^GDAXI", "DAX cash index; the venue's future trades longer hours, so gaps are overstated"),
    "UK100": ("yahoo", "^FTSE", "FTSE 100 cash index; the venue's future trades longer hours, so gaps are overstated"),
    "JP225": ("yahoo", "NIY=F", "CME Nikkei 225 yen future, near the venue's day and night sessions"),
    "XAU-USD": ("yahoo", "GC=F", "COMEX gold front month"),
    "XAG-USD": ("yahoo", "SI=F", "COMEX silver front month"),
    "WTI": ("yahoo", "CL=F", "NYMEX WTI front month"),
    "BRENT": ("yahoo", "BZ=F", "NYMEX Brent last-day future, front month"),
    "AAPL": ("yahoo", "AAPL", "NYSE/Nasdaq regular session"),
    "MSFT": ("yahoo", "MSFT", "regular session"),
    "NVDA": ("yahoo", "NVDA", "regular session"),
    "AMZN": ("yahoo", "AMZN", "regular session"),
    "GOOGL": ("yahoo", "GOOGL", "regular session"),
    "META": ("yahoo", "META", "regular session"),
    "TSLA": ("yahoo", "TSLA", "regular session"),
    "AVGO": ("yahoo", "AVGO", "regular session"),
    "BRK.B": ("yahoo", "BRK-B", "regular session"),
    "JPM": ("yahoo", "JPM", "regular session"),
    "V": ("yahoo", "V", "regular session"),
    "MA": ("yahoo", "MA", "regular session"),
    "LLY": ("yahoo", "LLY", "regular session"),
    "JNJ": ("yahoo", "JNJ", "regular session"),
    "XOM": ("yahoo", "XOM", "regular session"),
    "WMT": ("yahoo", "WMT", "regular session"),
    "COST": ("yahoo", "COST", "regular session"),
    "NFLX": ("yahoo", "NFLX", "regular session"),
    "AMD": ("yahoo", "AMD", "regular session"),
    "ORCL": ("yahoo", "ORCL", "regular session"),
}

# Maps each launch symbol to the same market on Hyperliquid, on the main dex or on a
# builder-deployed dex. The market's traded volume there sets its share of the model's market mix.
# A launch market with no listing here takes the smallest volume of the listed markets in its
# asset class (`derive/markets.py`, `market_mix`).
HYPERLIQUID = {
    "BTC-USD": "BTC",
    "ETH-USD": "ETH",
    "SOL-USD": "SOL",
    "EUR-USD": "xyz:EUR",
    "GBP-USD": "xyz:GBP",
    "USD-JPY": "xyz:JPY",
    "US500": "xyz:SP500",
    "US100": "xyz:XYZ100",
    "JP225": "xyz:JP225",
    "XAU-USD": "xyz:GOLD",
    "XAG-USD": "xyz:SILVER",
    "WTI": "xyz:CL",
    "BRENT": "xyz:BRENTOIL",
    "AAPL": "xyz:AAPL",
    "MSFT": "xyz:MSFT",
    "NVDA": "xyz:NVDA",
    "AMZN": "xyz:AMZN",
    "GOOGL": "xyz:GOOGL",
    "META": "xyz:META",
    "TSLA": "xyz:TSLA",
    "AVGO": "xyz:AVGO",
    "LLY": "xyz:LLY",
    "COST": "xyz:COST",
    "NFLX": "xyz:NFLX",
    "AMD": "xyz:AMD",
    "ORCL": "xyz:ORCL",
}

# Maps a launch symbol to the FRED id of an official daily series. The series cross-checks the public
# price series, and it also supplies the daily history for that symbol (`derive/markets.py`).
FRED_CHECKS = {
    "EUR-USD": "DEXUSEU",
    "GBP-USD": "DEXUSUK",
    "USD-JPY": "DEXJPUS",
    "AUD-USD": "DEXUSAL",
    "US500": "SP500",
    "US100": "NASDAQ100",
    "US30": "DJIA",
    "JP225": "NIKKEI225",
    "WTI": "DCOILWTICO",
    "BRENT": "DCOILBRENTEU",
}

# Maps each financing benchmark to its FRED id. The rates of the other benchmarks are assumptions,
# which the README states and `derive/markets.py` sets in `ASSUMED_BPS`.
FRED_BENCHMARKS = {"SOFR": "SOFR", "SONIA": "IUDSOIA", "ESTR": "ECBESTRVOLWGTTRMDMNRT"}


def load_genesis(path: Path = GENESIS) -> dict:
    with path.open("rb") as fh:
        return tomllib.load(fh)["genesis"]


def launch_markets(path: Path = GENESIS) -> list[dict]:
    """Returns the genesis markets, each with its `SERIES` tuple added under the key `series`.

    Raises `ValueError` when a genesis symbol has no entry in `SERIES`.
    """
    markets = load_genesis(path)["markets"]
    missing = [m["symbol"] for m in markets if m["symbol"] not in SERIES]
    if missing:
        raise ValueError(f"no price series for {missing}")
    return [dict(m, series=SERIES[m["symbol"]]) for m in markets]


# The planned margin bands for BTC-USD and ETH-USD are 1% up to $2M of notional, 2% up to $10M and
# 5% above. The production genesis lists the same bands for both markets. SOL-USD keeps its genesis
# bands. The retained-NAV study runs the planned bands, the previous bands and the genesis bands.
PLANNED_CRYPTO_SYMBOLS = ("BTC-USD", "ETH-USD")
PLANNED_CRYPTO_TIERS = [{"up_to": "2000000", "bps": 100}, {"up_to": "10000000", "bps": 200}, {"bps": 500}]
PREVIOUS_CRYPTO_TIERS = [{"up_to": "1000000", "bps": 100}, {"bps": 2000}]  # the bands that the planned bands replace: 1% up to $1M and 20% above
