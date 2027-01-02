#!/usr/bin/env bash
# Checks the enclave image without SEV-SNP hardware. The script boots the image under plain QEMU, which gives no
# hardware quote. The guest's data disk holds `config/dev.toml`, with the API's listen address changed to
# `0.0.0.0:8080`, and a second disk holds an empty log. The check depends on the image's variant, which the image's
# `measurement.json` records.
#
# - For a production image, the script checks that the engine rejects the config's mock providers and that the guest
#   powers off.
# - For a dev image, the script checks three things.
#   - `/v1/attestation` serves a bundle whose SHA-256, followed by 32 zero bytes, is the report data. The bundle names
#     the enclave address, the config file's SHA-256, the TLS key's hash and the ID of the ML-DSA-65 key.
#   - A client pinned to that TLS key connects.
#   - A boot fails when the log directory and the alert outbox are under `/log` and `/alerts`, or under `/dev/log` and
#     `/dev/alerts`, rather than under `/data`. The engine fails to write there, with a read-only file system error,
#     and the guest powers off.
#
# The config comes from this checkout, so check an image that was built from the same checkout. An engine from
# another commit may not accept this checkout's `config/dev.toml`.
#
# Needs qemu-system-x86_64, mke2fs, curl, jq, xxd and sha256sum.
#
# Usage: scripts/check-image.sh <image-dir>

set -euo pipefail

image=$(cd "${1:?usage: $0 <image-dir>}" && pwd)
cd "$(dirname "$0")/.."

variant=$(jq -r .variant "$image/measurement.json")
cmdline=$(jq -r .cmdline "$image/measurement.json")
port=18080
work=$(mktemp -d)
qemu_pid=
deadline=$((SECONDS + 600))

cleanup() {
  if [[ -n "$qemu_pid" ]]; then
    kill "$qemu_pid" 2> /dev/null || true
    wait "$qemu_pid" 2> /dev/null || true
  fi
  rm -rf "$work"
}
trap cleanup EXIT

fail() {
  echo "FAIL: $1" >&2
  echo "--- guest console (last 40 lines) ---" >&2
  tail -n 40 "$work/console.log" >&2 || true
  exit 1
}

# Boots the image in the background. The function reads the config from standard input and puts it on the guest's
# data disk. The awk command changes the API's listen address to every interface, so that the forwarded port reaches
# the API. The metrics address stays on loopback.
boot() {
  rm -rf "$work/data" "$work/data.img" "$work/log.img" "$work/console.log"
  mkdir "$work/data"
  awk '/^\[/ { section = $0 } section == "[node]" && /^listen = / { $0 = "listen = \"0.0.0.0:8080\"" } 1' \
    > "$work/data/config.toml"
  mke2fs -q -t ext4 -d "$work/data" "$work/data.img" 64M
  # The log's own disk, which init mounts at /data/log.
  mke2fs -q -t ext4 "$work/log.img" 64M
  qemu-system-x86_64 -machine "q35,accel=$accel" -m 1G -smp 2 -display none -monitor none -no-reboot \
    -serial "file:$work/console.log" \
    -kernel "$image/vmlinuz" -initrd "$image/initramfs.cpio.gz" -append "$cmdline" \
    -drive "if=virtio,format=raw,file=$work/data.img" -drive "if=virtio,format=raw,file=$work/log.img" \
    -netdev "user,id=net0,hostfwd=tcp:127.0.0.1:$port-:8080" -device virtio-net-pci,netdev=net0,romfile= &
  qemu_pid=$!
}

# Waits for the engine to exit and init to power the guest off, which ends QEMU.
await_poweroff() {
  while kill -0 "$qemu_pid" 2> /dev/null; do
    ((SECONDS < deadline)) || fail "the guest is still running"
    sleep 2
  done
  qemu_pid=
  grep -q 'powering off' "$work/console.log" || fail "the guest stopped without init powering it off"
}

# Another listener on the port would answer in this guest's place.
if (exec 3<> "/dev/tcp/127.0.0.1/$port") 2> /dev/null; then
  fail "port $port is already in use"
fi

accel=tcg
if [[ -w /dev/kvm ]]; then accel=kvm; fi

case $variant in
  production)
    # The config omits `allowed_origins`. A production build rejects the dev origin, which is an `http` origin, before
    # it reaches the mock providers.
    boot < <(grep -v '^allowed_origins' config/dev.toml)
    await_poweroff
    grep -q 'a production build refuses mock providers' "$work/console.log" ||
      fail "the engine did not refuse the mock providers"
    echo "ok: the production image refuses mock providers and powers off"
    ;;
  dev)
    boot < config/dev.toml
    api="https://127.0.0.1:$port"
    # The certificate is self-signed, so this request skips the CA check. The pinned request below checks the key.
    until attestation=$(curl -fsSk --max-time 5 "$api/v1/attestation" 2> /dev/null); do
      kill -0 "$qemu_pid" 2> /dev/null || fail "the guest stopped"
      ((SECONDS < deadline)) || fail "the API did not come up"
      sleep 2
    done
    kill -0 "$qemu_pid" 2> /dev/null || fail "the guest stopped, so another process answered"
    field() { jq -r ".$1" <<< "$attestation" | cut -c3-; }
    bundle=$(field bundle)
    config_hash=$(sha256sum "$work/data/config.toml" | cut -d' ' -f1)
    [[ "$(xxd -r -p <<< "$bundle" | sha256sum | cut -d' ' -f1)$(printf '0%.0s' {1..64})" == "$(field report_data)" ]] ||
      fail "report data is not the bundle's SHA-256 and 32 zero bytes: $attestation"
    tag=$(printf 'engine.attestation.v2' | xxd -p)
    [[ $bundle =~ ^$tag$(field enclave_address)$config_hash$(field tls_public_key_sha256)[0-9a-f]{64}$ ]] ||
      fail "the bundle is not the tag, the address, the config file's SHA-256, the TLS key hash and a PQ key id: $attestation"
    # The ID in the bundle is the keccak-256 of this key. The trading server's own tests check that relation, so this
    # script checks only the key's length.
    [[ "$(jq -r .pq_public_key <<< "$attestation" | base64 -d | wc -c | tr -d ' ')" == 1952 ]] ||
      fail "the attestation serves no 1952-byte ML-DSA-65 key: $attestation"
    [[ $(field config_sha256) == "$config_hash" ]] || fail "config_sha256 is not the config file's SHA-256"
    pin=$(xxd -r -p <<< "${bundle:146:64}" | base64)
    curl -fsS --max-time 5 --insecure --pinnedpubkey "sha256//$pin" "$api/v1/health" > /dev/null ||
      fail "a client pinned to the bundle's TLS key cannot connect"
    echo "ok: the dev image attests config 0x$config_hash and serves TLS under the key its bundle names"

    kill "$qemu_pid"
    wait "$qemu_pid" 2> /dev/null || true
    # The config rejects an alert outbox that is not beside the log, so the sed command moves the outbox with the log.
    for parent in "" /dev; do
      boot < <(sed -e "s|^log_dir = .*|log_dir = \"$parent/log\"|" \
        -e "s|^outbox = { dir = \"[^\"]*\"|outbox = { dir = \"$parent/alerts\"|" config/dev.toml)
      await_poweroff
      grep -q 'Read-only file system' "$work/console.log" ||
        fail "the engine did not fail to write under ${parent:-/}"
      echo "ok: the dev image refuses a log directory and alert outbox under ${parent:-/} and powers off"
    done
    ;;
  *)
    fail "unknown variant: $variant"
    ;;
esac
