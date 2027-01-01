#!/usr/bin/env bash
# Builds the replay dispute's prover image (guest/image/Dockerfile) for linux/amd64, from a commit and the guest
# program's ELF. Writes the image as an OCI archive to <out-dir>/engine-prover.tar, writes the image's digest,
# `sha256:<hex>`, to <out-dir>/engine-prover.digest, and prints the digest.
#
# Only the commit's files and the ELF go into the build, so the same commit and ELF give the same archive and digest on
# any machine. `scripts/oci-image.sh` describes the build, its pinned BuildKit builder and the archive's format.
#
# Needs Docker with buildx, git and jq.
#
# Usage: scripts/build-prover-image.sh [--ref <commit>] <guest-elf> <out-dir>
set -euo pipefail

ref=HEAD
positional=()
while [[ $# -gt 0 ]]; do
  case $1 in
    --ref) ref=$2; shift 2 ;;
    -*) echo "build-prover-image: unknown option: $1" >&2; exit 2 ;;
    *) positional+=("$1"); shift ;;
  esac
done
if [[ ${#positional[@]} != 2 ]]; then
  echo "usage: $0 [--ref <commit>] <guest-elf> <out-dir>" >&2
  exit 2
fi
elf=${positional[0]}
out=${positional[1]}
[[ -f "$elf" ]] || { echo "build-prover-image: no guest ELF at $elf" >&2; exit 1; }
mkdir -p "$out"
out=$(cd "$out" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/guest"
cp "$elf" "$work/guest/engine-guest"
cd "$(dirname "$0")/.."
# shellcheck source=scripts/oci-image.sh
source scripts/oci-image.sh

commit=$(git rev-parse --verify "$ref^{commit}")
oci_image engine-prover guest/image/Dockerfile "$commit" guest "$work/guest" "$out"
