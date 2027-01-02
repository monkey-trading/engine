#!/usr/bin/env bash
# Holds every Rust source file of each opted-in package to a maximum number of code lines.
#
# A code line is any line that is not a comment. A line whose first characters, after spaces and tabs, are `//`
# is a comment. That covers `///` and `//!` documentation. A block comment that opens at the start of a line is a
# comment, from its `/*` to the `*/` that closes it, including the blank lines inside it. Rust nests block
# comments, so the script tracks their depth. A line that holds code outside every block comment counts as code,
# whether the code comes before or after a comment. A blank line outside a comment also counts as code. A
# carriage return at the end of a line is ignored, so files with CRLF line endings count the same way. The cap
# counts code lines only, so that a file's comments can be as long as plain writing needs.
#
# A block comment that opens after code on a line is not tracked, so the lines inside it count as code. A `/*`
# inside a string on a code line therefore cannot hide the code after it.
#
# The packages, their caps and their exempt paths are the `check_pkg` calls near the end of the script. The script
# lists each file over its cap and exits 1, and it exits 0 when every file is within its cap. It reads only files
# whose names end in `.rs`. `scripts/check-file-loc-test.sh` tests it.

set -euo pipefail

cd "$(dirname "$0")/.."

fail=0

# Prints `<code lines> <path>` for each file over `max` code lines.
CODE_LINES='
function flush() { if (file != "" && count > max) print count, file }
FNR == 1 { flush(); file = FILENAME; count = 0; depth = 0 }
{
  line = $0
  sub(/\r$/, "", line)
  if (depth == 0) {
    sub(/^[ \t]+/, "", line)
    if (substr(line, 1, 2) == "//") next
    if (substr(line, 1, 2) != "/*") { count++; next }
  }
  # The line starts inside a block comment or opens one, so read it in order.
  n = length(line)
  for (i = 1; i <= n; i++) {
    two = substr(line, i, 2)
    if (depth > 0) {
      if (two == "/*") { depth++; i++ } else if (two == "*/") { depth--; i++ }
      continue
    }
    c = substr(line, i, 1)
    if (c == " " || c == "\t") continue
    if (two == "/*") { depth++; i++; continue }
    if (two != "//") count++
    break
  }
}
END { flush() }'

# check_pkg <package-dir> <max-lines> [exempt-path ...]
check_pkg() {
  local pkg=$1 max=$2
  shift 2
  local offenders
  offenders=$(find "$pkg" -name '*.rs' -not -path '*/target/*' -print0 | xargs -0 awk -v max="$max" "$CODE_LINES")
  for exempt in "$@"; do
    offenders=$(echo "$offenders" | awk -v ex="$exempt" '$2 != ex')
  done
  if [[ -n "$offenders" ]]; then
    echo "Rust files in $pkg over $max code lines:"
    echo "$offenders"
    fail=1
  fi
}

# The protocol versions and the engine's events are each one documented enum, and a module split cannot divide an enum.
check_pkg crates/core 500 crates/core/src/protocol/versions.rs crates/core/src/event/mod.rs
check_pkg crates/node 500
check_pkg crates/verify 500
check_pkg crates/verify-wasm 500
check_pkg crates/wire 500
check_pkg guest/program 500
check_pkg guest/host 500
check_pkg contracts/sp1-vectors 500

if [[ "$fail" -ne 0 ]]; then
  exit 1
fi
echo "All checked Rust files are within their code line caps."
