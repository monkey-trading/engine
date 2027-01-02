#!/bin/sh
# Builds `build/engine-core/` and `build/core-tests/` for the study.
# `build/engine-core/` holds engine-core's source from this checkout, with the research accessors of
# `patches/engine-core-witness.patch` applied. It has a manifest of its own, which copies the line of each
# dependency from the repository's workspace manifest. The guests and the witness builder depend on it.
# `build/core-tests/` holds engine-core's test harness and mass-event cases with the capture hooks added.
# The script stops with an error when any step fails. It checks three failures itself. A dependency may be
# missing from the workspace manifest. The dependencies of `crates/core/Cargo.toml` may differ from the list
# below. A hook may not apply. A failing `patch` has no check of its own, and `set -e` stops the script.
# The script does not build the guests. `build-guests.sh` runs it first and then builds them.
set -eu
study="$(cd "$(dirname "$0")/.." && pwd)"
repo="$(cd "$study/../.." && pwd)"
out="$study/build/engine-core"
rm -rf "$out"
mkdir -p "$out"
cp -R "$repo/crates/core/src" "$out/src"

deps="alloy-primitives alloy-sol-types base64 chrono chrono-tz k256 ml-dsa serde serde_json sha3 thiserror"
{
  printf '[package]\nname = "engine-core"\nversion = "0.1.0"\nedition = "2024"\nlicense = "Apache-2.0"\npublish = false\n\n'
  printf '[features]\nshort-turns = []\ncloseout-oracle = []\n\n[dependencies]\n'
  for dep in $deps; do
    line="$(grep -E "^$dep = " "$repo/Cargo.toml" || true)"
    [ -n "$line" ] || { echo "prepare-core: $dep is not in the workspace manifest" >&2; exit 1; }
    echo "$line"
  done
} > "$out/Cargo.toml"

# Checks that the dependencies in engine-core's own manifest are exactly this list.
listed="$(sed -n '/^\[dependencies\]/,/^\[/p' "$repo/crates/core/Cargo.toml" | grep -E '^[a-z0-9_-]+\.workspace' | sed 's/\.workspace.*//' | sort | tr '\n' ' ')"
expected="$(echo $deps | tr ' ' '\n' | sort | tr '\n' ' ')"
[ "$listed" = "$expected" ] || { echo "prepare-core: engine-core depends on '$listed', not '$expected'" >&2; exit 1; }

patch -s -p3 -d "$out" < "$study/patches/engine-core-witness.patch"
echo "prepare-core: $out from $(git -C "$repo" rev-parse --short HEAD)"

# Copies engine-core's test harness and its mass-event cases, and adds the capture hooks of
# `capture/capture.rs`. `Harness::cmd` and `Book::apply` call the hooks around each command. `timed` arms the
# capture around the command that a case times. The report of a case names what the case captured.
tests="$study/build/core-tests"
rm -rf "$tests"
mkdir -p "$tests/launch_book_benchmark"
for item in common fixtures mass_events_benchmark mass_events_benchmark.rs; do cp -R "$repo/crates/core/tests/$item" "$tests/"; done
cp "$repo/crates/core/tests/launch_book_benchmark/report.rs" "$tests/launch_book_benchmark/report.rs"
# Applies a perl substitution to a copied test file, and stops with an error unless the result holds a marker.
# The arguments are the file below `build/core-tests`, the substitution and the marker.
hook() {
  perl -0pi -e "$2" "$tests/$1"
  grep -q "$3" "$tests/$1" || { echo "prepare-core: the hook into $1 no longer applies" >&2; exit 1; }
}
hook common/mod.rs \
  's/(\n(\s+))let events = self\.engine\.apply\(&sequenced\)\.expect\("in sequence"\);/$1crate::capture::before(&mut self.engine, &sequenced);$1let events = self.engine.apply(&sequenced).expect("in sequence");$1crate::capture::after(&mut self.engine, &events);/' \
  'capture::after(&mut self.engine'
hook common/launch_book/build.rs \
  's/self\.h\.engine\.apply\(&Sequenced \{ seq, ts: self\.h\.ts, cmd \}\)\.expect\("in sequence"\)/let sequenced = Sequenced { seq, ts: self.h.ts, cmd };\n        crate::capture::before(&mut self.h.engine, &sequenced);\n        let events = self.h.engine.apply(&sequenced).expect("in sequence");\n        crate::capture::after(&mut self.h.engine, &events);\n        events/' \
  'capture::after(&mut self.h.engine'
hook launch_book_benchmark/report.rs \
  's/(\n    )let began = Instant::now\(\);\n    let out = work\(\);/$1crate::capture::arm();$1let began = Instant::now();$1let out = work();$1crate::capture::disarm();/' \
  'capture::disarm'
hook mass_events_benchmark/support.rs \
  's/(fn report_limited\(name: &str, us: u128, events: &\[Event\], extra: &str, limit_us: u128\) \{\n)/$1    crate::capture::name(name);\n/; s/(pub fn report_accepted\(name: &str, us: u128, events: &\[Event\], extra: &str\) \{\n)/$1    crate::capture::name(name);\n/' \
  'capture::name(name)'
hook mass_events_benchmark.rs \
  's/\nmod common;\n/\nmod common;\n#[path = "..\/..\/capture\/capture.rs"]\nmod capture;\n/' \
  'mod capture;'
echo "prepare-core: $tests"
