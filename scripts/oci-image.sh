# shellcheck shell=bash
# Sourced by scripts/build-prover-image.sh and scripts/build-watcher-image.sh, from the repository's root. It builds an
# image for linux/amd64 from a commit, and writes it as an OCI archive with the image's digest.
#
# Only the commit's files and one directory that the caller names go into the build. SOURCE_DATE_EPOCH is the commit's
# time. The same commit and directory therefore give the same archive and digest on any machine. The digest is the
# SHA-256 of the image's OCI manifest. A registry that the archive is copied to identifies the image by that digest.
#
# Docker's classic image store cannot load an archive that holds only an OCI image layout. BuildKit's `docker` exporter
# therefore writes the archive, with both the OCI layout and Docker's `manifest.json`. skopeo copies the archive as an
# `oci-archive:`, and `docker load` reads it with either of Docker's image stores. `oci-mediatypes=true` keeps the
# image's manifest an OCI manifest, so its digest is the one the `oci` exporter gives, and the check below accepts it.
#
# An archive's bytes depend on the version of BuildKit that writes it. The build therefore runs in a BuildKit builder
# of its own, at a pinned version. The function creates the builder, and removes it with its cache when it returns. It
# changes no other builder and no Docker setting. The builder pulls from Docker Hub through the registry mirrors that
# the Docker daemon is configured with, in the same way as the daemon's own builds.
#
# Needs Docker with buildx, git and jq.

# Builds the image that the Dockerfile <dockerfile> describes from the commit <commit>, with the directory <dir> as the
# build context <context>. Writes the image to <out-dir>/<name>.tar, writes its digest, `sha256:<hex>`, to
# <out-dir>/<name>.digest, and prints the digest. <out-dir> must exist. It runs in a subshell of its own, so that its
# cleanup runs however it ends and leaves the caller's traps alone.
#
# Usage: oci_image <name> <dockerfile> <commit> <context> <dir> <out-dir>
oci_image() (
  set -euo pipefail
  local name=$1 dockerfile=$2 commit=$3 context=$4 dir=$5 dest=$6
  local buildkit=moby/buildkit:v0.35.2@sha256:806a47f64ca083ba5729962932a9a5221cce2caf09948e20e671161835091f0c
  local scratch builder epoch mirrors digest
  scratch=$(mktemp -d)
  builder="$name-$(basename "$scratch" | tr -c 'a-zA-Z0-9\n' '-')"
  trap 'docker buildx rm --force "$builder" > /dev/null 2>&1 || true; rm -rf "$scratch"' EXIT
  epoch=$(git log -1 --format=%ct "$commit")
  echo "oci-image: building $name from $commit (SOURCE_DATE_EPOCH=$epoch)" >&2

  # The daemon lists each mirror as a URL, such as https://mirror.gcr.io/. BuildKit's configuration expects a host
  # name, such as mirror.gcr.io. jq writes the host names as a JSON array of strings, which is also a TOML array.
  mirrors=$(docker info --format '{{range .RegistryConfig.Mirrors}}{{println .}}{{end}}' \
    | sed -E 's#^[a-z]+://##; s#/+$##')
  printf '[registry."docker.io"]\nmirrors = %s\n' "$(jq -cRn '[inputs | select(length > 0)]' <<< "$mirrors")" \
    > "$scratch/buildkitd.toml"
  docker buildx create --name "$builder" --driver docker-container --driver-opt "image=$buildkit" \
    --buildkitd-config "$scratch/buildkitd.toml" --bootstrap > /dev/null

  # Git writes each file's mode with its `tar.umask` taken away, which a user's git config may set. The umask is fixed
  # here, so files are 0644, directories and executables 0755, and an image that copies them does not depend on it.
  git -c tar.umask=0022 archive --format=tar "$commit" |
    docker buildx build --builder "$builder" \
      --platform linux/amd64 \
      --file "$dockerfile" \
      --build-arg SOURCE_DATE_EPOCH="$epoch" \
      --build-context "$context=$dir" \
      --provenance=false --sbom=false \
      --output "type=docker,dest=$scratch/$name.tar,name=$name,oci-mediatypes=true,rewrite-timestamp=true" \
      -

  # A build for one platform, without attestations, exports one image manifest. That manifest's digest is the image's.
  digest=$(tar -xOf "$scratch/$name.tar" index.json | jq -r '
    if (.manifests | length) == 1 and .manifests[0].mediaType == "application/vnd.oci.image.manifest.v1+json"
    then .manifests[0].digest else error("the archive does not hold exactly one image manifest") end')
  [[ "$digest" =~ ^sha256:[0-9a-f]{64}$ ]] || { echo "oci-image: the image's digest is $digest" >&2; exit 1; }
  mv "$scratch/$name.tar" "$dest/$name.tar"
  echo "$digest" > "$dest/$name.digest"
  echo "oci-image: $dest/$name.tar, digest $digest"
)
