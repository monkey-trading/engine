#!/usr/bin/env python3
"""Measures the pinned ML-DSA-65 verifier on a local Anvil (deployments and receipts, verification gas
through the gas probe by eth_call) and on Arbitrum Sepolia by read-only calls with state overrides.

usage: python3 -I measure.py <anvil rpc> <contracts dir> <out json> [<arbitrum sepolia rpc>]
"""
import json
import subprocess
import sys
import time
import urllib.request

ANVIL, CONTRACTS, OUT = sys.argv[1], sys.argv[2], sys.argv[3]
ARB = sys.argv[4] if len(sys.argv) > 4 else None
FROM = "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266"  # Anvil account 0, config/test-keys.toml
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


def word(x):
    return x.to_bytes(32, "big")


def enc(types, values):
    """ABI-encodes address, uint256 and bytes arguments."""
    head, tail = b"", b""
    off = 32 * len(types)
    for t, v in zip(types, values):
        if t == "bytes":
            head += word(off + len(tail))
            tail += word(len(v)) + v + b"\0" * (-len(v) % 32)
        elif t == "address":
            head += b"\0" * 12 + bytes.fromhex(v[2:])
        else:
            head += word(v)
    return head + tail


def dec_bytes_pair(data):
    d = bytes.fromhex(data[2:])
    out = []
    for i in range(2):
        o = int.from_bytes(d[32 * i:32 * i + 32], "big")
        n = int.from_bytes(d[o:o + 32], "big")
        out.append(d[o + 32:o + 32 + n])
    return out


def h(b):
    return "0x" + b.hex()


def send(data, to=None, gas=60_000_000):
    tx = {"from": FROM, "data": h(data), "gas": hex(gas)}
    if to:
        tx["to"] = to
    txh = rpc(ANVIL, "eth_sendTransaction", [tx])
    rc = None
    for _ in range(200):
        rc = rpc(ANVIL, "eth_getTransactionReceipt", [txh])
        if rc:
            break
        time.sleep(0.05)
    assert rc["status"] == "0x1", rc
    return rc


def artifact(path):
    with open(f"{CONTRACTS}/out/{path}") as f:
        return bytes.fromhex(json.load(f)["bytecode"]["object"][2:])


def load(name):
    with open(FIX + name) as f:
        return json.load(f)


def intrinsic(data):
    return 21000 + sum(16 if b else 4 for b in data)


res = {"anvil": {}, "arbitrumSepolia": {}}
runtime = bytes.fromhex(open(f"{CONTRACTS}/test/pq/f1600/f1600_170.hex").read().strip())
helper_init = bytes.fromhex("61") + len(runtime).to_bytes(2, "big") + bytes.fromhex("8061000b5f395ff3") + runtime
rc = send(helper_init)
helper = rc["contractAddress"]
res["anvil"]["deployHelper"] = int(rc["gasUsed"], 16)
rc = send(artifact("ZKNOX_dilithium65.sol/ZKNOX_dilithium65.json") + enc(["address"], [helper]))
verifier = rc["contractAddress"]
res["anvil"]["deployVerifier"] = int(rc["gasUsed"], 16)
rc = send(artifact("MlDsa65KeyExpander.sol/MlDsa65KeyExpander.json") + enc(["address"], [helper]))
expander = rc["contractAddress"]
res["anvil"]["deployExpander"] = int(rc["gasUsed"], 16)
rc = send(artifact("MlDsa65GasProbe.sol/MlDsa65GasProbe.json"))
probe = rc["contractAddress"]
res["anvil"]["deployProbe"] = int(rc["gasUsed"], 16)
res["addresses"] = {"helper": helper, "verifier": verifier, "expander": expander, "probe": probe}

keys = load("keys.json")["keys"]
random = load("cases-random.json")["cases"]
adversarial = load("cases-adversarial.json")["cases"]
acvp = load("cases-acvp.json")["cases"]

S_EXPAND, S_DEPLOY, S_SETKEY = sel("expand(bytes)"), sel("deploy(bytes)"), sel("setKey(bytes)")
S_MEASURE = sel("measure(address,bytes,bytes,bytes,bytes,uint256)")
S_VERIFY = sel("verify(bytes,bytes,bytes,bytes)")

