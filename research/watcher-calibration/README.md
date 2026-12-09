# Watcher calibration

This study sets the values the paid watchers leave to evidence: the challenge window and the cap on what is paid
against young checkpoints, each asset class's price tolerance, the challenge bonds, the size of the rewards that
slashed collateral pays, and the staker vote's quorum, majority, slash and windows. Each value is chosen so that a
false checkpoint is proven before funds leave, while griefing, a skew inside the tolerance, a manufactured fault and
a bought vote each cost more than they take.

The study is being built. The venue recording it needs runs for at least a week, and the results, the proposal and
the limits follow once it ends.

## Data and sources

**The venues, from several vantage points.** `fetch/record_venues.py` records Coinbase's and Kraken's books, trades
and clocks for BTC-USD, ETH-USD and SOL-USD, on the channels the trading server reads: Coinbase Advanced Trade's
`level2`, Coinbase Exchange's `level2_batch` and Kraken's v2 `book` at depth 10. It writes the top of book each
time it changes, stamped with the venue's time and the recording machine's clock, every trade, and the venue's clock
from heartbeats and pings. It checks Kraken's checksum and Coinbase's sequence numbers as the trading server's
adapters do, and reconnects when either fails. `fetch/kraken_ohlc.py` keeps Kraken's one-minute candles, which its
public endpoint serves for only the newest twelve hours.

**A node's log.** A dev node prices the same three markets from the live venues, connected as production connects
(`fetch/node_config.py`), and sequences each quote it takes into its public log as a `Prices` command: the source,
the mid and the quote's effective time. Each vantage point's recording is compared with those quotes at the same
stamps.

## Re-running

From a virtualenv outside the repository (Python 3.12 or newer), in this directory:

```sh
python3 -m venv /tmp/watcher-venv && /tmp/watcher-venv/bin/pip install -r requirements.txt
/tmp/watcher-venv/bin/python -I -m pytest tests
```

To record, at each vantage point and on the node's machine, for a week (604,800 s) or more:

```sh
python -I fetch/record_venues.py data/raw/<vantage point> 777600
while :; do python -I fetch/kraken_ohlc.py data/raw/<vantage point>/ohlc; sleep 21600; done
python -I fetch/node_config.py ../../config/dev.toml data/raw/node.toml data/raw/node
engine run --config data/raw/node.toml
```

Raw data goes to `data/raw/`, which is gitignored.
