"""Writes the config of the dev node whose log the recordings are compared with.

The config is `config/dev.toml` with the crypto markets priced from the live venues. The venues are connected in the way
that production connects to them (`config/release/production.toml`). Coinbase is read on Advanced Trade and on Exchange,
and Kraken on two connections. The markets are BTC-USD, ETH-USD and SOL-USD.

The script adds SOL-USD as market 3, with ETH-USD's dev terms. Those terms include the production price rule, which sets
`max_age_ms` to 1000, `max_divergence_bps` to 25 and `min_sources` to 2. The script sets SOL-USD's `house_cap_floor` to
100000. It also gives SOL-USD a close-spread ceiling of 30 basis points, the same as ETH-USD's dev ceiling.

The node's own files go under `<data dir>`. Its API and its metrics listen on ports that no other dev node uses. Its log
segments and its checkpoints each cover 10,000 commands. Its history index retains two days.

Usage: python -I fetch/node_config.py <config/dev.toml> <out config> <data dir>
Then:  engine run --config <out config>

The script does not start the node. It does not record the venues' books, which `fetch/record_venues.py` does.
"""

import re
import sys
from pathlib import Path

CRYPTO = '[{ market = 1, symbol = "%s" }, { market = 2, symbol = "%s" }, { market = 3, symbol = "%s" }]'
CONNECTIONS = f'''[[feeds.venues.connections]]
venue = "coinbase"
url = "wss://advanced-trade-ws.coinbase.com"
symbols = {CRYPTO % ("BTC-USD", "ETH-USD", "SOL-USD")}

[[feeds.venues.connections]]
venue = "kraken"
url = "wss://ws.kraken.com/v2"
symbols = {CRYPTO % ("BTC/USD", "ETH/USD", "SOL/USD")}

[[feeds.venues.connections]]
venue = "coinbase_exchange"
url = "wss://ws-feed.exchange.coinbase.com"
symbols = {CRYPTO % ("BTC-USD", "ETH-USD", "SOL-USD")}

[[feeds.venues.connections]]
venue = "kraken"
url = "wss://ws.kraken.com/v2?connection=2"
symbols = {CRYPTO % ("BTC/USD", "ETH/USD", "SOL/USD")}

'''


def node_config(text: str, data: str) -> str:
    """Returns the text of `config/dev.toml` with these changes.

    The changes move the API to port 18480 and the metrics to port 19480. They put the log, history and alerts
    directories under the directory `data`, set segments and checkpoints to 10,000 commands each, and set the history
    retention to two days. They switch the feed provider to `venues`, replace the venue connections with four, and add
    SOL-USD as market 3 with a close-spread ceiling.

    A replacement of a single line changes the first matching line.

    Error cases:
    - A replacement of a single line matches no line.
    - The venue connections are not Coinbase then Kraken.
    - No ETH-USD market 2 is listed.
    - The close-spread ceiling for market 2 does not appear exactly once.

    Each error case raises ValueError.
    """
    def sub(pattern, replacement):
        nonlocal text
        text, n = re.subn(pattern, replacement, text, count=1, flags=re.M)
        if n != 1:
            raise ValueError(f"dev.toml has no line matching {pattern!r}")

    sub(r'^listen = "127.0.0.1:8080"$', 'listen = "127.0.0.1:18480"')
    sub(r'^log_dir = "data/dev/log"$', f'log_dir = "{data}/log"')
    sub(r"^segment_commands = 1000$", "segment_commands = 10000")
    sub(r"^checkpoint_every = 1000$", "checkpoint_every = 10000")
    sub(r'^dir = "data/dev/history"$', f'dir = "{data}/history"')
    sub(r'^retention = "365d"$', 'retention = "2d"')
    sub(r'^listen = "127.0.0.1:9464"$', 'listen = "127.0.0.1:19480"')
    sub(r'dir = "data/dev/alerts"', f'dir = "{data}/alerts"')
    sub(r'^provider = "mock" # "venues" streams live quotes from \[feeds.venues\]$', 'provider = "venues"')

    connections = re.search(
        r'\[\[feeds\.venues\.connections\]\]\nvenue = "coinbase".*?\n\n\[\[feeds\.venues\.connections\]\]\nvenue = "kraken".*?\n\n',
        text,
        flags=re.S,
    )
    if not connections:
        raise ValueError("dev.toml's venue connections are not Coinbase then Kraken")
    text = text[: connections.start()] + CONNECTIONS + text[connections.end() :]

    eth = re.search(r'\[\[genesis\.markets\]\]\nid = 2\nsymbol = "ETH-USD"\n.*?\n\n', text, flags=re.S)
    if not eth:
        raise ValueError("dev.toml lists no ETH-USD market 2")
    sol = eth.group(0).replace('id = 2\nsymbol = "ETH-USD"', 'id = 3\nsymbol = "SOL-USD"')
    sol = re.sub(r'house_cap_floor = "\d+"', 'house_cap_floor = "100000"', sol)
    text = text[: eth.end()] + sol + text[eth.end() :]

    ceiling = "[[genesis.close_spread_ceilings]]\nmarket = 2\nmax_close_spread_bps = 30\n\n"
    if text.count(ceiling) != 1:
        raise ValueError("dev.toml has no single close-spread ceiling for market 2")
    return text.replace(ceiling, ceiling + "[[genesis.close_spread_ceilings]]\nmarket = 3\nmax_close_spread_bps = 30\n\n")


if __name__ == "__main__":
    source, out, data = sys.argv[1:4]
    with open(source) as fh:
        config = node_config(fh.read(), data)
    Path(out).parent.mkdir(parents=True, exist_ok=True)
    with open(out, "w") as fh:
        fh.write(config)
