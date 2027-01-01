#!/usr/bin/env bash
# This script sets up the deployment of one SEV-SNP guest on a local Anvil chain. It sets the deployment up in the way
# that a first deployment does on a real chain (`ops/runbooks/sev-snp-host.md`, `ops/runbooks/deploy-and-rollback.md`).
# The script has two commands.
#
# `prepare` does these things:
#   - It deploys a mock USDC, a timelock with a one-second delay, the Keccak-f[1600] helper, the ML-DSA-65 verifier,
#     its key store and `PqVerifier`. It also deploys the exit verifier's blueprint, a vault whose signer pair is a
#     placeholder, and the MONKEY minter.
#   - It writes the guest's `node.toml` from `config/anvil.toml`, with real attestation, paths under `/data` and the
#     chain reached over TLS at <rpc-host> (`scripts/snp-node-config.py`).
#   - It has the timelock name the release, which is the image's launch digest and the config's SHA-256.
#   - It writes `release.toml`, a fresh operator key, `chain.env`, and the files of the data disk under `disk/`.
#
# `register` deploys the blob of <pq-public-key> into the key store. It then has the timelock install <enclave-address>
# and the key's id as the vault's signer. <enclave-address> and <pq-public-key> are the pair that the guest's verified
# attestation names.
#
# The chain holds nothing of value, and the keys that sign on it are Anvil's published ones. The guest reads the chain
# only over HTTPS, with a publicly trusted certificate, because a node with real attestation rejects plain HTTP off
# its own machine. <rpc-host> is therefore a DNS name for this host. The ports in `RPC_PORTS` reach Anvil through a TLS
# proxy.
#
# The script needs anvil running with `--slots-in-an-epoch 1`, forge, cast, jq, python3, xxd, sha256sum and the
# contract dependencies (`forge soldeer install` in `contracts/`). These variables set its inputs:
#   - `RPC` is the Anvil URL on this host. It is `http://127.0.0.1:8545` by default.
#   - `RPC_PORTS` lists the proxy's ports for the three custody providers and the checkpoint endpoint. It is
#     "18545 18546 18547 18548" by default.
#   - `RELAYER_INDEX` is the Anvil account that posts this guest's checkpoints, one account for each guest. It is 3 by
#     default.
#   - `PROCESSOR` is the guest's `tee.processor`. It is `Genoa` by default.
#   - `PRODUCT_NAME` is the product name that the host's VCEK carries. It is `Genoa` by default. That is the product
#     line alone, as a Siena VCEK names it.
#
# Usage: scripts/snp-local-chain.sh prepare <guest-dir> <image-dir> <rpc-host>
#        scripts/snp-local-chain.sh register <guest-dir> <enclave-address> <pq-public-key in base64>

set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
rpc="${RPC:-http://127.0.0.1:8545}"
read -r -a rpc_ports <<< "${RPC_PORTS:-18545 18546 18547 18548}"
mnemonic="test test test test test test test test test test test junk"
key() { cast wallet private-key --mnemonic "$mnemonic" --mnemonic-index "$1"; }
# Anvil's accounts have these roles:
#   - Account 0 deploys the token, the Keccak-f[1600] helper, the ML-DSA-65 verifier, the key store, `PqVerifier`, the
#     vault and the minter. It also sends each guest's key blob.
#   - Account 1 is the placeholder signer, the guardian and the timelock's proposer.
#   - Account 2 deploys the timelock and the exit verifier's blueprint.
deployer_key="$(key 0)"
proposer_key="$(key 1)"
proposer="$(cast wallet address --private-key "$proposer_key")"
zero32=0x0000000000000000000000000000000000000000000000000000000000000000

usage() {
  echo "usage: $0 prepare <guest-dir> <image-dir> <rpc-host> | register <guest-dir> <enclave-address> <pq-public-key>" >&2
  exit 2
}
die() {
  echo "$*" >&2
  exit 1
}

# Calls the timelock function `$1`, with the remaining arguments, as the timelock's proposer. The function dies unless
# the receipt's status is 1, because `cast send` exits with status 0 for a mined transaction whether the call took
# effect or reverted.
timelock_send() {
  local out
  out="$(cast send "$timelock" "$@" --private-key "$proposer_key" --rpc-url "$rpc" --json)" || die "cast send $1 failed"
  [[ "$(jq -r .status <<<"$out")" == 0x1 ]] || die "cast send $1 reverted in $(jq -r .transactionHash <<<"$out")"
}

