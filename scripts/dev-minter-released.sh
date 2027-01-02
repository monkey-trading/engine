#!/usr/bin/env bash
# Runs the minter's limit on released emissions against an isolated Anvil: `MonkeyMinter`, at a period
# budget of 1 MONKEY, follows a stand-in vault whose claim roots prove whatever entitlement the scenario
# sets, as a false root that survived every check would. With three periods ended, a root proving 5
# MONKEY is refused with `PastReleased`, naming the 3 released; a claim of 2 within it pays; at six
# periods the 5 are still refused, as only 4 are released and unminted; and at seven they pay, the
# total minted then the 7 released. The stand-in vault is `contracts/test/mocks/ClaimRootStandIn.sol`,
# and a timelock sets it as the minter's vault.
# Needs Anvil, Forge, Cast, jq and installed Soldeer dependencies. No external RPC or keys are used.
# ANVIL_PORT overrides 19566.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
rpc="http://127.0.0.1:${ANVIL_PORT:-19566}"
# Anvil's first default account deploys and relays; its key is published.
deployer="0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266"
deployer_key="0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80"
alice="0x00000000000000000000000000000000000a11ce"
bob="0x0000000000000000000000000000000000000b0b"
# MONKEY in base units, past the reach of shell arithmetic.
units() { cast to-wei "$1"; }
genesis=1800000000
start=$((genesis + 600))
anvil_pid=""

