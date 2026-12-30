# check=skip=FromPlatformFlagConstDisallowed
# The image pins linux/amd64 on purpose. The `engine` binary it holds is the enclave image's, which is built for
# x86_64 alone.
#
# The watcher image runs `engine watch`, which follows the trading server's log, replays it and pages when a checkpoint
# that the vault accepted does not match the replay. It holds the `engine` binary and the release's node
# configurations, `config/release/`. Its entry point starts the watcher from the short form of the watcher's config,
# `watcher.toml` in the working directory. The watcher reads everything that belongs to the deployment from those
# configurations (docs/watching.md). A container's arguments are added to `engine watch`, such as `--check`.
#
# The binary comes from the enclave image's initramfs, so a watcher runs the binary that the release's launch
# measurement covers. The base is pinned by digest and the build downloads nothing, so a commit and its enclave image
# build to the same watcher image on any machine.
#
# scripts/build-watcher-image.sh builds the image. The script passes in the committed tree as the build context, and
# the binary it takes from the initramfs as the `engine` context. It writes the image as an OCI archive, with the
# image's digest.

FROM --platform=linux/amd64 debian:trixie-20261005-slim@sha256:a29215f6a35e51e22adffa17f89e9d2ef06214e64a2bad10d765c46aea49f11f
# The binary comes from outside the committed tree, so its file mode is that of the machine that unpacked it. `--chmod`
# sets the mode, so that the image does not depend on that machine. scripts/oci-image.sh archives the committed tree
# with fixed modes, so the files below need no `--chmod`.
COPY --from=engine --chmod=0755 engine /usr/local/bin/engine
COPY config/release/ /etc/engine/release/
COPY LICENSE /usr/share/doc/engine/LICENSE
WORKDIR /watch
ENTRYPOINT ["engine", "watch", "--release", "/etc/engine/release", "--config", "watcher.toml"]
