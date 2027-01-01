# This file is sourced by the local Anvil scenarios that deploy a vault. It runs from `contracts/`, with `$rpc` set.
#
# The vault takes its first signer as a pair, which is the enclave's address and the PQ key id of its ML-DSA-65 key. The
# vault also takes the `PqVerifier` that checks the signatures of that key, and the blueprint of its exit verifier.
# The ML-DSA stack and the blueprint therefore deploy before the vault, in the same way as the deploy runbook deploys
# them.

# Deploys the Keccak-f[1600] helper, the pinned ML-DSA-65 verifier, `PqKeyStore` and `PqVerifier` from the
# private key $1. It sets `$pq_key_store` and `$pq_verifier`. The key $1 should belong to a deployer that is not
# used for anything else, because then the addresses that the nonces of the scenario's other deployers give stay
# the ones that `config/anvil.toml` names.
deploy_pq_stack() {
  local from="$1" runtime helper verifier
  pq_create() { forge create --rpc-url "$rpc" --private-key "$from" --broadcast --json "$@" | jq -er .deployedTo; }
  # Deploys the helper's runtime code unchanged, behind a wrapper that returns it. The verifier and the key store
  # bind the helper by its code hash.
  runtime="$(tr -d '\n' < src/pq/f1600/f1600_170.hex)"
  helper="$(cast send --private-key "$from" --rpc-url "$rpc" --json \
    --create "0x61$(printf '%04x' $((${#runtime} / 2)))8061000b5f395ff3$runtime" | jq -er .contractAddress)"
  verifier="$(pq_create src/pq/zknox/ZKNOX_dilithium65.sol:ZKNOX_dilithium65 --constructor-args "$helper")"
  pq_key_store="$(pq_create src/pq/PqKeyStore.sol:PqKeyStore --constructor-args "$helper")"
  pq_verifier="$(pq_create src/PqVerifier.sol:PqVerifier --constructor-args "$verifier" "$pq_key_store")"
}

# Deploys the vault's exit verifier blueprint from the private key $1, and sets `$exit_verifier_blueprint`. The
# blueprint is a contract whose code is the byte 0xfe followed by the creation code of `ExitVerifier`. The vault
# receives the blueprint as its fifth constructor argument, and creates its exit verifier from it. The deploy runbook
# deploys it in the same way. The key $1 should belong to a deployer that is not the vault's deployer, so that the
# vault deployer's nonces, and therefore the addresses in `config/anvil.toml`, stay the same.
deploy_exit_verifier_blueprint() {
  local blueprint
  blueprint="fe$(forge inspect src/ExitVerifier.sol:ExitVerifier bytecode | sed 's/^0x//')"
  exit_verifier_blueprint="$(cast send --private-key "$1" --rpc-url "$rpc" --json \
    --create "0x61$(printf '%04x' $((${#blueprint} / 2)))8061000b5f395ff3$blueprint" | jq -er .contractAddress)"
}

# Deploys the blob of the ML-DSA-65 public key $2, given as 0x hex, into `$pq_key_store` from the private key $1.
# It prints the key's PQ key id, and returns 1 when the deployment reverts. The expansion of the key takes about 19.3M
# gas, which is under the 30M gas of an Anvil block.
deploy_pq_key() {
  local out
  out="$(cast send "$pq_key_store" 'deploy(bytes)' "$2" --gas-limit 21000000 --private-key "$1" \
    --rpc-url "$rpc" --json)" || return 1
  [[ "$(jq -r .status <<<"$out")" == 0x1 ]] || return 1
  cast keccak "$2"
}

# Prints the PQ key id that a vault takes for a first signer that signs nothing in the scenario. The id is the keccak-256
# hash of a public phrase, which is the same placeholder as the deploy runbook's. No blob is stored for the id, so no
# ML-DSA signature verifies under it.
pq_placeholder_id() {
  cast keccak 'vault placeholder ML-DSA key'
}

# Prints the ML-DSA-65 public key of the published mock enclave, as 0x hex. Its seed is 32 bytes of 0x43. The shared
# hybrid vault vector contains this key, and the vault vector test of `engine-node` holds the key to that seed.
mock_enclave_pq_key() {
  jq -er .pqPublicKey test/fixtures/hybrid.json
}
