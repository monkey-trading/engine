"""What publishing a command range and posting a checkpoint cost on Arbitrum One, from the Arbitrum Sepolia run.

`chain/measure.py` records, for publications of real log entries of growing size, the gas each transaction used on
Arbitrum Sepolia, which is execution and calldata, and the gas Arbitrum One charges at its current prices for
posting the same transaction's data to Ethereum (NodeInterface's estimate, read-only). A least-squares fit gives the
execution gas per transaction and per calldata byte, and the data gas per transaction and per calldata byte. A range then
costs the transactions its bytes need at the largest the sequencer included.

A checkpoint post's execution gas is the repository's own: 137,726 gas in the call for an accepted ECDSA
`postCheckpoint` with a parent (`contracts/test/Checkpoints.t.sol`, the second post's trace), and 1,811,340 for the
hybrid post that adds the ML-DSA-65 check (#1634's recorded snapshot). Checkpoint v3 adds the fields #1664 §1 names,
which the study counts as four fresh storage slots, priced from the probe's `store` transactions.
"""

import json
import math
from dataclasses import dataclass
from pathlib import Path

import numpy as np

ECDSA_POST_CALL_GAS = 137_726
HYBRID_POST_CALL_GAS = 1_811_340
INTRINSIC_GAS = 21_000
# The v2 post's calldata: a selector, five words and a 65-byte signature, ABI-encoded.
V2_CALLDATA_BYTES = 4 + 32 * 8 + 96
# An ML-DSA-65 signature is 3,309 bytes, carried beside the ECDSA one.
MLDSA_SIGNATURE_BYTES = 3_309
V3_EXTRA_SLOTS = 4
V3_EXTRA_CALLDATA_BYTES = 32 * 6


@dataclass(frozen=True)
class Fit:
    base: float  # execution gas a transaction, beyond its calldata and entries
    per_byte: float  # execution and calldata gas a byte of calldata
    per_entry: float  # execution gas an entry beyond its bytes: zero in the per-byte fit
    l1_base: float  # Arbitrum One's data gas a transaction, at the prices read
    l1_per_byte: float  # and a byte of calldata
    max_tx_bytes: int  # the largest calldata the sequencer included
    slot_gas: float  # a fresh storage slot, from `store`
    one: dict  # Arbitrum One's ArbGasInfo prices when read


def fit(measure_path: Path) -> Fit:
    m = json.loads(measure_path.read_text())
    rows = [r for r in m["publish"] if r.get("status") == 1]
    # The sample's entries are all about 450 bytes, so entries and bytes move together: the fit is per byte, which
    # for longer entries overstates the per-entry part slightly.
    x = np.array([[1.0, r["calldata_bytes"]] for r in rows])
    y = np.array([r["gas_used"] for r in rows], dtype=float)
    base, per_byte = np.linalg.lstsq(x, y, rcond=None)[0]
    per_entry = 0.0
    store = sorted(m["store"], key=lambda r: r["slots"])
    # The data gas has a fixed part per transaction, its envelope, which the small `store` transactions show.
    sized = rows + [{"calldata_bytes": 4 + 64, "one_l1_gas": r["one_l1_gas"]} for r in store]
    xl = np.array([[1.0, r["calldata_bytes"]] for r in sized])
    l1 = np.array([r["one_l1_gas"] for r in sized], dtype=float)
    l1_base, l1_per_byte = (float(v) for v in np.linalg.lstsq(xl, l1, rcond=None)[0])
    slot_gas = (store[-1]["gas_used"] - store[0]["gas_used"]) / (store[-1]["slots"] - store[0]["slots"])
    return Fit(float(base), float(per_byte), float(per_entry), l1_base, l1_per_byte,
               max(r["calldata_bytes"] for r in rows), float(slot_gas), m["one"])


def publication_gas(f: Fit, entry_bytes: float, entries: int) -> dict:
    """Gas to publish `entries` entries averaging `entry_bytes`, each transaction filled to the largest included."""
    # ABI encoding adds a head word, a length word and padding to each entry.
    calldata = entries * (entry_bytes + 64 + 16) + 100
    txs = math.ceil(calldata / f.max_tx_bytes)
    execution = txs * f.base + calldata * f.per_byte + entries * f.per_entry
    data = txs * f.l1_base + calldata * f.l1_per_byte
    return {"transactions": txs, "calldata_bytes": calldata, "execution_gas": execution, "data_gas": data,
            "gas": execution + data}


def checkpoint_gas(f: Fit, hybrid: bool, v3: bool) -> dict:
    calldata = V2_CALLDATA_BYTES + (MLDSA_SIGNATURE_BYTES + 64 if hybrid else 0) + (V3_EXTRA_CALLDATA_BYTES if v3 else 0)
    execution = INTRINSIC_GAS + (HYBRID_POST_CALL_GAS if hybrid else ECDSA_POST_CALL_GAS) + 16 * calldata
    if v3:
        execution += V3_EXTRA_SLOTS * f.slot_gas
    data = f.l1_base + calldata * f.l1_per_byte
    return {"calldata_bytes": calldata, "execution_gas": execution, "data_gas": data, "gas": execution + data}


def dollars(gas: float, base_fee_wei: float, eth_usd: float) -> float:
    return gas * base_fee_wei / 1e18 * eth_usd
