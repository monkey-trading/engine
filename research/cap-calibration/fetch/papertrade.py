"""Downloads the event logs of papertrade.xyz's Exchange contract from public RPC endpoints of HyperEVM (chain 999).

The model takes its trader behaviour from these logs, and `derive/papertrade.py` decodes them. Several
public endpoints serve the logs, and each limits the block range of one request and rate limits its callers.
This module therefore runs one worker for each endpoint. The workers take chunks of blocks from one shared
list and hand a failed chunk back for any endpoint to retry.

It writes one gzipped JSON-lines file for each chunk of 1,000 blocks under `<out>/logs/`. Each line is
`[block, tx_index, log_index, topics, data]`. It also writes block timestamps to `<out>/block_times.csv`.
There is one timestamp for every `ANCHOR_STEP` blocks from the deployment block, and one for the first
block after the last whole chunk.

A chunk is written only from a well-formed response, so a later run resumes where the last run stopped.
`<out>/manifest.json` records the block range, the endpoints and a cross-check. The cross-check fetches
a sample of the chunks again and compares their log counts.

This module does not decode the logs. It runs through `run.py fetch-papertrade`.
"""

import csv
import gzip
import json
import random
import sys
import threading
import time
import urllib.request
from pathlib import Path

# The address of the Exchange contract, as listed at docs.papertrade.xyz/dev/contract-addresses.
EXCHANGE = "0x6cd5661646289fb6e65ea5c032310fded797d0a2"
# The block of the transaction that created the Exchange proxy, transaction 0x6f6c80fd...79ce.
DEPLOY_BLOCK = 47_854_719
# The number of blocks in one chunk. Every endpoint but one serves a chunk in one `eth_getLogs` request.
CHUNK = 1000
# The number of blocks between the block timestamps that `block_times.csv` stores.
ANCHOR_STEP = 10_000
# Maps each public endpoint to the largest `eth_getLogs` block range that it serves.
ENDPOINTS = {
    "https://rpc.hyperliquid.xyz/evm": 1000,
    "https://rpc.hypurrscan.io": 1000,
    "https://hyperliquid-json-rpc.stakely.io": 1000,
    "https://999.rpc.thirdweb.com": 1000,
    "https://rpc.hyperlend.finance": 1000,
    "https://hyperliquid.drpc.org": 100,
}
# The seconds that an endpoint's worker waits between its requests.
PACE_S = 0.8


def rpc(url: str, method: str, params: list, timeout: float = 30.0):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    req = urllib.request.Request(url, body, {"content-type": "application/json", "user-agent": "cap-calibration"})
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        reply = json.load(resp)
    if "error" in reply or "result" not in reply:
        raise RuntimeError(f"{url} {method}: {reply.get('error')}")
    return reply["result"]


def get_logs(url: str, start: int, size: int = CHUNK) -> list:
    """Returns the Exchange's logs in the blocks `[start, start + size)`, validated and compacted.

    Each row is `[block, tx_index, log_index, topics, data]`. A range wider than the endpoint serves is
    fetched in pieces. A range whose response the endpoint rejects as too big is fetched in two halves.
    Raises `RuntimeError` when the endpoint returns an error or a result that is not a list, or when a
    log lies outside the filter or is malformed.
    """
    limit = ENDPOINTS[url]
    if size > limit:
        return [row for piece in range(start, start + size, limit) for row in get_logs(url, piece, min(limit, start + size - piece))]
    end = start + size - 1
    try:
        result = rpc(url, "eth_getLogs", [{"address": EXCHANGE, "fromBlock": hex(start), "toBlock": hex(end)}])
    except RuntimeError as exc:
        if "too big" not in str(exc).lower() or size == 1:
            raise
        half = size // 2
        return get_logs(url, start, half) + get_logs(url, start + half, size - half)
    if not isinstance(result, list):
        raise RuntimeError(f"{url}: getLogs returned {type(result).__name__}")
    rows = []
    for log in result:
        block = int(log["blockNumber"], 16)
        if log["address"].lower() != EXCHANGE or not start <= block <= end or log.get("removed"):
            raise RuntimeError(f"{url}: log outside the filter at block {block}")
        topics = [t for t in log["topics"] if isinstance(t, str) and t.startswith("0x") and len(t) == 66]
        if len(topics) != len(log["topics"]) or not topics or not log["data"].startswith("0x"):
            raise RuntimeError(f"{url}: malformed log at block {block}")
        rows.append([block, int(log["transactionIndex"], 16), int(log["logIndex"], 16), topics, log["data"]])
    return rows


def chunk_path(out: Path, start: int) -> Path:
    return out / "logs" / f"{start:09d}.jsonl.gz"


def write_chunk(out: Path, start: int, rows: list) -> None:
    path = chunk_path(out, start)
    tmp = path.with_suffix(".tmp")
    with gzip.open(tmp, "wt") as fh:
        for row in rows:
            fh.write(json.dumps(row, separators=(",", ":")) + "\n")
    tmp.rename(path)


