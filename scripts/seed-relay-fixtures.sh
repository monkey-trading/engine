#!/usr/bin/env bash
# This script regenerates `contracts/test/fixtures/seed-relay/<network>.json`. That file holds the recorded data that
# the SeedRelay tests prove against. The script builds the fixture from a named epoch of Ethereum mainnet or Sepolia:
#
#     scripts/seed-relay-fixtures.sh <mainnet|sepolia> <epoch> [missed-epoch]
#
# The epoch must be one that `SeedSchedule` fixes for a turn from 18000 to 39999, under the network's genesis time. It
# must also be within the 65,536 epochs before the finalized state.
#
# The script downloads the finalized state, in SSZ, from a checkpoint-sync server. The state is about 340 MB on mainnet
# and 4 MB on Sepolia. The server must name the state a Fulu or a Gloas state. The script builds the witnesses with the
# seed relayer's own code, `crates/node/examples/seed_witness.rs`, in the layout of that fork. It then checks every mix
# in two ways that do not use the relayer's code. One is the beacon API's randao for the epoch. The other is the
# `prevRandao` of the first execution block after the epoch.
#
# The script also records an epoch whose next epoch's first slot was missed. It uses the epoch named by `missed-epoch`.
# When none is named, it searches downward from two epochs before the state, for up to 5,000 epochs. It records the last
# block before the missed slot. The EIP-4788 entry of the first block after the gap holds that block's root.
#
# Overrides: `BEACON_API` for headers, blocks and randao, `STATE_API` for the finalized state, and `EXECUTION_RPC`.
#
# The script needs curl, jq, python3 and Cargo. It reads public endpoints only. The only output that it keeps is the
# fixture, apart from Cargo's build output. Its downloads go to a temporary directory that it removes when it exits.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
usage="usage: seed-relay-fixtures.sh <mainnet|sepolia> <epoch> [missed-epoch]"
network="${1:?$usage}"
epoch="${2:?$usage}"
missed="${3:-}"
case "$network" in
  mainnet)
    genesis=1606824023
    beacon="${BEACON_API:-https://ethereum-beacon-api.publicnode.com}"
    state_api="${STATE_API:-https://sync-mainnet.beaconcha.in}"
    rpc="${EXECUTION_RPC:-https://ethereum-rpc.publicnode.com}"
    ;;
  sepolia)
    genesis=1655733600
    beacon="${BEACON_API:-https://ethereum-sepolia-beacon-api.publicnode.com}"
    state_api="${STATE_API:-https://checkpoint-sync.sepolia.ethpandaops.io}"
    rpc="${EXECUTION_RPC:-https://ethereum-sepolia-rpc.publicnode.com}"
    ;;
  *) echo "$usage" >&2; exit 1 ;;
esac
out="$root/contracts/test/fixtures/seed-relay/$network.json"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

get() { curl -sSf --max-time 60 --retry 3 "$@"; }
rpc_block() {
  get -X POST -H 'content-type: application/json' \
    --data "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$1\",\"params\":[\"$2\",false]}" "$rpc" | jq -c '.result'
}
# Prints the execution block of the beacon block at slot `$1`, and exits unless that block is on the canonical
# execution chain. In a Fulu block, the execution block is the payload's. In a Gloas block, it is the block that the
# block's bid commits to. A Gloas bid's block is canonical only if its builder revealed it and the next block kept it.
execution_at_slot() {
  local hash block
  hash="$(get "$beacon/eth/v2/beacon/blocks/$1" |
    jq -er '.data.message.body | .execution_payload.block_hash // .signed_execution_payload_bid.message.block_hash')"
  block="$(rpc_block eth_getBlockByHash "$hash")"
  [ "$block" != null ] && [ "$(rpc_block eth_getBlockByNumber "$(jq -er '.number' <<< "$block")" | jq -r '.hash')" = "$hash" ] ||
    { echo "slot $1's execution block $hash is not on the canonical execution chain" >&2; exit 1; }
  echo "$block"
}
# Prints the first slot with a block among the 32 slots that start at `$1`, and exits when none of them has one.
first_block_from() {
  local slot="$1"
  until get -o /dev/null "$beacon/eth/v1/beacon/headers/$slot" 2>/dev/null; do
    slot=$((slot + 1))
    [ "$slot" -lt $(($1 + 32)) ] || { echo "no block in the 32 slots from $1" >&2; exit 1; }
  done
  echo "$slot"
}
# Checks the witness's seed `$2` for epoch `$1` against two mixes that do not use the relayer's code. One is the beacon
# API's randao for the epoch. The other is the `mixHash`, which is the `prevRandao`, of the first execution block after
# the epoch. The function exits with an error when either differs from `$2`. Otherwise it prints that block's slot and
# number, its `prevRandao` and the API's randao, as JSON.
check_mix() {
  local epoch="$1" seed="$2" api first execution
  # Any state past the epoch, and within 65,536 epochs of it, holds the same final mix.
  api="$(get "$beacon/eth/v1/beacon/states/head/randao?epoch=$epoch" | jq -er '.data.randao')"
  first="$(first_block_from $(((epoch + 1) * 32)))"
  execution="$(execution_at_slot "$first")"
  [ "$api" = "$seed" ] && [ "$(jq -er '.mixHash' <<< "$execution")" = "$seed" ] || {
    echo "epoch $epoch: the witness proves $seed; the beacon API reads $api and slot $first's block $execution" >&2
    exit 1
  }
  jq -c --argjson slot "$first" --arg randao "$api" \
    '{slot: $slot, blockNumber: .number, prevRandao: .mixHash, beaconApiRandao: $randao}' <<< "$execution"
}

