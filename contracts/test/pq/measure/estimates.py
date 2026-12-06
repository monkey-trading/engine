#!/usr/bin/env python3
"""Whole-transaction gas estimates for one verification, one setKey and one on-chain expansion, with the
contracts put in place by state override: on the local Anvil and, read-only, on an Arbitrum chain.

usage: python3 -I estimates.py <anvil rpc> <contracts dir> <measure.py's json> <arbitrum rpc> <out json>
"""
import json
import subprocess
import sys
import urllib.request

ANVIL, CONTRACTS, MEASURED, ARB, OUT = sys.argv[1:6]
FROM = "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266"
FIX = CONTRACTS + "/test/fixtures/ml-dsa-65/"


def rpc(url, method, params):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    req = urllib.request.Request(url, body, {"Content-Type": "application/json", "User-Agent": "rpc-client"})
    with urllib.request.urlopen(req, timeout=120) as r:
        out = json.load(r)
    if "error" in out:
        raise RuntimeError(f"{method}: {out['error']}")
    return out["result"]


def sel(sig):
    return subprocess.check_output(["cast", "sig", sig], text=True).strip()[2:]


def enc_bytes(*items):
    head, tail = b"", b""
    for v in items:
        head += (32 * len(items) + len(tail)).to_bytes(32, "big")
        tail += len(v).to_bytes(32, "big") + v + b"\0" * (-len(v) % 32)
    return head + tail


def h(b):
    return "0x" + b.hex()


addresses = json.load(open(MEASURED))["addresses"]
verifier, expander, helper = addresses["verifier"], addresses["expander"], addresses["helper"]
keys = json.load(open(FIX + "keys.json"))["keys"]
case = json.load(open(FIX + "cases-random.json"))["cases"][0]
pk = bytes.fromhex(keys[case["key"]]["pk"][2:])

# The case's key, deployed into the key store on Anvil if `measure.py` has not already, for its two pointers,
# which the store answers whether this deploy stored the key or found it stored.
deploy = bytes.fromhex(sel("deploy(bytes)")) + enc_bytes(pk)
txh = rpc(ANVIL, "eth_sendTransaction", [{"from": FROM, "to": expander, "data": h(deploy), "gas": hex(30_000_000)}])
rc = None
while not rc:
    rc = rpc(ANVIL, "eth_getTransactionReceipt", [txh])
key_id = subprocess.check_output(["cast", "keccak", h(pk)], text=True).strip()
d = bytes.fromhex(rpc(ANVIL, "eth_call", [{"to": expander, "data": "0x" + sel("halves(bytes32)") + key_id[2:]},
                                          "latest"])[2:])
p0, p1 = "0x" + d[12:32].hex(), "0x" + d[44:64].hex()
halves = [bytes.fromhex(rpc(ANVIL, "eth_getCode", [p, "latest"])[2:])[1:] for p in (p0, p1)]

verify = bytes.fromhex(sel("verify(bytes,bytes,bytes,bytes)")) + enc_bytes(
    bytes.fromhex(p0[2:] + p1[2:]), bytes.fromhex(case["msg"][2:]), bytes.fromhex(case["sig"][2:]), b"")
setkey = bytes.fromhex(sel("setKey(bytes)")) + enc_bytes(halves[0] + halves[1])
code = {a: rpc(ANVIL, "eth_getCode", [a, "latest"]) for a in (verifier, expander, helper, p0, p1)}
txs = {
    "verify": (verifier, verify, [verifier, helper, p0, p1]),
    "setKey": (verifier, setkey, [verifier, helper]),
    "expandAndDeploy": (expander, deploy, [expander, helper]),
}
res = {"case": case["name"], "calldataBytes": {k: len(v[1]) for k, v in txs.items()}}
for name, url in (("anvil", ANVIL), ("arbitrum", ARB)):
    block = rpc(url, "eth_blockNumber", [])
    out = {"chainId": int(rpc(url, "eth_chainId", []), 16), "block": int(block, 16)}
    for tx, (to, data, override) in txs.items():
        # Empty storage for each overridden account, so the store's estimate is a first deploy's even where
        # Anvil's store already holds the key.
        params = [{"from": FROM, "to": to, "data": h(data)}, block,
                  {a: {"code": code[a], "state": {}} for a in override}]
        out[tx] = int(rpc(url, "eth_estimateGas", params), 16)
    if name == "arbitrum":
        p = bytes.fromhex(rpc(url, "eth_call", [{"to": "0x000000000000000000000000000000000000006C",
                                                 "data": "0x" + sel("getPricesInWei()")}, block])[2:])
        out["getPricesInWei"] = [int.from_bytes(p[i:i + 32], "big") for i in range(0, 192, 32)]
        out["gasPrice"] = int(rpc(url, "eth_gasPrice", []), 16)
    res[name] = out
json.dump(res, open(OUT, "w"), indent=1)
print(json.dumps(res, indent=1))
