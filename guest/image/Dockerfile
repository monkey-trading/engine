# check=skip=FromPlatformFlagConstDisallowed
# Every stage pins linux/amd64 on purpose. SP1 builds its GPU prover for x86_64 alone, so the image is x86_64 on
# whatever machine builds it.
#
# The prover image proves one step of a replay dispute. It holds four parts: the `engine-guest` host tool, the
# release's guest program, SP1's GPU prover and the CUDA runtime library that the GPU prover loads. Its entry point is
# `engine-guest prove` on the guest program. A container's arguments are therefore the step's input, the proof's path
# and the options of `prove` (guest/README.md). The machine that runs the container supplies the GPU's driver.
#
# SP1's executor stores the guest's memory and its trace in shared memory, `/dev/shm`. Docker gives a container 64 MiB
# of shared memory by default, which is too little. docs/proving.md runs the container with `--ipc=host`, which gives
# the container the machine's own shared memory.
#
# Every input is pinned by a digest or a checksum. Every timestamp comes from SOURCE_DATE_EPOCH. A commit and a guest
# program therefore build to the same image on any machine. Every download that a build step makes runs under
# image/retry, which runs the same pinned download up to five times.
#
# scripts/build-prover-image.sh builds the image. The script passes in the committed tree as the build context, and
# the guest program's ELF, which scripts/build-guest.sh builds, as the `guest` context. It writes the image as an OCI
# archive, with the image's digest.

ARG SOURCE_DATE_EPOCH
ARG DEBIAN_SNAPSHOT=20261005T000000Z
# protoc, with which the build of SP1's prover compiles SP1's protobuf definitions. scripts/build-guest-host.sh pins
# the same release.
ARG PROTOC_VERSION=36.2
ARG PROTOC_SHA256=121f6c7afe1d4d0e3ea6aab9432038599250134cbf4474cb1167d2c7decd4278
# SP1's GPU prover, `sp1-gpu-server`, from SP1's release of the SDK version that guest/host/Cargo.toml pins. SP1's CUDA
# client runs the binary only when the binary's `--version` prints the client's version. The downloads stage checks
# that the host's lockfile pins this version of the SDK.
ARG SP1_VERSION=6.10.0
ARG SP1_GPU_SERVER_SHA256=20ee4b96fa6e5a2ce8a9da523ee42b75c698658ae1d4366e57b52bdd642f1bdb
# NVIDIA's CUDA runtime library, `libcudart.so.12`, from NVIDIA's redistributable archive. sp1-gpu-server is built
# with CUDA 12.8, and this is CUDA 12.8's last runtime.
ARG CUDART_VERSION=12.8.90
ARG CUDART_SHA256=8d566b5fe745c46842dc16945cf36686227536decd2302c372be86da37faca68