# Schedules the call data `$2` on the target `$1` through the timelock in `$timelock`. It advances the chain past the
# timelock's delay, and then executes the call.
timelock_call() {
  local target="$1" data="$2" salt delay op
  salt="$(cast keccak "snp-local-chain $(date +%s) $RANDOM$RANDOM $data")"
  delay="$(cast call "$timelock" 'getMinDelay()(uint256)' --rpc-url "$rpc")"
  timelock_send 'schedule(address,uint256,bytes,bytes32,bytes32,uint256)' "$target" 0 "$data" "$zero32" "$salt" "$delay"
  op="$(cast call "$timelock" 'hashOperation(address,uint256,bytes,bytes32,bytes32)(bytes32)' "$target" 0 "$data" "$zero32" "$salt" --rpc-url "$rpc")"
  cast rpc evm_increaseTime "$((delay + 1))" --rpc-url "$rpc" > /dev/null
  cast rpc anvil_mine 1 --rpc-url "$rpc" > /dev/null
  [[ "$(cast call "$timelock" 'isOperationReady(bytes32)(bool)' "$op" --rpc-url "$rpc")" == true ]] || die "timelock operation $op is not ready"
  timelock_send 'execute(address,uint256,bytes,bytes32,bytes32)' "$target" 0 "$data" "$zero32" "$salt"
  # Under `--slots-in-an-epoch 1`, three more blocks make the call's block finalized.
  cast rpc anvil_mine 3 --rpc-url "$rpc" > /dev/null
}

