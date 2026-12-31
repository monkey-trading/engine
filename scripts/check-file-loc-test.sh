#!/usr/bin/env bash
# Tests scripts/check-file-loc.sh in a scratch copy of the repository's layout.
#
# The script holds each opted-in package's Rust files to a cap on code lines. A file that grows only by comments
# must pass. A file that grows by one code line past the cap must fail. Each case prints one line, and the test
# exits 1 if any case fails. The test reads each package, its cap and its exempt paths from the script's
# `check_pkg` lines. It needs bash, coreutils, sed, find, xargs and awk.
set -euo pipefail
script="$(cd "$(dirname "$0")" && pwd)/check-file-loc.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fail=0
packages=$(sed -n 's/^check_pkg \([^ ]*\) [0-9]*.*$/\1/p' "$script")
[[ -n "$packages" ]] || { echo "FAIL no opted-in packages found in check-file-loc.sh"; exit 1; }
first=$(echo "$packages" | head -n 1)

# cap <package>
# Prints the package's cap on code lines.
cap() { sed -n "s|^check_pkg $1 \([0-9]*\).*\$|\1|p" "$script"; }
# exempt <package>
# Prints each path that the package's `check_pkg` line exempts, one path to a line.
exempt() { sed -n "s|^check_pkg $1 [0-9]*\(.*\)\$|\1|p" "$script" | tr ' ' '\n' | sed '/^$/d'; }

# scratch <name>
# Makes a fresh repository that holds a copy of the script. Every package in it holds one file at its cap.
scratch() {
  root="$tmp/$1"
  mkdir -p "$root/scripts"
  cp "$script" "$root/scripts/check-file-loc.sh"
  local package
  for package in $packages; do code "$root/$package/src/within.rs" "$(cap "$package")"; done
}
# code <path> <count>
# Writes a Rust file of exactly <count> code lines.
code() {
  mkdir -p "$(dirname "$1")"
  seq "$2" | sed 's/.*/let x = 1;/' > "$1"
}
# run
# Runs the script in the current scratch repository, and prints its status and output as "status|output".
run() {
  local out status=0
  out=$("$root/scripts/check-file-loc.sh" 2>&1) || status=$?
  echo "$status|$out"
}
# expect <name> <status> <result> [substring the output must hold...] [-- substring it must not hold...]
# Checks a result against the wanted status and substrings, and prints one line for the case. When the result
# does not match, it also prints the result and sets `fail`.
expect() {
  local name=$1 want=$2 result=$3 ok=1 mode=want
  shift 3
  [[ "${result%%|*}" == "$want" ]] || ok=0
  for needle; do
    if [[ $needle == -- ]]; then mode=absent; continue; fi
    if [[ $mode == want ]]; then [[ "$result" == *"$needle"* ]] || ok=0; else [[ "$result" != *"$needle"* ]] || ok=0; fi
  done
  if ((ok)); then
    echo "ok   $name"
  else
    echo "FAIL $name: wanted status $want and the listed output, got:"
    echo "${result//$'\n'/$'\n'     }"
    fail=1
  fi
}

done_line="All checked Rust files are within their code line caps."

scratch boundary
expect "a file of exactly its cap passes in every package" 0 "$(run)" "$done_line"

for package in $packages; do
  scratch "over-$(echo "$package" | tr / -)"
  code "$root/$package/src/over.rs" $(($(cap "$package") + 1))
  expect "one code line past the cap fails in $package" 1 "$(run)" "$package/src/over.rs" -- "$done_line"
done

scratch comments
file="$root/$first/src/within.rs"
for _ in $(seq 300); do echo "// a line comment"; echo "/// a doc comment"; echo "    //! an inner doc comment"; done >> "$file"
expect "a file that grows only by line comments passes" 0 "$(run)" "$done_line"

scratch blocks
file="$root/$first/src/within.rs"
{
  echo "/* a block comment"
  for _ in $(seq 200); do echo " * inside it"; echo; done
  echo " */"
  echo "/* an outer block /* with a nested block */ still open"
  echo "   and closed here */"
  echo "    /** a doc block */"
} >> "$file"
expect "a file that grows only by block comments, including blank lines inside them, passes" 0 "$(run)" "$done_line"

scratch blank
echo >> "$root/$first/src/within.rs"
expect "a blank line outside a comment counts as code" 1 "$(run)" "$first/src/within.rs"

scratch trailing
echo "let y = 2; // a comment after code" >> "$root/$first/src/within.rs"
expect "a line that holds code before a comment counts as code" 1 "$(run)" "$first/src/within.rs"

scratch after-block
echo "/* a short block */ let y = 2;" >> "$root/$first/src/within.rs"
expect "code after a block comment that closes on its line counts" 1 "$(run)" "$first/src/within.rs"

scratch two-blocks
echo "/* a */ f(); /* b */" >> "$root/$first/src/within.rs"
expect "code between two block comments on one line counts" 1 "$(run)" "$first/src/within.rs"

scratch reopened
{
  echo "/* a */ /* b opens a second block"
  echo "   still inside it"
  echo "*/"
} >> "$root/$first/src/within.rs"
expect "a block that opens after another closes on the same line hides the lines inside it" 0 "$(run)" "$done_line"

scratch after-multiline-block
{
  echo "/* a block comment"
  echo "   that spans lines */"
  echo "let y = 2;"
} >> "$root/$first/src/within.rs"
expect "a code line after a block comment that spans lines counts" 1 "$(run)" "$first/src/within.rs"

scratch closing-line-code
{
  echo "/* a block comment"
  echo "   closed here */ let y = 2;"
} >> "$root/$first/src/within.rs"
expect "code after the */ that closes a block comment on a later line counts" 1 "$(run)" "$first/src/within.rs"

scratch line-comment-after-block
file="$root/$first/src/header.rs"
echo "/* Header. */ // Example: /*" > "$file"
seq $(($(cap "$first") + 1)) | sed 's/.*/let x = 1;/' >> "$file"
expect "a /* inside a line comment after a closed block opens nothing" 1 "$(run)" "$first/src/header.rs"

scratch string
file="$root/$first/src/string.rs"
echo 'let p = "a/*";' > "$file"
seq "$(cap "$first")" | sed 's/.*/let x = 1;/' >> "$file"
expect "a /* inside a string on a code line hides none of the code after it" 1 "$(run)" "$first/src/string.rs"

scratch crlf
printf '/* Comment. */\r\n/* A block\r\n   closed here */\r\n' >> "$root/$first/src/within.rs"
expect "block comments with CRLF line endings count as comments" 0 "$(run)" "$done_line"

scratch two-files
code "$root/$first/src/second.rs" "$(cap "$first")"
expect "two files at the cap in one package each pass" 0 "$(run)" "$done_line"

scratch nested
code "$root/$first/src/nested/deep.rs" $(($(cap "$first") + 1))
expect "a nested file counts" 1 "$(run)" "$first/src/nested/deep.rs"

scratch target
code "$root/$first/target/debug/build.rs" $(($(cap "$first") + 1))
code "$root/$first/src/notes.txt" $(($(cap "$first") + 1))
expect "a file under target/ and a file that is not Rust do not count" 0 "$(run)" "$done_line"

for package in $packages; do
  for path in $(exempt "$package"); do
    scratch "exempt-$(echo "$path" | tr / -)"
    code "$root/$path" $(($(cap "$package") + 1))
    expect "the exempt path $path may exceed the cap" 0 "$(run)" "$done_line"
  done
done

exit "$fail"
