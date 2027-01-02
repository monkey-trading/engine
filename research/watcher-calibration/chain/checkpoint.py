"""Measures the gas of `postCheckpoint` on Arbitrum Sepolia for a first checkpoint and for checkpoints that extend it.

The script deploys a `Vault` (`contracts/src/Vault.sol`) from a staging key. That key is the vault's checkpoint signer
and its guardian. The token is staging's mock USDC, and the governance contract is staging's timelock. The vault's
constructor reads the timelock's minimum delay. It requires the timelock to have code and a nonzero `getMinDelay()`, so
the address must be a real timelock. The script itself reads nothing from the timelock.

The script matches an older `Vault` constructor, which takes seven arguments. The current `Vault` constructor takes ten.
The script therefore fails against the current vault.

The script then posts four checkpoints. It signs each over the `engine.checkpoint.v2` digest, with the same formula as
`checkpoint_digest_v2` in `crates/node/src/tee/digests.rs`. The enclave's `sign_checkpoint_v2` is compiled only for
tests. The enclave signs `checkpoint_digest_v3` for the checkpoints that it posts, which this script does not use. For
each post the script records the receipt's gas. It also records the gas that Arbitrum One would charge for posting the
same calldata to Ethereum. It reads that value from NodeInterface's estimate without sending a transaction.
`chain/measure.py` records the publications in the same way.

The script does not price the vault's deployment transaction on Arbitrum One. It records only that receipt. The script
does not measure the publication of command ranges. `chain/measure.py` does that.

Usage: python -I chain/checkpoint.py <out json> <mnemonic file> <index> <usdc> <timelock>
The script passes only the mnemonic file's path and the key index to `cast` and `forge`, so the key never enters this
process.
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
    # The result is written only after every transaction has landed. The directory is created before the first
    # transaction so that the write at the end cannot fail for lack of it.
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
