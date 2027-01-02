"""Measures on Arbitrum Sepolia what publishing a range of commands and storing a checkpoint's fields cost.

The script deploys `src/RangeProbe.sol` from a staging key, unless the address of a deployed probe is given. From the
same key it then sends two kinds of transaction.

- `publish`, with real commands of growing total size. The commands come from `data/derived/log_entries.jsonl.gz`, which
  is a dev node's log. Each command is the `CommandEntry` bytes that the engine hashes for the command's identity,
  without the log line's `"entry":"command"` envelope (`fetch/log_sample.py` writes them). The script sends one
  transaction for each size in `CALLDATA_SIZES`. A `cast send` that fails, for example for a transaction that is too
  large, is recorded in the row's `refused` field. After each transaction that succeeds, the script checks the probe's
  prefix against the prefix that it computes here. `tests/command_vector.json` holds that computation to the engine's
  over the same bytes.
- `store`, with 1, 4 and 16 fresh slots.

For each receipt the script records the gas used, the part of that gas that Arbitrum charges for posting the
transaction's data to Ethereum (`gasUsedForL1`), and the price paid. At the start of the run the script reads
ArbGasInfo's prices and gas accounting limits on Arbitrum Sepolia and on Arbitrum One. Both reads are calls, and neither
sends a transaction.

Arbitrum Sepolia charges nothing for posting data to Ethereum. The script therefore also prices the data of each
`publish` and `store` transaction on Arbitrum One. It does this through NodeInterface's `gasEstimateL1Component`,
without sending the transaction. `model/chain.py` prices each of those transactions at Arbitrum One's prices.

The script does not price the probe's deployment transaction on Arbitrum One. It does not measure `postCheckpoint`,
which `chain/checkpoint.py` measures. It does not turn the measurements into costs, which `model/chain.py` does.

Usage: python -I chain/measure.py <out json> <mnemonic file> <index> [<probe address, to reuse a deployed probe>]
The script passes only the mnemonic file's path and the key index to `cast` and `forge`, so the key never enters this
process.
"""

import functools
import gzip
import hashlib
import json
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ENTRIES = HERE.parent / "data" / "derived" / "log_entries.jsonl.gz"
SEPOLIA = "https://sepolia-rollup.arbitrum.io/rpc"
ONE = "https://arb1.arbitrum.io/rpc"
ARB_GAS_INFO = "0x000000000000000000000000000000000000006C"
NODE_INTERFACE = "0x00000000000000000000000000000000000000C8"
# The target sizes of the `publish` calldata, in bytes.
# The list extends to the sequencer's limit on a transaction's data.
CALLDATA_SIZES = (4_000, 16_000, 32_000, 64_000, 88_000, 92_000, 94_000, 95_000, 96_000, 100_000, 110_000)
STORE_COUNTS = (1, 4, 16)


def cast(*args, check=True) -> str:
    out = subprocess.run(["cast", *args], capture_output=True, text=True, timeout=300)
    if check and out.returncode != 0:
        raise RuntimeError(out.stderr.strip()[-600:])
    return out.stdout.strip() if out.returncode == 0 else "ERROR " + out.stderr.strip()[-600:]


def prefix_over(start: bytes, entries: list[bytes]) -> bytes:
    """Returns the command prefix after `entries`, starting from the prefix `start`.

    Each entry is the bytes of a `CommandEntry` (`crates/node/src/log/commitment.rs`). A command's identity is SHA-256
    over `engine.log.command.v1` and the entry, which is how the engine hashes a command without a v2 seal. The chunked
    hash of a command with a v2 seal is not computed here. Each new prefix is SHA-256 over
    `engine.log.command-prefix.v1`, the previous prefix and the identity.
    """
    p = start
    for entry in entries:
        identity = hashlib.sha256(b"engine.log.command.v1" + entry).digest()
        p = hashlib.sha256(b"engine.log.command-prefix.v1" + p + identity).digest()
    return p


def word(n: int) -> bytes:
    return n.to_bytes(32, "big")


@functools.cache
def publish_selector() -> bytes:
    return bytes.fromhex(cast("sig", "publish(bytes32,bytes[])")[2:])


def publish_calldata(start: bytes, entries: list[bytes]) -> str:
    """Returns the ABI encoding of a call to `publish(bytes32,bytes[])`."""
    selector = publish_selector()
    heads, tails, offset = [], [], 32 * len(entries)
    for entry in entries:
        heads.append(word(offset))
        padded = entry + b"\0" * (-len(entry) % 32)
        tails.append(word(len(entry)) + padded)
        offset += 32 + len(padded)
    body = start + word(64) + word(len(entries)) + b"".join(heads) + b"".join(tails)
    return "0x" + (selector + body).hex()


def receipt(tx: str, rpc: str, tries: int = 30) -> dict:
    for _ in range(tries):
        raw = cast("rpc", "eth_getTransactionReceipt", tx, "--rpc-url", rpc, check=False)
        r = None if raw.startswith("ERROR") else json.loads(raw)
        if r:
            return {
                "tx": tx,
                "status": int(r["status"], 16),
                "gas_used": int(r["gasUsed"], 16),
                "gas_used_for_l1": int(r.get("gasUsedForL1", "0x0"), 16),
                "effective_gas_price": int(r["effectiveGasPrice"], 16),
                "block": int(r["blockNumber"], 16),
            }
        time.sleep(2)
    return {"tx": tx, "dropped": True}


