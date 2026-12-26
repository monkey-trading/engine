# Sourced by local Anvil scenarios that deploy a vault, from contracts/ with $rpc set. The vault takes its
# first signer as a pair, the enclave's address and its ML-DSA-65 key's PQ key id, the `PqVerifier` it
# checks that key's signatures through and its exit verifier's blueprint, so the ML-DSA stack and the blueprint deploy
# before it, as the deploy runbook does.

# Deploys the Keccak-f[1600] helper, the pinned ML-DSA-65 verifier, `PqKeyStore` and `PqVerifier` from the
# private key $1, setting $pq_key_store and $pq_verifier. A deployer of its own leaves the addresses the
# scenario's other deployers' nonces give, as config/anvil.toml names them, where they were.
deploy_pq_stack() {
  local from="$1" runtime helper verifier
  pq_create() { forge create --rpc-url "$rpc" --private-key "$from" --broadcast --json "$@" | jq -er .deployedTo; }
  # The helper's runtime as it is, behind the wrapper that returns it, which the verifier and the key store
  # bind by code hash.
  runtime="$(tr -d '\n' < src/pq/f1600/f1600_170.hex)"
  helper="$(cast send --private-key "$from" --rpc-url "$rpc" --json \
    --create "0x61$(printf '%04x' $((${#runtime} / 2)))8061000b5f395ff3$runtime" | jq -er .contractAddress)"
  verifier="$(pq_create src/pq/zknox/ZKNOX_dilithium65.sol:ZKNOX_dilithium65 --constructor-args "$helper")"
  pq_key_store="$(pq_create src/pq/PqKeyStore.sol:PqKeyStore --constructor-args "$helper")"
  pq_verifier="$(pq_create src/PqVerifier.sol:PqVerifier --constructor-args "$verifier" "$pq_key_store")"
}

# Deploys the vault's exit verifier blueprint from the private key $1 and sets $exit_verifier_blueprint: a contract
# whose code is the byte 0xfe and then `ExitVerifier`'s creation code, which the vault creates its exit verifier from,
# taking it as its fifth constructor argument, as the deploy runbook deploys it. A deployer of its own leaves the
# vault's deployer's nonces, and so config/anvil.toml's addresses, where they were.
deploy_exit_verifier_blueprint() {
  local blueprint
  blueprint="fe$(forge inspect src/ExitVerifier.sol:ExitVerifier bytecode | sed 's/^0x//')"
  exit_verifier_blueprint="$(cast send --private-key "$1" --rpc-url "$rpc" --json \
    --create "0x61$(printf '%04x' $((${#blueprint} / 2)))8061000b5f395ff3$blueprint" | jq -er .contractAddress)"
}

# Deploys the blob of the ML-DSA-65 public key $2, as 0x hex, into $pq_key_store from the private key $1, and
# prints its PQ key id. The expansion takes about 19.3M gas, under Anvil's 30M block.
deploy_pq_key() {
  local out
  out="$(cast send "$pq_key_store" 'deploy(bytes)' "$2" --gas-limit 21000000 --private-key "$1" \
    --rpc-url "$rpc" --json)" || return 1
  [[ "$(jq -r .status <<<"$out")" == 0x1 ]] || return 1
  cast keccak "$2"
}

# The PQ key id a vault takes for a first signer that signs nothing here: keccak256 of a public phrase, as the
# deploy runbook's placeholder is. No blob is stored for it, so no ML-DSA signature verifies under it.
pq_placeholder_id() {
  cast keccak 'vault placeholder ML-DSA key'
}

# The published mock enclave's ML-DSA-65 public key (seed 32 bytes of 0x43), as 0x hex: the key the shared
# hybrid vault vector names, which engine-node's vault vector test holds to that seed.
mock_enclave_pq_key() {
  jq -er .pqPublicKey test/fixtures/hybrid.json
}
