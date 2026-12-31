#!/usr/bin/env bash
# Builds the watcher image (image/watcher/Dockerfile) for linux/amd64, from a commit and the enclave image that
# scripts/build-image.sh built from it. Writes the image as an OCI archive to <out-dir>/engine-watcher.tar, writes the
# image's digest, `sha256:<hex>`, to <out-dir>/engine-watcher.digest, and prints the digest.
#
# The image's `engine` binary is the one in <image-dir>/initramfs.cpio.gz, so a watcher runs the binary that the
# enclave image's launch measurement covers. Only the commit's files and that binary go into the build, so the same
# commit and enclave image give the same archive and digest on any machine. scripts/oci-image.sh describes the build,
# its pinned BuildKit builder and the archive's format.
#
# Needs Docker with buildx, cpio, git, gzip and jq.
#
# Usage: scripts/build-watcher-image.sh [--ref <commit>] <image-dir> <out-dir>
set -euo pipefail

ref=HEAD
positional=()
while [[ $# -gt 0 ]]; do
  case $1 in
    --ref) ref=$2; shift 2 ;;
    -*) echo "build-watcher-image: unknown option: $1" >&2; exit 2 ;;
    *) positional+=("$1"); shift ;;
  esac
done
if [[ ${#positional[@]} != 2 ]]; then
  echo "usage: $0 [--ref <commit>] <image-dir> <out-dir>" >&2
  exit 2
fi
initramfs=${positional[0]}/initramfs.cpio.gz
out=${positional[1]}
[[ -f "$initramfs" ]] || { echo "build-watcher-image: no enclave image initramfs at $initramfs" >&2; exit 1; }
mkdir -p "$out"
out=$(cd "$out" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# image/Dockerfile builds the initramfs by passing the paths that `find .` prints to GNU cpio. GNU cpio drops the
# leading `./` from each path, so the initramfs stores the binary at its root as `engine`.
mkdir "$work/initramfs" "$work/engine"
gzip -dc "$initramfs" | (cd "$work/initramfs" && cpio -i --quiet engine)
[[ -f "$work/initramfs/engine" ]] || { echo "build-watcher-image: $initramfs holds no engine at its root" >&2; exit 1; }
mv "$work/initramfs/engine" "$work/engine/engine"
cd "$(dirname "$0")/.."
# shellcheck source=scripts/oci-image.sh
source scripts/oci-image.sh

commit=$(git rev-parse --verify "$ref^{commit}")
oci_image engine-watcher image/watcher/Dockerfile "$commit" engine "$work/engine" "$out"
