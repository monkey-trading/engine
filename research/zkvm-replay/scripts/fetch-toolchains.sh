#!/bin/sh
# Downloads the two guest toolchains and protoc, which the SP1 host builds with, at pinned tags, checks each
# against its pinned SHA-256 and unpacks it under <dir>/sp1, <dir>/r0 and <dir>/protoc.
#   fetch-toolchains.sh <dir>
set -eu
dir="$1"
dl="$dir/downloads"
mkdir -p "$dl"
fetch() { # name url sha256
  curl -fsSL --retry 3 -o "$dl/$1" "$2"
  echo "$3  $dl/$1" | shasum -a 256 -c -
}
fetch sp1-succinct-1.96.0-64bit-v3-aarch64-apple-darwin.tar.gz \
  https://github.com/succinctlabs/rust/releases/download/succinct-1.96.0-64bit-v3/rust-toolchain-aarch64-apple-darwin.tar.gz \
  a8e9e9695af87d8d1277e7febb8ca238004d634ff489158b32fe04e71fea63b3
fetch r0-1.97.0-aarch64-apple-darwin.tar.gz \
  https://github.com/risc0/rust/releases/download/r0.1.97.0/rust-toolchain-aarch64-apple-darwin.tar.gz \
  85070d82aebbe8e1027e75f2cd0c781f5c82c0ae7e06697218be9d8b71dec15d
fetch protoc-36.2-osx-aarch_64.zip \
  https://github.com/protocolbuffers/protobuf/releases/download/v36.2/protoc-36.2-osx-aarch_64.zip \
  9cd98a532c5c5e0c4161314de0225de27e4c8a323917b6ea7b1b714d3ae23466
mkdir -p "$dir/sp1" "$dir/r0" "$dir/protoc"
tar -xzf "$dl/sp1-succinct-1.96.0-64bit-v3-aarch64-apple-darwin.tar.gz" -C "$dir/sp1"
tar -xzf "$dl/r0-1.97.0-aarch64-apple-darwin.tar.gz" -C "$dir/r0"
unzip -q -o "$dl/protoc-36.2-osx-aarch_64.zip" -d "$dir/protoc"
rm -r "$dl"