cleanup() { [[ -n "$anvil_pid" ]] && { kill "$anvil_pid" 2>/dev/null || true; wait "$anvil_pid" 2>/dev/null || true; }; }
trap cleanup EXIT
step() { echo "==> $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }

# The next block, and every call against it, at `$1`.
at() {
  cast rpc evm_setNextBlockTimestamp "$1" --rpc-url "$rpc" >/dev/null
  cast rpc anvil_mine --rpc-url "$rpc" >/dev/null
}
# A one-leaf state tree's root: `$1`'s emission entitlement of `$2` MONKEY.
entitlement_root() {
  local key value
  key="$(cast keccak "0x08${1#0x}")"
  value="$(cast keccak "$(cast abi-encode 'f(uint256)' "$(units "$2")")")"
  cast keccak "0x00${key#0x}${value#0x}"
}
claim_args() { echo "$1" "$(units "$2")" "$3" '[]'; }
# Fails unless claiming `$2` MONKEY for `$1` at root `$3` reverts with `PastReleased($2, $4, $5)`.
refused() {
  local expected output
  expected="$(cast calldata 'PastReleased(uint256,uint256,uint256)' "$(units "$2")" "$(units "$4")" "$(units "$5")")"
  # shellcheck disable=SC2046
  if output="$(cast call "$minter" 'claimEmissions(address,uint256,uint64,bytes32[])' $(claim_args "$1" "$2" "$3") \
    --rpc-url "$rpc" 2>&1)"; then
    fail "a claim of $2 MONKEY with $5 released and $4 minted paid"
  fi
  grep -qi "${expected#0x}" <<< "$output" || fail "the claim of $2 MONKEY was not refused as PastReleased: $output"
}
# Claims `$2` MONKEY for `$1` at root `$3`, then checks the account holds it.
paid() {
  # shellcheck disable=SC2046
  cast send "$minter" 'claimEmissions(address,uint256,uint64,bytes32[])' $(claim_args "$1" "$2" "$3") \
    --private-key "$deployer_key" --rpc-url "$rpc" >/dev/null
  [[ "$(cast call "$monkey" 'balanceOf(address)(uint256)' "$1" --rpc-url "$rpc" | cut -d' ' -f1)" == "$(units "$2")" ]] \
    || fail "$1 does not hold the $2 MONKEY claimed"
}
released_at() { cast call "$minter" 'released(uint256)(uint256)' "$1" --rpc-url "$rpc" | cut -d' ' -f1; }

step "Start Anvil and deploy the timelock, the stand-in vault and the minter"
anvil --port "${rpc##*:}" --timestamp "$genesis" --silent &
anvil_pid="$!"
for _ in $(seq 1 50); do cast block-number --rpc-url "$rpc" >/dev/null 2>&1 && break; sleep 0.2; done
cd "$root/contracts"
forge build >/dev/null
create() { forge create --rpc-url "$rpc" --private-key "$deployer_key" --broadcast --json "$@" | jq -er '.deployedTo'; }
timelock="$(create dependencies/@openzeppelin-contracts-5.7.0/governance/TimelockController.sol:TimelockController \
  --constructor-args 1 "[$deployer]" '[0x0000000000000000000000000000000000000000]' \
  0x0000000000000000000000000000000000000000)"
vault="$(create test/mocks/ClaimRootStandIn.sol:ClaimRootStandIn --constructor-args "$timelock")"
minter="$(create src/MonkeyMinter.sol:MonkeyMinter --constructor-args "$timelock" "$(units 1)" "$start")"
monkey="$(cast call "$minter" 'monkey()(address)' --rpc-url "$rpc")"
cd "$root"

step "Name the stand-in as the minter's vault through the timelock"
set_vault="$(cast calldata 'setVault(address)' "$vault")"
zero=0x0000000000000000000000000000000000000000000000000000000000000000
cast send "$timelock" 'schedule(address,uint256,bytes,bytes32,bytes32,uint256)' "$minter" 0 "$set_vault" "$zero" \
  "$zero" 1 --private-key "$deployer_key" --rpc-url "$rpc" >/dev/null
cast rpc evm_increaseTime 2 --rpc-url "$rpc" >/dev/null
cast send "$timelock" 'execute(address,uint256,bytes,bytes32,bytes32)' "$minter" 0 "$set_vault" "$zero" "$zero" \
  --private-key "$deployer_key" --rpc-url "$rpc" >/dev/null
[[ "$(cast call "$minter" 'vault()(address)' --rpc-url "$rpc")" == "$(cast to-check-sum-address "$vault")" ]] \
  || fail "the minter does not follow the stand-in"

step "Nothing is released before the first period ends"
[[ "$(released_at $((start + 599)))" == 0 && "$(released_at $((start + 600)))" == "$(units 1)" ]] \
  || fail "the first period's budget is not released at its end"
cast send "$vault" 'setClaimRoot(uint64,bytes32)' 1 "$(entitlement_root "$alice" 5)" \
  --private-key "$deployer_key" --rpc-url "$rpc" >/dev/null
cast send "$vault" 'setClaimRoot(uint64,bytes32)' 2 "$(entitlement_root "$bob" 2)" \
  --private-key "$deployer_key" --rpc-url "$rpc" >/dev/null
at $((start + 300))
refused "$alice" 5 1 0 0
echo "PASS: before the first period ends, a root proving 5 MONKEY mints nothing"

step "Three periods released: 5 MONKEY refused, 2 paid"
at $((start + 3 * 600 + 300))
refused "$alice" 5 1 0 3
paid "$bob" 2 2
echo "PASS: with 3 MONKEY released, a root proving 5 is refused naming the 3, and a claim of 2 pays"

step "Six periods released: the 5 still pass the 4 released and unminted"
at $((start + 6 * 600 + 300))
refused "$alice" 5 1 2 6
echo "PASS: with 6 released and 2 minted, the 5 are still refused"

step "Seven periods released: the 5 pay, and the total minted is the 7 released"
at $((start + 7 * 600 + 300))
paid "$alice" 5 1
[[ "$(cast call "$monkey" 'totalSupply()(uint256)' --rpc-url "$rpc" | cut -d' ' -f1)" == "$(units 7)" ]] \
  || fail "the total minted is not the 7 MONKEY released"
echo "PASS: the minter's limit on released emissions holds against a false root"
