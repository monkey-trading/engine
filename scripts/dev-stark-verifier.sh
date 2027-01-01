#!/usr/bin/env bash
# This script is the dev scenario of the SP1 compressed proof verifier. It runs the verifier on an isolated Anvil
# chain and prints each transaction's gas and the number of transactions.
#
# Anvil's blocks hold 32 million gas, which is Arbitrum's limit, so no transaction can use more than that. The
# script runs three steps:
#   1. It deploys the verifier and a stand-in for the dispute game. It then records the fixture proof's program for
#      the release that the proof's statement names (`contracts/script/Sp1VerifierScenario.s.sol`).
#   2. It opens two sessions of the fixture's SP1 6.10 compressed proof and runs both at once, one transaction for
#      each part in turn. The first session leaves its last group of queries until after the second session has
#      finished. The second session therefore verifies first and decides, and the first session verifies later and
#      cannot decide.
#   3. It checks that the verifier rejects an unregistered program hash, a statement that the proof does not commit,
#      and an altered proof. Each rejection must carry the error that the script names.
#
# The script ends with `PASS: the fixture proof verified across <n> transactions in each of two sessions at once`.
#
# It needs Anvil, Forge, Cast, jq, Python 3 and installed Soldeer dependencies (`forge soldeer install` in
# contracts/). It needs no external RPC endpoint and no keys. It signs with Anvil's first published development key.
# It runs no node and does not test the engine. The verifier's unit tests are in `contracts/test/sp1/`.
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
# Anvil's first development account. Its private key is published with Foundry and listed in `config/test-keys.toml`.
key=0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80

echo "==> 0. building the contracts and starting Anvil on port $port"
forge build > "$work/build.log" 2>&1 || { cat "$work/build.log"; exit 1; }
# A base fee of zero stays zero however full the blocks are. The transactions that the script signed ahead of time
# therefore cannot be priced out of a block.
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
# This checks the receipt of every transaction sent to the verifier. Each must succeed, and none may use more than
# the block's 32 million gas.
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
# The verifier answers only the opener of a session. Here the opener is the game's stand-in, so the calls use it as
# the sender.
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
# This opens a session for a statement that the proof does not commit. The last byte of the statement's fifth word,
# which names the step, is changed, so the statement is for another step.
altered="$(python3 -c "s = bytes.fromhex('${statement#0x}'); s = s[:159] + bytes([s[159] ^ 1]) + s[160:]; print('0x' + s.hex())")"
cast send "$verifier" 'open(bytes32,bytes)' "$program" "$altered" --private-key "$key" --rpc-url "$rpc" >/dev/null
session="$(cast call "$verifier" 'sessionCount()(uint256)' --rpc-url "$rpc")"
expect_revert "a statement the proof does not commit" "$(cast sig 'CommittedDigestMismatch()')" \
  "$verifier" 'advance(uint256,uint256,bytes,bytes)' "$session" 0 0x "$(hex "$proof/header.bin")"
# This advances a session with the fixture's proof after one public value has been altered. SP1's own verifier also
# rejects such a proof.
cast send "$verifier" 'open(bytes32,bytes)' "$program" "$statement" --private-key "$key" --rpc-url "$rpc" >/dev/null
session="$(cast call "$verifier" 'sessionCount()(uint256)' --rpc-url "$rpc")"
expect_revert "an altered proof" "$(cast sig 'PublicValuesDigestMismatch()')" \
  "$verifier" 'advance(uint256,uint256,bytes,bytes)' "$session" 0 0x "$(hex "$proof/mutations/publicValue-header.bin")"

echo "PASS: the fixture proof verified across $((calls / 2)) transactions in each of two sessions at once"
