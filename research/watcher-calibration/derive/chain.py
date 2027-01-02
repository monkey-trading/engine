"""Adds the ETH-USD price at the time of the gas measurement to the measurement's JSON, using the recording node's log.

`model/chain.py` converts gas to dollars with this price. The script reads each source's ETH-USD mids from the node's
log. A mid counts only when its quote time is at or before the time at which ArbGasInfo was read on Arbitrum One
(`chain/measure.py`). The price is the mean, over the sources, of each source's last counted mid. With two sources, the
engine's index for the market is the mean of their mids. The script does not apply the engine's freshness or divergence
rules to these mids.

The script does not record prices from a venue. It reads only the node's log. `fetch/node_config.py` writes the config
of the node that produces that log, and `fetch/record_venues.py` records the venues' books.

Usage: python -I derive/chain.py <measure json> <node log dir> <out json>
"""

import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from derive.quotes import node_quotes  # noqa: E402


def eth_usd_at(log_dir: Path, ms: int) -> float:
    last = {}
    for _, market, source, ts, mid in node_quotes(log_dir):
        if market == 2 and ts <= ms:
            last[source] = mid
    if len(last) < 2:
        raise ValueError("the log holds no ETH-USD quote of both sources before the measurement")
    return sum(last.values()) / len(last)


if __name__ == "__main__":
    measure = json.loads(Path(sys.argv[1]).read_text())
    measure["eth_usd"] = eth_usd_at(Path(sys.argv[2]), measure["one"]["read_at"] * 1000)
    Path(sys.argv[3]).write_text(json.dumps(measure, indent=1, sort_keys=True) + "\n")
