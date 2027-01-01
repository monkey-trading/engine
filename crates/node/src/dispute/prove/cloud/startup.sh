#!/bin/bash
# The startup script of a cloud prover's instance, which boots Container-Optimized OS. The side sets these instance
# metadata values beside it:
#   engine-prover-bucket   the bucket that carries the step's input and the proof's parts
#   engine-prover-prefix   the prefix of the proof's objects in the bucket
#   engine-prover-image    the prover image, by its digest
#   engine-prover-program  the program hash that the release records, which `engine-guest prove` holds the guest to
#   engine-prover-gpu      `true` to install NVIDIA's driver and prove on SP1's GPU prover
# The script downloads `<prefix>/input`, installs the GPU driver where asked and makes sure the prover image is on the
# instance. Everything it writes goes under `<prefix>/<instance name>/`, its own prefix. It uploads `started` there,
# then proves the input with the image. It runs `engine-guest parts` from the same image, uploads each part to `parts/`
# and then writes the instance's name to `<prefix>/done`. Whatever happened, it uploads the tools' output as
# `prove.log`, then `status`, which holds 0 when the parts are uploaded, or 1 otherwise. The side deletes the instance
# once it reads the status.
#
# Every call to the bucket and the metadata server is tried up to six times, and the status until it is uploaded. The
# instance keeps running after the script ends, so that the side, or the cloud at the side's `max_run`, deletes it with
# its disk. The script reads its metadata from the metadata server and its access token from the instance's service
# account. A test runs it on loopback with METADATA_URL, STORAGE_URL, ENGINE_PROVER_WORK, HOME_OVERRIDE and DOCKER
# pointing at stand-ins.
set -uo pipefail
metadata=${METADATA_URL:-http://metadata.google.internal/computeMetadata/v1}
storage=${STORAGE_URL:-https://storage.googleapis.com}
work=${ENGINE_PROVER_WORK:-/mnt/stateful_partition/engine-prover}
docker=${DOCKER:-docker}
# Container-Optimized OS keeps the root user's home directory read-only, so Docker's credential helper writes here.
export HOME=${HOME_OVERRIDE:-/home/engine-prover}
retry=(--retry 5 --retry-all-errors --retry-delay 2 --connect-timeout 10)

attribute() { curl -fsS "${retry[@]}" --max-time 30 -H 'Metadata-Flavor: Google' "$metadata/instance/$1"; }
token() {
  attribute service-accounts/default/token | sed -E 's/.*"access_token" *: *"([^"]+)".*/\1/'
}
# Object names hold letters, digits, `-`, `.`, `_` and `/`, of which a URL's path or query takes all but `/` as is.
encode() { printf '%s' "$1" | sed 's,/,%2F,g'; }
upload() {
  curl -fsS "${retry[@]}" --max-time 300 -X POST -H "Authorization: Bearer $(token)" \
    -H 'Content-Type: application/octet-stream' --data-binary "@$2" \
    "$storage/upload/storage/v1/b/$bucket/o?uploadType=media&name=$(encode "$1")" > /dev/null
}
download() {
  curl -fsS "${retry[@]}" --max-time 300 -H "Authorization: Bearer $(token)" \
    "$storage/storage/v1/b/$bucket/o/$(encode "$1")?alt=media" -o "$2"
}

bucket='' prefix='' name='' status=1
log=$work/prove.log
# Uploads the log and the status whatever happened, so the side reads why a proof failed. The status is tried until it
# is uploaded, since the side waits for it. Without its metadata, the script cannot reach the bucket.
finish() {
  if [ -n "$bucket" ] && [ -n "$prefix" ] && [ -n "$name" ]; then
    upload "$prefix/$name/prove.log" "$log" || true
    printf '%s' "$status" > "$work/status"
    until upload "$prefix/$name/status" "$work/status"; do sleep 10; done
  fi
}
trap finish EXIT
rm -rf "$work" && mkdir -p "$work/parts" "$HOME" || exit 1
: > "$log"

name=$(attribute name) || exit 1
bucket=$(attribute attributes/engine-prover-bucket) || exit 1
prefix=$(attribute attributes/engine-prover-prefix) || exit 1
image=$(attribute attributes/engine-prover-image) || exit 1
program=$(attribute attributes/engine-prover-program) || exit 1
gpu=$(attribute attributes/engine-prover-gpu) || exit 1

prove() {
  download "$prefix/input" "$work/input" || return 1
  local devices=() gpu_flag=()
  if [ "$gpu" = true ]; then
    cos-extensions install gpu || return 1
    mount --bind /var/lib/nvidia /var/lib/nvidia && mount -o remount,exec /var/lib/nvidia || return 1
    devices=(--volume /var/lib/nvidia/lib64:/usr/local/nvidia/lib64 --env LD_LIBRARY_PATH=/usr/local/nvidia/lib64
      --device /dev/nvidia0:/dev/nvidia0 --device /dev/nvidia-uvm:/dev/nvidia-uvm --device /dev/nvidiactl:/dev/nvidiactl)
    gpu_flag=(--gpu)
  fi
  case "$image" in
    *-docker.pkg.dev/* | gcr.io/* | *.gcr.io/*) docker-credential-gcr configure-docker --registries="${image%%/*}" ;;
  esac
  "$docker" image inspect "$image" > /dev/null 2>&1 || "$docker" pull "$image" || return 1
  printf '%s' "$name" > "$work/name"
  upload "$prefix/$name/started" "$work/name" || return 1
  "$docker" run --rm --ipc=host ${devices[@]+"${devices[@]}"} --volume "$work:/work" "$image" \
    /work/input /work/proof --program "$program" ${gpu_flag[@]+"${gpu_flag[@]}"} || return 1
  "$docker" run --rm --entrypoint engine-guest --volume "$work:/work" "$image" parts /work/proof /work/parts || return 1
  for part in "$work"/parts/*; do
    upload "$prefix/$name/parts/${part##*/}" "$part" || return 1
  done
  upload "$prefix/done" "$work/name" || return 1
}

prove >> "$log" 2>&1 && status=0