scheduled="$(python3 -I -c "
import sys
e, g = int(sys.argv[1]), int(sys.argv[2])
turns = [t for t in range(18000, 40000) if (t * 86400 + 81000 - 86400 - 172800 - g) // 384 == e]
print(turns[0] if turns else '')" "$epoch" "$genesis")"
[ -n "$scheduled" ] || { echo "epoch $epoch seeds no turn under $network's genesis time" >&2; exit 1; }

# Downloads the finalized state, and reads its fork from the response headers. Then reads the state's slot from bytes 40
# to 47 of the SSZ file, and fetches the header and root of the state's block.
curl -sSf --max-time 1200 -H 'Accept: application/octet-stream' -D "$work/state.headers" -o "$work/state.ssz" \
  "$state_api/eth/v2/debug/beacon/states/finalized"
fork="$(tr -d '\r' < "$work/state.headers" | sed -n 's/^[Ee]th-[Cc]onsensus-[Vv]ersion: *//p')"
case "$fork" in
  fulu) layout=electra ;;
  gloas) layout=gloas ;;
  *) echo "the state is a '$fork' state, neither Fulu nor Gloas" >&2; exit 1 ;;
esac
state_slot="$(python3 -I -c "import sys,struct; print(struct.unpack('<Q', open(sys.argv[1],'rb').read(48)[40:48])[0])" "$work/state.ssz")"
get "$beacon/eth/v1/beacon/headers/$state_slot" > "$work/header.json"
beacon_root="$(jq -er '.data.root' "$work/header.json")"
witness() {
  CARGO_INCREMENTAL=0 cargo run --quiet --locked --manifest-path "$root/Cargo.toml" -p engine-node \
    --example seed_witness -- "$work/state.ssz" "$work/header.json" "$1" "$layout"
}
witness "$epoch" > "$work/witness.json"
first="$(check_mix "$epoch" "$(jq -er '.seed' "$work/witness.json")")"

# The EIP-4788 entry that holds the state's block root is in the execution payload of the next block. The script finds
# that block, checks that its parent beacon block root is the state's block root, and records its timestamp.
child_slot="$(first_block_from $((state_slot + 1)))"
child="$(execution_at_slot "$child_slot")"
[ "$(jq -er '.parentBeaconBlockRoot' <<< "$child")" = "$beacon_root" ] ||
  { echo "slot $child_slot's execution block does not name $beacon_root" >&2; exit 1; }
timestamp="$(($(jq -er '.timestamp' <<< "$child")))"

# Finds an epoch whose next epoch starts with a missed slot, unless `missed-epoch` names one, and checks that the slot
# was missed.
if [ -z "$missed" ]; then
  missed=$((state_slot / 32 - 2))
  until ! get -o /dev/null "$beacon/eth/v1/beacon/headers/$(((missed + 1) * 32))" 2>/dev/null; do
    missed=$((missed - 1))
    [ "$missed" -gt $((state_slot / 32 - 5000)) ] || { echo "no missed first slot in 5000 epochs" >&2; exit 1; }
  done
fi
get -o /dev/null "$beacon/eth/v1/beacon/headers/$(((missed + 1) * 32))" 2>/dev/null &&
  { echo "slot $(((missed + 1) * 32)) is not missed" >&2; exit 1; }
last_slot=$(((missed + 1) * 32 - 1))
until get -o "$work/last.json" "$beacon/eth/v1/beacon/headers/$last_slot" 2>/dev/null; do
  last_slot=$((last_slot - 1))
  [ "$last_slot" -gt $((missed * 32)) ] || { echo "epoch $missed has no block" >&2; exit 1; }
done
witness "$missed" > "$work/missed.json"
after="$(check_mix "$missed" "$(jq -er '.seed' "$work/missed.json")")"
after_block="$(execution_at_slot "$(jq -er '.slot' <<< "$after")")"
[ "$(jq -er '.parentBeaconBlockRoot' <<< "$after_block")" = "$(jq -er '.data.root' "$work/last.json")" ] ||
  { echo "the block after epoch $missed does not follow slot $last_slot" >&2; exit 1; }

mkdir -p "$(dirname "$out")"
jq -n --slurpfile witness "$work/witness.json" --slurpfile missed "$work/missed.json" \
  --slurpfile last "$work/last.json" --argjson turn "$scheduled" --argjson timestamp "$timestamp" \
  --argjson genesis "$genesis" --argjson first "$first" --argjson after "$after" \
  --argjson afterTimestamp "$(($(jq -er '.timestamp' <<< "$after_block")))" '{
    beaconGenesisTime: $genesis,
    turn: $turn,
    timestamp: $timestamp,
    proof: $witness[0],
    firstBlockAfter: $first,
    missed: {
      proof: $missed[0],
      firstBlockAfter: $after,
      lastBlockBefore: {
        timestamp: $afterTimestamp,
        beaconRoot: $last[0].data.root,
        header: ($last[0].data.header.message | {
          slot: (.slot | tonumber), proposerIndex: (.proposer_index | tonumber),
          parentRoot: .parent_root, stateRoot: .state_root, bodyRoot: .body_root
        })
      }
    }
  }' > "$out"
echo "wrote $out: epoch $epoch (turn $scheduled) and missed-slot epoch $missed from slot $state_slot's $fork state"