# The download tools, from the fixed Debian snapshot that image/Dockerfile uses, with the apt settings in
# image/apt.conf.
FROM --platform=linux/amd64 debian:trixie-20261005-slim@sha256:a29215f6a35e51e22adffa17f89e9d2ef06214e64a2bad10d765c46aea49f11f AS tools
ARG DEBIAN_SNAPSHOT
COPY image/retry /usr/local/bin/retry
COPY image/apt.conf /etc/apt/apt.conf.d/80snapshot
RUN printf '%s\n' \
      'Types: deb' \
      "URIs: http://snapshot.debian.org/archive/debian/$DEBIAN_SNAPSHOT" \
      'Suites: trixie trixie-updates' \
      'Components: main' \
      'Signed-By: /usr/share/keyrings/debian-archive-keyring.pgp' \
      '' \
      'Types: deb' \
      "URIs: http://snapshot.debian.org/archive/debian-security/$DEBIAN_SNAPSHOT" \
      'Suites: trixie-security' \
      'Components: main' \
      'Signed-By: /usr/share/keyrings/debian-archive-keyring.pgp' \
      > /etc/apt/sources.list.d/debian.sources \
 && retry apt-get update \
 && retry apt-get install -y --no-install-recommends ca-certificates curl unzip xz-utils \
 && rm -rf /var/lib/apt/lists/*

# protoc, SP1's GPU prover and the CUDA runtime, each checked against its SHA-256. The build first fails if the host's
# lockfile pins another version of SP1's SDK than SP1_VERSION.
FROM tools AS downloads
ARG PROTOC_VERSION
ARG PROTOC_SHA256
ARG SP1_VERSION
ARG SP1_GPU_SERVER_SHA256
ARG CUDART_VERSION
ARG CUDART_SHA256
WORKDIR /downloads
COPY guest/host/Cargo.lock host-Cargo.lock
RUN grep -A1 -x 'name = "sp1-sdk"' host-Cargo.lock | grep -qx "version = \"$SP1_VERSION\"" \
 || { echo "guest/host/Cargo.lock pins another sp1-sdk than SP1_VERSION, $SP1_VERSION" >&2; exit 1; }
RUN retry curl -fsSL --connect-timeout 30 --speed-limit 1000 --speed-time 60 -o protoc.zip \
      "https://github.com/protocolbuffers/protobuf/releases/download/v$PROTOC_VERSION/protoc-$PROTOC_VERSION-linux-x86_64.zip" \
 && echo "$PROTOC_SHA256  protoc.zip" | sha256sum -c - \
 && unzip -q protoc.zip -d /protoc \
 && retry curl -fsSL --connect-timeout 30 --speed-limit 1000 --speed-time 60 -o gpu.tar.gz \
      "https://github.com/succinctlabs/sp1/releases/download/v$SP1_VERSION/sp1_gpu_server_v${SP1_VERSION}_x86_64.tar.gz" \
 && echo "$SP1_GPU_SERVER_SHA256  gpu.tar.gz" | sha256sum -c - \
 && mkdir /gpu \
 && tar --no-same-owner -xzf gpu.tar.gz -C /gpu sp1-gpu-server \
 && retry curl -fsSL --connect-timeout 30 --speed-limit 1000 --speed-time 60 -o cudart.tar.xz \
      "https://developer.download.nvidia.com/compute/cuda/redist/cuda_cudart/linux-x86_64/cuda_cudart-linux-x86_64-$CUDART_VERSION-archive.tar.xz" \
 && echo "$CUDART_SHA256  cudart.tar.xz" | sha256sum -c - \
 && mkdir /cudart \
 && tar --no-same-owner -xJf cudart.tar.xz -C /cudart --strip-components=1 \
      "cuda_cudart-linux-x86_64-$CUDART_VERSION-archive/LICENSE" \
      "cuda_cudart-linux-x86_64-$CUDART_VERSION-archive/lib/libcudart.so.$CUDART_VERSION"

# `engine-guest`, built with the Rust toolchain that image/Dockerfile builds the trading server with. The build script
# of SP1's runner crate, `sp1-core-executor-runner`, runs cargo twice more. It reads the runner crate's metadata from
# that crate's own lockfile, and it builds `sp1-core-executor-runner-binary` from that crate's own lockfile. The
# crates of the host's lockfile and of those two download under retry. The build then runs offline, and
# `CARGO_NET_OFFLINE` keeps the build script's cargo offline too.
FROM --platform=linux/amd64 rust:1.99.1-slim-trixie@sha256:4df2ae8cfdfebdfc13a65da7f253b73d68983dc0339f2719bc17a279c913b13d AS host
COPY --from=tools /usr/local/bin/retry /usr/local/bin/retry
COPY --from=downloads /protoc /protoc
ENV PROTOC=/protoc/bin/protoc
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY guest/host ./guest/host
# The host tool takes the SP1 verifier's differential tool as a path dependency. Its library cuts a proof into the parts
# that the verifier's transactions carry.
COPY contracts/sp1-vectors ./contracts/sp1-vectors
RUN retry cargo fetch --locked --manifest-path guest/host/Cargo.toml \
 && for crate in sp1-core-executor-runner sp1-core-executor-runner-binary; do \
      retry cargo fetch --locked --manifest-path "$(echo "$CARGO_HOME"/registry/src/*/"$crate"-[0-9]*/Cargo.toml)" \
      || exit 1; \
    done \
 && CARGO_NET_OFFLINE=true cargo build --frozen --release --manifest-path guest/host/Cargo.toml --target-dir target \
 && cp target/release/engine-guest /engine-guest

# The image. The GPU prover sits in `$HOME/.sp1/bin`, from where SP1's CUDA client runs it. The CUDA runtime sits under
# its library name, in a directory that the dynamic loader searches by default.
FROM --platform=linux/amd64 debian:trixie-20261005-slim@sha256:a29215f6a35e51e22adffa17f89e9d2ef06214e64a2bad10d765c46aea49f11f
ARG CUDART_VERSION
ENV HOME=/prover
# SP1's CPU prover runs one worker of each kind, with small buffers, unless `docker run -e` sets other values. At these
# settings, a compressed proof of a 12.2 million-cycle step from the guest's budget tests peaked at 37.4 GiB of the
# container's memory (docs/proving.md).
ENV SP1_WORKER_NUM_CORE_WORKERS=1 SP1_WORKER_CORE_BUFFER_SIZE=1 \
    SP1_WORKER_NUM_SPLICING_WORKERS=1 SP1_WORKER_SPLICING_BUFFER_SIZE=1 \
    SP1_WORKER_NUM_RECURSION_PROVER_WORKERS=1 SP1_WORKER_RECURSION_PROVER_BUFFER_SIZE=1
COPY --from=host /engine-guest /usr/local/bin/engine-guest
# The guest program's ELF comes from outside the committed tree, so its file mode is that of the machine that built
# it. `--chmod` sets the mode, so that the image does not depend on that machine.
COPY --from=guest --chmod=0644 engine-guest /prover/engine-guest
COPY --from=downloads /gpu/sp1-gpu-server /prover/.sp1/bin/sp1-gpu-server
COPY --from=downloads /cudart/lib/libcudart.so.$CUDART_VERSION /usr/lib/x86_64-linux-gnu/libcudart.so.12
COPY --from=downloads /cudart/LICENSE /usr/share/doc/libcudart12/LICENSE
WORKDIR /work
ENTRYPOINT ["engine-guest", "prove", "/prover/engine-guest"]