def send(key: list[str], to: str, calldata: str) -> dict:
    out = cast("send", to, calldata, "--rpc-url", SEPOLIA, *key, "--async", check=False)
    if out.startswith("ERROR"):
        return {"refused": out[6:]}
    return receipt(out.split()[-1], SEPOLIA)


def l1_on_one(to: str, calldata: str) -> dict:
    """Returns what Arbitrum One would charge to post this transaction's data to Ethereum, in its gas at its current
    prices.

    The value is NodeInterface's estimate. The function reads it without sending a transaction.
    """
    out = cast("call", NODE_INTERFACE, "gasEstimateL1Component(address,bool,bytes)(uint64,uint256,uint256)", to, "false",
               calldata, "--rpc-url", ONE)
    gas, base_fee, l1_base_fee = (int(x.split()[0]) for x in out.splitlines())
    return {"one_l1_gas": gas, "one_base_fee_wei": base_fee, "one_l1_base_fee_wei": l1_base_fee}


def gas_info(rpc: str) -> dict:
    prices = cast("call", ARB_GAS_INFO, "getPricesInWei()(uint256,uint256,uint256,uint256,uint256,uint256)", "--rpc-url", rpc)
    accounting = cast("call", ARB_GAS_INFO, "getGasAccountingParams()(uint256,uint256,uint256)", "--rpc-url", rpc)
    l1_base = cast("call", ARB_GAS_INFO, "getL1BaseFeeEstimate()(uint256)", "--rpc-url", rpc)
    block = json.loads(cast("block", "latest", "--rpc-url", rpc, "--json"))
    block = block.get("data", block)
    first = lambda s: int(s.split()[0])  # noqa: E731
    p = [first(x) for x in prices.splitlines()]
    a = [first(x) for x in accounting.splitlines()]
    return {
        "per_l2_tx_wei": p[0],
        "per_l1_calldata_byte_wei": p[1],
        "per_storage_allocation_wei": p[2],
        "per_arbgas_base_wei": p[3],
        "per_arbgas_congestion_wei": p[4],
        "per_arbgas_total_wei": p[5],
        "speed_limit_per_second": a[0],
        "gas_pool_max": a[1],
        "max_tx_gas_limit": a[2],
        "l1_base_fee_estimate_wei": first(l1_base),
        "block_gas_limit": int(block["gasLimit"], 16),
        "base_fee_wei": int(block["baseFeePerGas"], 16),
        "block": int(block["number"], 16),
        "read_at": int(time.time()),
    }


def main(out: Path, mnemonic: str, index: str, probe: str | None = None):
    # The result is written only after every transaction has landed. The directory is created before the first
    # transaction so that the write at the end cannot fail for lack of it.
    out.parent.mkdir(parents=True, exist_ok=True)
    key = ["--mnemonic", mnemonic, "--mnemonic-index", index]
    with gzip.open(ENTRIES, "rb") as fh:
        entries = [line.rstrip(b"\n") for line in fh]
    if any(e.startswith(b'{"entry"') for e in entries):
        raise ValueError("the sample's lines carry the log's envelope: write it with fetch/log_sample.py")
    result = {"sepolia": gas_info(SEPOLIA), "one": gas_info(ONE), "publish": [], "store": []}
    if probe:
        result["probe"] = probe
    else:
        deployed = subprocess.run(
            ["forge", "create", "--root", str(HERE), "--rpc-url", SEPOLIA, *key, "--broadcast", "--json",
             "src/RangeProbe.sol:RangeProbe"],
            capture_output=True, text=True, timeout=600, check=True,
        )
        created = json.loads(deployed.stdout[deployed.stdout.index("{"):])
        result["probe"] = probe = created["deployedTo"]
        result["deploy"] = receipt(created["transactionHash"], SEPOLIA)
    start = hashlib.sha256(b"start").digest()
    for target in CALLDATA_SIZES:
        chosen = []
        for entry in entries:
            if (len(publish_calldata(start, chosen + [entry])) - 2) // 2 > target:
                break
            chosen.append(entry)
        size = sum(len(e) for e in chosen)
        calldata = publish_calldata(start, chosen)
        row = {"target_calldata_bytes": target, "entries": len(chosen), "entry_bytes": size, "calldata_bytes": (len(calldata) - 2) // 2}
        row.update(send(key, probe, calldata))
        if row.get("status") == 1:
            got = cast("call", probe, "prefix()(bytes32)", "--rpc-url", SEPOLIA)
            row["prefix_matches"] = got.lower() == "0x" + prefix_over(start, chosen).hex()
        row.update(l1_on_one(probe, calldata))
        result["publish"].append(row)
        print(json.dumps(row)[:300], flush=True)
    for i, count in enumerate(STORE_COUNTS):
        calldata = cast("calldata", "store(uint256,uint256)", str(1000 * (i + 1)), str(count))
        row = {"slots": count, **send(key, probe, calldata), **l1_on_one(probe, calldata)}
        result["store"].append(row)
        print(json.dumps(row), flush=True)
    out.write_text(json.dumps(result, indent=1, sort_keys=True) + "\n")


if __name__ == "__main__":
    main(Path(sys.argv[1]), sys.argv[2], sys.argv[3], sys.argv[4] if len(sys.argv) > 4 else None)
