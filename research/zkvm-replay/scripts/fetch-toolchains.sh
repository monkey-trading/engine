#!/bin/sh
# Downloads the two guest toolchains and protoc at pinned tags, checks each against its pinned SHA-256, and
# unpacks it under <dir>/sp1, <dir>/r0 and <dir>/protoc. The SP1 host is built with protoc.
#   fetch-toolchains.sh <dir>
# The script pins archives only for macOS on Apple silicon and for Linux on x86_64. On another platform it
# prints an error and exits with 1, and that platform needs its own archives and checksums. It deletes the
# downloaded archives once it has unpacked them. It does not build the guests. `build-guests.sh` does.
set -eu
dir="$1"
dl="$dir/downloads"
mkdir -p "$dl"
sha256() { if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }
fetch() { # name url sha256
  curl -fsSL --retry 3 -o "$dl/$1" "$2"
  echo "$3  $dl/$1" | sha256 -c -
}
sp1_url=https://github.com/succinctlabs/rust/releases/download/succinct-1.96.0-64bit-v3
r0_url=https://github.com/risc0/rust/releases/download/r0.1.97.0
protoc_url=https://github.com/protocolbuffers/protobuf/releases/download/v36.2
case "$(uname -s)-$(uname -m)" in
  Darwin-arm64)
    sp1=a8e9e9695af87d8d1277e7febb8ca238004d634ff489158b32fe04e71fea63b3
    r0=85070d82aebbe8e1027e75f2cd0c781f5c82c0ae7e06697218be9d8b71dec15d
    protoc=9cd98a532c5c5e0c4161314de0225de27e4c8a323917b6ea7b1b714d3ae23466
    triple=aarch64-apple-darwin
    protoc_name=protoc-36.2-osx-aarch_64.zip ;;
  Linux-x86_64)
    sp1=23905647c8ba007bed72e9207ceada06d08023f4dca73c87a122acbe7468ce07
    r0=100b597d605b706bec94e1d32bfaaf5851df8d75173f986d4b56a3e90916be53
    protoc=121f6c7afe1d4d0e3ea6aab9432038599250134cbf4474cb1167d2c7decd4278
    triple=x86_64-unknown-linux-gnu
    protoc_name=protoc-36.2-linux-x86_64.zip ;;
  *) echo "fetch-toolchains: no pinned archives for $(uname -s) $(uname -m)" >&2; exit 1 ;;
esac
fetch sp1.tar.gz "$sp1_url/rust-toolchain-$triple.tar.gz" "$sp1"
fetch r0.tar.gz "$r0_url/rust-toolchain-$triple.tar.gz" "$r0"
fetch protoc.zip "$protoc_url/$protoc_name" "$protoc"
mkdir -p "$dir/sp1" "$dir/r0" "$dir/protoc"
tar -xzf "$dl/sp1.tar.gz" -C "$dir/sp1"
tar -xzf "$dl/r0.tar.gz" -C "$dir/r0"
if command -v unzip >/dev/null; then unzip -q -o "$dl/protoc.zip" -d "$dir/protoc"
else python3 -I -m zipfile -e "$dl/protoc.zip" "$dir/protoc"; fi
chmod +x "$dir/protoc/bin/protoc"
rm -r "$dl"