# The blob of the first random key, through setKey (the verifier's own path) and through the expansion.
k0 = random[0]["key"]
pk0 = bytes.fromhex(keys[k0]["pk"][2:])
call = bytes.fromhex(S_EXPAND) + enc(["bytes"], [pk0])
h0, h1 = dec_bytes_pair(rpc(ANVIL, "eth_call", [{"to": expander, "data": h(call)}, "latest"]))
est = int(rpc(ANVIL, "eth_estimateGas", [{"from": FROM, "to": expander, "data": h(call)}]), 16)
res["anvil"]["expandOnly"] = {"estimate": est, "intrinsic": intrinsic(call), "execution": est - intrinsic(call)}
setkey = bytes.fromhex(S_SETKEY) + enc(["bytes"], [h0 + h1])
rc = send(setkey, verifier)
res["anvil"]["setKey"] = {"gasUsed": int(rc["gasUsed"], 16), "intrinsic": intrinsic(setkey),
                          "calldataBytes": len(setkey), "halfBytes": [len(h0), len(h1)]}


def expand_and_deploy(index):
    data = bytes.fromhex(S_DEPLOY) + enc(["bytes"], [bytes.fromhex(keys[index]["pk"][2:])])
    rc = send(data, expander)
    log = [l for l in rc["logs"] if l["address"].lower() == expander.lower()][0]
    d = bytes.fromhex(log["data"][2:])
    p0, p1 = "0x" + d[12:32].hex(), "0x" + d[44:64].hex()
    for p, want in ((p0, keys[index]["codeHash0"]), (p1, keys[index]["codeHash1"])):
        code = bytes.fromhex(rpc(ANVIL, "eth_getCode", [p, "latest"])[2:])
        got = subprocess.check_output(["cast", "keccak", h(code)], text=True).strip()
        assert got == want, (index, got, want)
    return p0, p1, int(rc["gasUsed"], 16), intrinsic(data)


handles = {}
deploys = []
for case in random + adversarial + acvp:
    k = case["key"]
    if k not in handles:
        p0, p1, gas, intr = expand_and_deploy(k)
        handles[k] = (p0, p1)
        deploys.append({"key": k, "gasUsed": gas, "intrinsic": intr})
res["anvil"]["expandAndDeploy"] = {"keys": len(deploys), "min": min(d["gasUsed"] for d in deploys),
                                   "max": max(d["gasUsed"] for d in deploys), "intrinsic": deploys[0]["intrinsic"]}


def probe_data(case, cap=0):
    p0, p1 = handles[case["key"]]
    pk = bytes.fromhex(p0[2:] + p1[2:])
    args = [verifier, pk, bytes.fromhex(case["msg"][2:]), bytes.fromhex(case["sig"][2:]),
            bytes.fromhex(case["ctx"][2:]), cap]
    return bytes.fromhex(S_MEASURE) + enc(["address", "bytes", "bytes", "bytes", "bytes", "uint256"], args)


def measure(url, case, cap=0, overrides=None):
    params = [{"to": probe, "data": h(probe_data(case, cap)), "gas": hex(30_000_000)}, "latest"]
    if overrides:
        params.append(overrides)
    d = bytes.fromhex(rpc(url, "eth_call", params)[2:])
    return bool(d[31]), bool(d[63]), int.from_bytes(d[64:96], "big")


def least_cap(url, case, overrides=None):
    lo, hi = 1_000_000, 3_000_000
    assert measure(url, case, hi, overrides)[0]
    while hi - lo > 1:
        mid = (lo + hi) // 2
        if measure(url, case, mid, overrides)[0]:
            hi = mid
        else:
            lo = mid
    return hi


