#!/usr/bin/env bash
# Builds the replay dispute's prover image (guest/image/Dockerfile) for linux/amd64, from a commit and the guest
# program's ELF. Writes the image as an OCI archive to <out-dir>/engine-prover.tar, writes the image's digest,
# `sha256:<hex>`, to <out-dir>/engine-prover.digest, and prints the digest.
#
# Only the commit's files and the ELF go into the build. SOURCE_DATE_EPOCH is the commit's time. The same commit and
# ELF therefore give the same archive and digest on any machine. The digest is the SHA-256 of the image's OCI
# manifest. A registry that the archive is copied to identifies the image by that digest.
#
# Docker's classic image store cannot load an archive that holds only an OCI image layout. BuildKit's `docker` exporter
# therefore writes the archive, with both the OCI layout and Docker's `manifest.json`. skopeo copies the archive as an
# `oci-archive:`, and `docker load` reads it with either of Docker's image stores. `oci-mediatypes=true` keeps the
# image's manifest an OCI manifest, so its digest is the one the `oci` exporter gives, and the check below accepts it.
#
# An archive's bytes depend on the version of BuildKit that writes it. The build therefore runs in a BuildKit builder
# of its own, at a pinned version. The script creates the builder, and removes it with its cache when the script
# exits. It changes no other builder and no Docker setting. The builder pulls from Docker Hub through the registry
# mirrors that the Docker daemon is configured with, in the same way as the daemon's own builds.
#
# Needs Docker with buildx, git and jq.
#
# Usage: scripts/build-prover-image.sh [--ref <commit>] <guest-elf> <out-dir>
set -euo pipefail

buildkit=moby/buildkit:v0.35.2@sha256:806a47f64ca083ba5729962932a9a5221cce2caf09948e20e671161835091f0c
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
builder="engine-prover-$(basename "$work" | tr -c 'a-zA-Z0-9\n' '-')"
cleanup() {
  docker buildx rm --force "$builder" > /dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT
mkdir "$work/guest"
cp "$elf" "$work/guest/engine-guest"
cd "$(dirname "$0")/.."

commit=$(git rev-parse --verify "$ref^{commit}")
epoch=$(git log -1 --format=%ct "$commit")
echo "build-prover-image: building from $commit (SOURCE_DATE_EPOCH=$epoch)" >&2

# The daemon lists each mirror as a URL, such as https://mirror.gcr.io/. BuildKit's configuration expects a host name,
# such as mirror.gcr.io. jq writes the host names as a JSON array of strings, which is also a TOML array.
mirrors=$(docker info --format '{{range .RegistryConfig.Mirrors}}{{println .}}{{end}}' \
  | sed -E 's#^[a-z]+://##; s#/+$##')
printf '[registry."docker.io"]\nmirrors = %s\n' "$(jq -cRn '[inputs | select(length > 0)]' <<< "$mirrors")" \
  > "$work/buildkitd.toml"
docker buildx create --name "$builder" --driver docker-container --driver-opt "image=$buildkit" \
  --buildkitd-config "$work/buildkitd.toml" --bootstrap > /dev/null

git archive --format=tar "$commit" |
  docker buildx build --builder "$builder" \
    --platform linux/amd64 \
    --file guest/image/Dockerfile \
    --build-arg SOURCE_DATE_EPOCH="$epoch" \
    --build-context guest="$work/guest" \
    --provenance=false --sbom=false \
    --output "type=docker,dest=$work/engine-prover.tar,name=engine-prover,oci-mediatypes=true,rewrite-timestamp=true" \
    -

# A build for one platform, without attestations, exports one image manifest. That manifest's digest is the image's.
digest=$(tar -xOf "$work/engine-prover.tar" index.json | jq -r '
  if (.manifests | length) == 1 and .manifests[0].mediaType == "application/vnd.oci.image.manifest.v1+json"
  then .manifests[0].digest else error("the archive does not hold exactly one image manifest") end')
[[ "$digest" =~ ^sha256:[0-9a-f]{64}$ ]] || { echo "build-prover-image: the image's digest is $digest" >&2; exit 1; }
mv "$work/engine-prover.tar" "$out/engine-prover.tar"
echo "$digest" > "$out/engine-prover.digest"
echo "build-prover-image: $out/engine-prover.tar, digest $digest"