prepare() {
  local guest="$1" image="$2" host="$3"
  local measurement="$image/measurement.json" relayer_key relayer operator_json operator_key public_key
  [[ "$(jq -r .variant "$measurement")" == dev ]] ||
    die "$measurement is not the dev variant's; the production variant refuses this config's mock price feeds"
  [[ ! -e "$guest/chain.env" ]] || die "$guest already holds a prepared guest; use a new directory"
  mkdir -p "$guest/disk"
  guest="$(cd "$guest" && pwd)"
  measurement="$(cd "$image" && pwd)/measurement.json"
  relayer_key="$(key "${RELAYER_INDEX:-3}")"
  relayer="$(cast wallet address --private-key "$relayer_key")"

  echo "deploying the mock USDC, the timelock, the ML-DSA-65 verifier, the exit verifier's blueprint, the vault and the MONKEY minter on $rpc" >&2
  cd "$root/contracts"
  create() { forge create --rpc-url "$rpc" --private-key "$1" --broadcast --json "${@:2}" | jq -er .deployedTo; }
  usdc="$(create "$deployer_key" test/mocks/MockUSDC.sol:MockUSDC)"
  timelock="$(create "$(key 2)" dependencies/@openzeppelin-contracts-5.7.0/governance/TimelockController.sol:TimelockController \
    --constructor-args 1 "[$proposer]" '[0x0000000000000000000000000000000000000000]' 0x0000000000000000000000000000000000000000)"
  # Deploys the Keccak-f[1600] helper with its runtime code unchanged, because the verifier and the key store bind it
  # by code hash.
  local runtime
  runtime="$(tr -d '\n' < src/pq/f1600/f1600_170.hex)"
  helper="$(cast send --private-key "$deployer_key" --rpc-url "$rpc" --json \
    --create "0x61$(printf '%04x' $((${#runtime} / 2)))8061000b5f395ff3$runtime" | jq -er .contractAddress)"
  verifier="$(create "$deployer_key" src/pq/zknox/ZKNOX_dilithium65.sol:ZKNOX_dilithium65 --constructor-args "$helper")"
  pq_key_store="$(create "$deployer_key" src/pq/PqKeyStore.sol:PqKeyStore --constructor-args "$helper")"
  pq_verifier="$(create "$deployer_key" src/PqVerifier.sol:PqVerifier --constructor-args "$verifier" "$pq_key_store")"
  # The blueprint that the vault creates its exit verifier from. It is the byte 0xfe followed by `ExitVerifier`'s
  # creation code.
  local blueprint
  blueprint="fe$(forge inspect src/ExitVerifier.sol:ExitVerifier bytecode | sed 's/^0x//')"
  exit_verifier_blueprint="$(cast send --private-key "$(key 2)" --rpc-url "$rpc" --json \
    --create "0x61$(printf '%04x' $((${#blueprint} / 2)))8061000b5f395ff3$blueprint" | jq -er .contractAddress)"
  vault="$(create "$deployer_key" src/Vault.sol:Vault \
    --constructor-args "$usdc" "$proposer" "$(cast keccak 'vault placeholder ML-DSA key')" \
    "$pq_verifier" "$exit_verifier_blueprint" "$timelock" "$proposer" "(2592000,2592000,2592000)" "(900,1,10000,86400,0x0000000000000000000000000000000000000000,1048576)" "[]")"
  # The MONKEY period budget is 1 MONKEY, and the emission schedule starts at the chain's current time. These are
  # development values, and not approved production parameters.
  minter="$(create "$deployer_key" src/MonkeyMinter.sol:MonkeyMinter --constructor-args "$timelock" 1000000000000000000 \
    "$(cast block latest --field timestamp --rpc-url "$rpc")")"
  cd "$root"

  # The operator's admin key is a fresh key, because a node with real attestation rejects the published test keys. Only
  # `engine admin` reads it.
  operator_json="$(cast wallet new --json)"
  operator_key="$(jq -er '(.data // .)[0].private_key' <<< "$operator_json")"
  public_key="0x04$(cast wallet public-key --private-key "$operator_key" | sed 's/^0x//')"
  (umask 077 && echo "$operator_key" > "$guest/operator.key")

  python3 -I "$root/scripts/snp-node-config.py" "$root/config/anvil.toml" "$guest/node.toml" "$host" "$vault" "$usdc" "$minter" \
    "$relayer" "$public_key" "${PROCESSOR:-Genoa}" "${PRODUCT_NAME:-Genoa}" "${rpc_ports[@]}"
  config_hash="0x$(sha256sum "$guest/node.toml" | cut -d' ' -f1)"
  digest="0x$(jq -er .launch_digest "$measurement")"

  echo "naming the release $digest with config $config_hash" >&2
  timelock_call "$vault" "$(cast calldata 'setCurrentRelease(bytes,bytes32)' "$digest" "$config_hash")"
  [[ "$(cast call "$vault" 'currentRelease()(bytes32)' --rpc-url "$rpc")" == "$(cast keccak "$(cast concat-hex "$digest" "$config_hash")")" ]] ||
    die "the vault does not name the release"

  cat > "$guest/release.toml" << EOF
format = 2
name = "$(basename "$guest")"
launch_digest = "$digest"
policy = "$(jq -er .policy "$measurement")"
guest_features = "$(jq -er .guest_features "$measurement")"

# The CPU model this release accepts: Siena (EPYC 8004), CPUID family 19h, model A0h, stepping 2, as
# its VCEK names it. Its lowest reported TCB is zero, which accepts any; set each value from AMD's
# latest security bulletins for EPYC 8004 once the first report has shown the host's.
[[cpu_models]]
product_name = "${PRODUCT_NAME:-Genoa}"
family = 0x19
model = 0xA0
stepping = 0x02
minimum_tcb = { boot_loader = 0, tee = 0, snp = 0, microcode = 0 }

[config_hashes]
"node.toml" = "$config_hash"
EOF
  cat > "$guest/chain.env" << EOF
RPC=$rpc
VAULT=$vault
PQ_KEY_STORE=$pq_key_store
USDC=$usdc
TIMELOCK=$timelock
RELAYER=$relayer
EOF
  cp "$guest/node.toml" "$guest/disk/config.toml"
  touch "$guest/disk/new-key"
  echo "prepared $guest: vault $vault, release named; make its data disk from $guest/disk" >&2
}

register() {
  local guest="$1" enclave="$2" pq_key="$3" vault store pq_hex key_id out signer
  saved() { awk -F= -v name="$1" '$1 == name { print $2 }' "$guest/chain.env"; }
  rpc="$(saved RPC)"
  timelock="$(saved TIMELOCK)"
  vault="$(saved VAULT)"
  store="$(saved PQ_KEY_STORE)"
  pq_hex="0x$(base64 -d <<< "$pq_key" | xxd -p | tr -d '\n')"
  key_id="$(cast keccak "$pq_hex")"
  echo "deploying the blob of ML-DSA key $key_id into $store" >&2
  out="$(cast send "$store" 'deploy(bytes)' "$pq_hex" --gas-limit 21000000 --private-key "$deployer_key" --rpc-url "$rpc" --json)" ||
    die "deploying the key's blob failed"
  [[ "$(jq -r .status <<<"$out")" == 0x1 ]] || die "deploying the key's blob reverted in $(jq -r .transactionHash <<<"$out")"
  echo "installing $enclave and $key_id as the signer pair of $vault" >&2
  timelock_call "$vault" "$(cast calldata 'setSigner(address,bytes32)' "$enclave" "$key_id")"
  signer="$(cast call "$vault" 'checkpointSigner()(address)' --rpc-url "$rpc")"
  lower() { tr '[:upper:]' '[:lower:]' <<< "$1"; }
  [[ "$(lower "$signer")" == "$(lower "$enclave")" ]] || die "the vault's signer is $signer, not $enclave"
  [[ "$(cast call "$vault" 'checkpointSignerPq()(bytes32)' --rpc-url "$rpc")" == "$key_id" ]] ||
    die "the vault's PQ key id is not $key_id"
  echo "the vault's signer is $signer, with ML-DSA key $key_id" >&2
}

case "${1:-}" in
  prepare) [[ $# -eq 4 ]] || usage; prepare "$2" "$3" "$4" ;;
  register) [[ $# -eq 4 ]] || usage; register "$2" "$3" "$4" ;;
  *) usage ;;
esac
