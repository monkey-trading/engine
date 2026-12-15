"""Measures a vault's `postCheckpoint` on Arbitrum Sepolia: a first checkpoint and checkpoints extending it.

Deploys the repository's `Vault` (`contracts/src/Vault.sol`) from a staging key, with that key as its checkpoint
signer and guardian and staging's mock USDC and timelock as its token and governance (the vault reads only the
timelock's delay), then posts checkpoints it signs over `engine.checkpoint.v2` as the enclave does
(`crates/node/src/tee/digests.rs`). Each receipt's gas is recorded with Arbitrum One's data gas for the same calldata
(NodeInterface's estimate, read-only), as `chain/measure.py` records the publications.

Usage: python -I chain/checkpoint.py <out json> <mnemonic file> <index> <usdc> <timelock>
The key never leaves `cast`: only the mnemonic file's path and index are passed to it.
"""

import json
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from measure import SEPOLIA, cast, l1_on_one, receipt  # noqa: E402

CONTRACTS = Path(__file__).resolve().parents[3] / "contracts"
CHECKPOINTS = 4


def digest(chain_id: int, vault: str, seq: int, root: str, has_parent: bool, parent_seq: int, parent_root: str) -> str:
    packed = (
        b"engine.checkpoint.v2"
        + chain_id.to_bytes(8, "big")
        + bytes.fromhex(vault[2:])
        + seq.to_bytes(8, "big")
        + bytes.fromhex(root[2:])
        + (b"\x01" if has_parent else b"\x00")
        + parent_seq.to_bytes(8, "big")
        + bytes.fromhex(parent_root[2:])
    )
    return cast("keccak", "0x" + packed.hex())


def main(out: Path, mnemonic: str, index: str, usdc: str, timelock: str):
    # The result is written only once every transaction has landed, so its directory must exist before the first.
    out.parent.mkdir(parents=True, exist_ok=True)
    key = ["--mnemonic", mnemonic, "--mnemonic-index", index]
    signer = cast("wallet", "address", *key)
    deployed = subprocess.run(
        ["forge", "create", "--root", str(CONTRACTS), "--rpc-url", SEPOLIA, *key, "--broadcast", "--json",
         "src/Vault.sol:Vault", "--constructor-args", usdc, signer, timelock, signer, "1209600", "2592000", "86400"],
        capture_output=True, text=True, timeout=1800, check=True,
    )
    created = json.loads(deployed.stdout[deployed.stdout.index("{"):])
    vault = created["deployedTo"]
    result = {"vault": vault, "deploy": receipt(created["transactionHash"], SEPOLIA), "posts": []}
    chain_id = int(cast("chain-id", "--rpc-url", SEPOLIA))
    parent = None
    for k in range(CHECKPOINTS):
        seq = 10_000 * (k + 1)
        root = cast("keccak", f"0x{seq:064x}")
        has_parent = parent is not None
        parent_seq, parent_root = parent if parent else (0, "0x" + "00" * 32)
        d = digest(chain_id, vault, seq, root, has_parent, parent_seq, parent_root)
        signature = cast("wallet", "sign", "--no-hash", d, *key)
        calldata = cast("calldata", "postCheckpoint(uint64,bytes32,bool,uint64,bytes32,bytes)", str(seq), root,
                        "true" if has_parent else "false", str(parent_seq), parent_root, signature)
        sent = cast("send", vault, calldata, "--rpc-url", SEPOLIA, *key, "--async")
        row = {"seq": seq, "has_parent": has_parent, "calldata_bytes": (len(calldata) - 2) // 2,
               **receipt(sent.split()[-1], SEPOLIA), **l1_on_one(vault, calldata)}
        result["posts"].append(row)
        print(json.dumps(row), flush=True)
        parent = (seq, root)
    result["latest_seq"] = int(cast("call", vault, "latestSeq()(uint64)", "--rpc-url", SEPOLIA).split()[0])
    out.write_text(json.dumps(result, indent=1, sort_keys=True) + "\n")


if __name__ == "__main__":
    main(Path(sys.argv[1]), *sys.argv[2:6])
