"""Gas costs of publishing a command range and posting a checkpoint, from the Arbitrum Sepolia measurements.

This module fits the measured gas of publication transactions and prices a publication or a checkpoint post from
the fit. The study's `run.py` uses the prices to cost the chain calls of an availability response and of
checkpoint posting.

`chain/measure.py` records the gas that publications of real log lines of growing size used on Arbitrum Sepolia.
That gas is execution and calldata. The same run reads the data gas that Arbitrum One charges at its current prices
for posting each transaction's data to Ethereum. The read uses NodeInterface's estimate and changes nothing. A
least-squares fit gives the execution gas per transaction and per calldata byte, and the data gas per transaction
and per calldata byte. A range then costs as many transactions as its bytes need, each filled to the largest
calldata the sequencer included.

`chain/checkpoint.py` measures a checkpoint post. It deployed the repository's `Vault` on Arbitrum Sepolia and sent
signed ECDSA checkpoints to it. A hybrid post adds the ML-DSA-65 check and the calldata of its signature. The hybrid
vault's snapshot records 1,811,340 gas in the call for a first post with cold storage. That figure is in
`data/derived/mldsa_snapshot.json`, from `contracts/snapshots/Vault.json` at commit `3cbaf216e`. An ECDSA first
post's call is 137,726 gas. That is `contracts/test/Checkpoints.t.sol`'s trace of a post with a parent, plus the
measured excess of a first post over a post with a parent. The difference between the two is the gas of the ML-DSA
check. Checkpoint format v3 adds four fresh storage slots and six words of calldata. The slots are priced from the
probe's `store` transactions.

This module does not read the chain or send a transaction. `chain/measure.py` and `chain/checkpoint.py` do that.
"""

import json
import math
from dataclasses import dataclass
from pathlib import Path

import numpy as np

ECDSA_POST_CALL_GAS = 137_726
HYBRID_POST_CALL_GAS = 1_811_340
# The calldata of an ML-DSA-65 signature carried beside the ECDSA one. The signature is 3,309 bytes. Its ABI encoding
# is a head word, a length word and the bytes padded to 3,328, a whole number of 32-byte words.
MLDSA_CALLDATA_BYTES = 32 + 32 + 3_328
V3_EXTRA_SLOTS = 4
V3_EXTRA_CALLDATA_BYTES = 32 * 6


@dataclass(frozen=True)
class Fit:
    base: float  # Execution gas of one transaction, apart from its calldata and entries.
    per_byte: float  # Execution and calldata gas of one byte of calldata.
    per_entry: float  # Execution gas of one entry beyond its bytes. It is zero, because the fit is per byte.
    l1_base: float  # Data gas of one transaction on Arbitrum One, at the prices that were read.
    l1_per_byte: float  # Data gas of one byte of calldata on Arbitrum One, at the same prices.
    max_tx_bytes: int  # The largest calldata that the sequencer included in one transaction.
    slot_gas: float  # Gas of one fresh storage slot, from the `store` transactions.
    one: dict  # Arbitrum One's `ArbGasInfo` prices as they were read.


def fit(measure_path: Path) -> Fit:
    m = json.loads(measure_path.read_text())
    rows = [r for r in m["publish"] if r.get("status") == 1]
    # The log lines in the 2026-12-14 run are all about 450 bytes, so entries and bytes move together. The fit is
    # therefore per byte only, and `per_entry` below stays zero.
    x = np.array([[1.0, r["calldata_bytes"]] for r in rows])
    y = np.array([r["gas_used"] for r in rows], dtype=float)
    base, per_byte = np.linalg.lstsq(x, y, rcond=None)[0]
    per_entry = 0.0
    store = sorted(m["store"], key=lambda r: r["slots"])
    # The data gas has a fixed part for each transaction, its envelope. The small `store` transactions show it, so
    # they join the fit with 68 bytes of calldata each.
    sized = rows + [{"calldata_bytes": 4 + 64, "one_l1_gas": r["one_l1_gas"]} for r in store]
    xl = np.array([[1.0, r["calldata_bytes"]] for r in sized])
    l1 = np.array([r["one_l1_gas"] for r in sized], dtype=float)
    l1_base, l1_per_byte = (float(v) for v in np.linalg.lstsq(xl, l1, rcond=None)[0])
    slot_gas = (store[-1]["gas_used"] - store[0]["gas_used"]) / (store[-1]["slots"] - store[0]["slots"])
    return Fit(float(base), float(per_byte), float(per_entry), l1_base, l1_per_byte,
               max(r["calldata_bytes"] for r in rows), float(slot_gas), m["one"])


def publication_gas(f: Fit, entry_bytes: float, entries: int) -> dict:
    """Returns the gas to publish `entries` entries of `entry_bytes` bytes on average.

    Each transaction is filled to the largest calldata the sequencer included.
    """
    # Each entry takes its own bytes plus 64 bytes for an ABI head word and a length word, plus a further 16 bytes.
    # The whole call adds 100 bytes.
    calldata = entries * (entry_bytes + 64 + 16) + 100
    txs = math.ceil(calldata / f.max_tx_bytes)
    execution = txs * f.base + calldata * f.per_byte + entries * f.per_entry
    data = txs * f.l1_base + calldata * f.l1_per_byte
    return {"transactions": txs, "calldata_bytes": calldata, "execution_gas": execution, "data_gas": data,
            "gas": execution + data}


def checkpoint_gas(f: Fit, measured: dict, hybrid: bool, v3: bool, first_post_excess: float = 0.0) -> dict:
    """Returns the gas of a checkpoint post that has a parent.

    The base is the measured ECDSA post in `measured`, a row from `chain/checkpoint.py`. A hybrid post adds the
    ML-DSA check's gas and calldata. A v3 post adds its slots and calldata. The check's gas is the hybrid first
    post's call gas less the ECDSA first post's. `first_post_excess` is what a first post costs over a post with a
    parent.
    """
    extra = (MLDSA_CALLDATA_BYTES if hybrid else 0) + (V3_EXTRA_CALLDATA_BYTES if v3 else 0)
    execution = measured["gas_used"] + 16 * extra
    if hybrid:
        execution += HYBRID_POST_CALL_GAS - (ECDSA_POST_CALL_GAS + first_post_excess)
    if v3:
        execution += V3_EXTRA_SLOTS * f.slot_gas
    data = measured["one_l1_gas"] + extra * f.l1_per_byte
    return {"calldata_bytes": measured["calldata_bytes"] + extra, "execution_gas": execution, "data_gas": data,
            "gas": execution + data}


def dollars(gas: float, base_fee_wei: float, eth_usd: float) -> float:
    """Returns the dollar cost of `gas` at a base fee in wei and an ETH price in dollars."""
    return gas * base_fee_wei / 1e18 * eth_usd