rows = []
for case in random + adversarial + acvp:
    ok, valid, gas = measure(ANVIL, case)
    assert ok and valid == case["expected"], case["name"]
    rows.append({"name": case["name"], "valid": valid, "gas": gas, "msgBytes": len(case["msg"]) // 2 - 1,
                 "ctxBytes": len(case["ctx"]) // 2 - 1})
res["anvil"]["probe"] = rows
engine_rows = [r for r in rows if r["msgBytes"] == 48 and r["ctxBytes"] == 0]
res["anvil"]["probeEngineMessage"] = {"cases": len(engine_rows), "min": min(r["gas"] for r in engine_rows),
                                      "max": max(r["gas"] for r in engine_rows)}
worst = [random[0], random[1]] + adversarial
res["anvil"]["leastCap"] = [{"name": c["name"], "leastCap": least_cap(ANVIL, c)} for c in worst]

# A transaction that calls the verifier directly: what one verification costs as its own transaction.
c = random[0]
p0, p1 = handles[c["key"]]
direct = bytes.fromhex(S_VERIFY) + enc(["bytes", "bytes", "bytes", "bytes"], [
    bytes.fromhex(p0[2:] + p1[2:]), bytes.fromhex(c["msg"][2:]), bytes.fromhex(c["sig"][2:]), b""])
rc = send(direct, verifier, 5_000_000)
res["anvil"]["directVerifyTx"] = {"gasUsed": int(rc["gasUsed"], 16), "intrinsic": intrinsic(direct),
                                  "calldataBytes": len(direct)}
res["anvil"]["block"] = int(rpc(ANVIL, "eth_blockNumber", []), 16)

if ARB:
    code = lambda a: rpc(ANVIL, "eth_getCode", [a, "latest"])
    block = rpc(ARB, "eth_blockNumber", [])
    res["arbitrumSepolia"]["block"] = int(block, 16)
    res["arbitrumSepolia"]["chainId"] = int(rpc(ARB, "eth_chainId", []), 16)

    def overrides_for(case):
        p0, p1 = handles[case["key"]]
        return {a: {"code": code(a)} for a in (probe, verifier, helper, p0, p1)}

    arb_rows = []
    for case in worst:
        ok, valid, gas = measure(ARB, case, 0, overrides_for(case))
        assert ok and valid == case["expected"], case["name"]
        arb_rows.append({"name": case["name"], "valid": valid, "gas": gas})
    res["arbitrumSepolia"]["probe"] = arb_rows
    res["arbitrumSepolia"]["leastCap"] = [
        {"name": adversarial[3]["name"], "leastCap": least_cap(ARB, adversarial[3], overrides_for(adversarial[3]))}]
    # Whole transactions, as Arbitrum prices them: L2 execution plus the L1 data component.
    ov = overrides_for(c)
    res["arbitrumSepolia"]["directVerifyTxEstimate"] = int(rpc(ARB, "eth_estimateGas", [
        {"from": FROM, "to": verifier, "data": h(direct)}, block, ov]), 16)
    ov_expand = {a: {"code": code(a)} for a in (expander, helper)}
    deploy_call = bytes.fromhex(S_DEPLOY) + enc(["bytes"], [pk0])
    res["arbitrumSepolia"]["expandAndDeployEstimate"] = int(rpc(ARB, "eth_estimateGas", [
        {"from": FROM, "to": expander, "data": h(deploy_call)}, block, ov_expand]), 16)
    ov_setkey = {a: {"code": code(a)} for a in (verifier, helper)}
    res["arbitrumSepolia"]["setKeyEstimate"] = int(rpc(ARB, "eth_estimateGas", [
        {"from": FROM, "to": verifier, "data": h(setkey)}, block, ov_setkey]), 16)
    # NodeInterface's split of a transaction's gas into its L1 data part, for the same three.
    S_GEC = sel("gasEstimateComponents(address,bool,bytes)")
    node_interface = "0x00000000000000000000000000000000000000C8"
    split = {}
    for name, to, data, ov in (("directVerifyTx", verifier, direct, ov), ("expandAndDeploy", expander, deploy_call, ov_expand),
                               ("setKey", verifier, setkey, ov_setkey)):
        q = bytes.fromhex(S_GEC) + enc(["address", "uint256", "bytes"], [to, 0, data])
        try:
            r = bytes.fromhex(rpc(ARB, "eth_call", [{"from": FROM, "to": node_interface, "data": h(q)}, block, ov])[2:])
            split[name] = {"gasEstimate": int.from_bytes(r[0:32], "big"), "gasEstimateForL1": int.from_bytes(r[32:64], "big"),
                           "baseFee": int.from_bytes(r[64:96], "big"), "l1BaseFeeEstimate": int.from_bytes(r[96:128], "big")}
        except Exception as e:  # noqa: BLE001 - recorded, not hidden
            split[name] = {"error": str(e)[:300]}
    res["arbitrumSepolia"]["gasEstimateComponents"] = split
    prices = bytes.fromhex(rpc(ARB, "eth_call", [{"to": "0x000000000000000000000000000000000000006C",
                                                   "data": "0x" + sel("getPricesInWei()")}, block])[2:])
    res["arbitrumSepolia"]["getPricesInWei"] = [int.from_bytes(prices[i:i + 32], "big") for i in range(0, 192, 32)]

with open(OUT, "w") as f:
    json.dump(res, f, indent=1)
print(json.dumps({k: v for k, v in res.items()}, indent=1)[:6000])