def worker(url: str, todo: list, pending: list, lock: threading.Lock, out: Path, failures: dict) -> None:
    """Fetches chunks from `todo` through the endpoint `url` until every chunk is written.

    A failed chunk goes back on `todo` for any endpoint to take, and the failing endpoint doubles its
    wait, up to 60 seconds. `pending[0]` is the count of chunks not yet written. A worker therefore
    waits, and does not exit, while another worker holds the last chunks.
    """
    backoff = PACE_S
    while True:
        with lock:
            if pending[0] == 0:
                return
            start = todo.pop() if todo else None
        if start is None:
            time.sleep(PACE_S)
            continue
        try:
            write_chunk(out, start, get_logs(url, start))
            with lock:
                pending[0] -= 1
            backoff = PACE_S
        except Exception as exc:  # Rate limits and upstream errors land here. The chunk goes back on the list and the worker slows down.
            with lock:
                todo.append(start)
                failures[url] = failures.get(url, 0) + 1
                if failures[url] % 20 == 1:
                    print(f"{url}: {failures[url]} failures, last: {exc}", file=sys.stderr)
            backoff = min(backoff * 2, 60.0)
        time.sleep(backoff)


def block_time(start: int) -> int:
    for _ in range(20):
        url = random.choice(list(ENDPOINTS))
        try:
            return int(rpc(url, "eth_getBlockByNumber", [hex(start), False])["timestamp"], 16)
        except Exception:
            time.sleep(3)
    raise RuntimeError(f"no timestamp for block {start}")


def cross_check(out: Path, starts: list, sample: int) -> list:
    """Returns, for a random sample of up to `sample` chunks, the stored log count and the count from a new fetch.

    The sample is fixed by a seeded random generator. Each chunk is fetched again from an endpoint chosen
    at random, with up to 20 attempts. A chunk that fails every attempt is left out. The caller compares
    the two counts.
    """
    checks = []
    for start in random.Random(0).sample(starts, min(sample, len(starts))):
        with gzip.open(chunk_path(out, start), "rt") as fh:
            stored = sum(1 for _ in fh)
        for _ in range(20):
            url = random.choice(list(ENDPOINTS))
            try:
                checks.append({"start": start, "stored": stored, "refetched": len(get_logs(url, start)), "url": url})
                break
            except Exception:
                time.sleep(3)
    return checks


def fetch(out: Path, to_block: int | None) -> None:
    """Downloads every whole chunk from the deployment block up to `to_block`, then writes the block times and the manifest.

    When `to_block` is `None`, it is the manifest's `to_block`, or the latest block when there is no manifest.
    """
    (out / "logs").mkdir(parents=True, exist_ok=True)
    manifest_path = out / "manifest.json"
    manifest = json.loads(manifest_path.read_text()) if manifest_path.exists() else {}
    to_block = to_block or manifest.get("to_block") or int(rpc(next(iter(ENDPOINTS)), "eth_blockNumber", []), 16)
    last_start = to_block + 1 - (to_block + 1 - DEPLOY_BLOCK) % CHUNK  # This covers the whole chunks up to `to_block`.
    starts = list(range(DEPLOY_BLOCK, last_start, CHUNK))
    todo = [s for s in starts if not chunk_path(out, s).exists()]
    print(f"{len(starts)} chunks to block {last_start - 1}, {len(todo)} missing", file=sys.stderr)

    lock = threading.Lock()
    failures: dict = {}
    pending = [len(todo)]
    threads = [threading.Thread(target=worker, args=(url, todo, pending, lock, out, failures)) for url in ENDPOINTS]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()

    times_path = out / "block_times.csv"
    known = {}
    if times_path.exists():
        with times_path.open() as fh:
            known = {int(r["block"]): int(r["timestamp"]) for r in csv.DictReader(fh)}
    anchors = list(range(DEPLOY_BLOCK, last_start, ANCHOR_STEP)) + [last_start]
    for block in anchors:
        if block not in known:
            known[block] = block_time(block)
    with times_path.open("w", newline="") as fh:
        writer = csv.writer(fh)
        writer.writerow(["block", "timestamp"])
        writer.writerows(sorted(known.items()))

    manifest.update(
        {
            "chain_id": 999,
            "exchange": EXCHANGE,
            "from_block": DEPLOY_BLOCK,
            "to_block": to_block,
            "last_block_pulled": last_start - 1,
            "chunks": len(starts),
            "endpoints": ENDPOINTS,
            "cross_check": cross_check(out, starts, 25),
        }
    )
    manifest_path.write_text(json.dumps(manifest, indent=1))
    mismatches = [c for c in manifest["cross_check"] if c["stored"] != c["refetched"]]
    print(f"done; cross-check mismatches: {len(mismatches)}", file=sys.stderr)
