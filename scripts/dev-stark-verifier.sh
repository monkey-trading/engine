#!/usr/bin/env bash
# The SP1 compressed proof verifier's dev scenario, on an isolated Anvil whose blocks hold 32 million gas, Arbitrum's
# limit, so no transaction can use more:
#   1. deploys the verifier and a stand-in for the dispute game, and records the fixture proof's program for its
#      statement's release (`contracts/script/Sp1VerifierScenario.s.sol`);
#   2. opens two sessions of the fixture's SP1 6.10 compressed proof and runs both at once, a transaction per part
#      in turn; the second session checks its last queries first, verifies first and decides, and the first then
#      verifies too and cannot decide;
#   3. checks that the verifier refuses an unregistered program hash, a statement the proof does not commit, and an
#      altered proof, each with the error it names.
# It prints each transaction's gas and how many there were. Passes with
# `PASS: the fixture proof verified across <n> transactions in each of two sessions at once`.
#
# Needs Anvil, Forge, Cast, jq, Python 3 and installed Soldeer dependencies (`forge soldeer install` in
# contracts/). No external RPC or keys: it signs with Anvil's first published development key.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root/contracts"
work="$(mktemp -d)"
anvil_pid=""
cleanup() {
  if [[ -n "$anvil_pid" ]]; then kill "$anvil_pid" 2>/dev/null || true; fi
  rm -rf "$work"
}
trap cleanup EXIT

port="$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
rpc="http://127.0.0.1:$port"
# Anvil's first development account, published with Foundry (`config/test-keys.toml`).
key=0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80

echo "==> 0. building the contracts and starting Anvil on port $port"
forge build > "$work/build.log" 2>&1 || { cat "$work/build.log"; exit 1; }
# A base fee of zero stays zero, so the run's full blocks do not price out the transactions the script signed ahead.
anvil --port "$port" --gas-limit 32000000 --base-fee 0 --silent &
anvil_pid=$!
for _ in $(seq 50); do cast block-number --rpc-url "$rpc" >/dev/null 2>&1 && break; sleep 0.2; done

echo "==> 1-2. the verifier deployed, and two sessions of the fixture proof run at once"
forge script script/Sp1VerifierScenario.s.sol:Sp1VerifierScenario \
  --rpc-url "$rpc" --private-key "$key" --broadcast --slow --gas-estimate-multiplier 100 \
  > "$work/script.log" 2>&1 || { tail -40 "$work/script.log"; exit 1; }
grep -E "transcript parts" "$work/script.log" | sed 's/^ */    /'
logged() { awk -v k="$1" '$1 == k { $1 = ""; sub(/^ /, ""); print; exit }' "$work/script.log"; }
verifier="$(logged verifier)"
game="$(logged game)"
read -r first second <<< "$(logged sessions)"
[[ -n "$verifier" && -n "$game" && -n "$second" ]] || { cat "$work/script.log"; echo "the script logged no deployment" >&2; exit 1; }
# Every transaction sent to the verifier, by its receipt: none may pass the block's 32 million.
calls="$(python3 -I - "broadcast/Sp1VerifierScenario.s.sol/31337/run-latest.json" "$verifier" <<'PY'
import json, sys
run = json.load(open(sys.argv[1]))
verifier = sys.argv[2].lower()
hashes = {t["hash"] for t in run["transactions"] if (t["transaction"].get("to") or "").lower() == verifier}
gas = [int(r["gasUsed"], 16) for r in run["receipts"] if r["transactionHash"] in hashes and int(r["status"], 16) == 1]
assert len(gas) == len(hashes), "every transaction to the verifier succeeded"
assert max(gas) <= 32_000_000, "no transaction passes 32 million gas"
print(f"    verifier transactions {len(gas)}, most gas {max(gas)}, total gas {sum(gas)}", file=sys.stderr)
print(len(gas))
PY
)"
# The verifier answers each session's opener, here the game's stand-in.
[[ "$(cast call "$verifier" 'verified(uint256)(bool)' "$first" --from "$game" --rpc-url "$rpc")" == true ]] || { echo "first session unverified" >&2; exit 1; }
[[ "$(cast call "$verifier" 'verified(uint256)(bool)' "$second" --from "$game" --rpc-url "$rpc")" == true ]] || { echo "second session unverified" >&2; exit 1; }
[[ "$(cast call "$game" 'decidedBy()(uint256)' --rpc-url "$rpc")" == "$second" ]] || { echo "the second session did not decide" >&2; exit 1; }
if cast call "$game" 'decide(uint256)' "$first" --rpc-url "$rpc" > "$work/decide.log" 2>&1; then
  echo "the first session decided after the second" >&2; exit 1
fi
echo "    both sessions verified; the second, first to finish, decided"

echo "==> 3. refusals"
proof=test/fixtures/sp1/proof
statement="$(jq -r .statement "$proof/meta.json")"
program="$(jq -r .program "$proof/meta.json")"
other="$(python3 -c "print('0x%064x' % (int('$program', 16) ^ 1))")"
hex() { python3 -I -c 'import sys; print("0x" + open(sys.argv[1], "rb").read().hex())' "$1"; }
expect_revert() {
  local what="$1" pattern="$2"; shift 2
  if cast call "$@" --rpc-url "$rpc" > "$work/refused.log" 2>&1; then echo "$what was not refused" >&2; exit 1; fi
  grep -q "$pattern" "$work/refused.log" || { cat "$work/refused.log"; echo "$what refused for another reason" >&2; exit 1; }
  echo "    refused: $what"
}
expect_revert "an unregistered program hash" "$(cast sig 'UnregisteredProgram(bytes32,bytes32)')" \
  "$verifier" 'open(bytes32,bytes)' "$other" "$statement"
# A session opened for a statement the proof does not commit: another step, the fifth word.
altered="$(python3 -c "s = bytes.fromhex('${statement#0x}'); s = s[:159] + bytes([s[159] ^ 1]) + s[160:]; print('0x' + s.hex())")"
cast send "$verifier" 'open(bytes32,bytes)' "$program" "$altered" --private-key "$key" --rpc-url "$rpc" >/dev/null
session="$(cast call "$verifier" 'sessionCount()(uint256)' --rpc-url "$rpc")"
expect_revert "a statement the proof does not commit" "$(cast sig 'CommittedDigestMismatch()')" \
  "$verifier" 'advance(uint256,uint256,bytes,bytes)' "$session" 0 0x "$(hex "$proof/header.bin")"
# The fixture's proof with a public value altered, which SP1's own verifier also refuses.
cast send "$verifier" 'open(bytes32,bytes)' "$program" "$statement" --private-key "$key" --rpc-url "$rpc" >/dev/null
session="$(cast call "$verifier" 'sessionCount()(uint256)' --rpc-url "$rpc")"
expect_revert "an altered proof" "$(cast sig 'PublicValuesDigestMismatch()')" \
  "$verifier" 'advance(uint256,uint256,bytes,bytes)' "$session" 0 0x "$(hex "$proof/mutations/publicValue-header.bin")"

echo "PASS: the fixture proof verified across $((calls / 2)) transactions in each of two sessions at once"
