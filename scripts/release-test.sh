#!/usr/bin/env bash
# This script checks the release workflow's logic with `gh` stubbed. It tests two things:
#   - `scripts/release-gate.sh`, on a scratch repository. A tag is released only when it is a `v` followed by
#     `MAJOR.MINOR.PATCH`, or by `MAJOR.MINOR.PATCH-rc.N` for a staging pre-release. The tag must name the checked-out
#     commit of `main`, and that commit must have a passing push, nightly or manual CI run. A dry run warns where a
#     tag would be rejected.
#   - The step of `release.yaml` that creates the draft release, run in the way the workflow runs it. The test covers
#     creating a draft, completing a partial draft, flagging a pre-release, and rejecting a published release without
#     touching it.
#
# The script prints one line for each case, and it exits with status 1 if any case fails. It needs git, jq and yq. It
# touches nothing outside a temporary directory.
#
# Usage: scripts/release-test.sh
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
failed=0
pass() { echo "ok   $1"; }
fail() { echo "FAIL $1"; failed=1; }

# The stub `gh` handles two commands and logs every call to `$CALLS`:
#   - `gh api` answers only a query of the runs of `ci.yaml`. It reads the runs from `$RUNS/<sha>.json`, or uses no
#     runs when that file is absent. It keeps the runs whose conclusion equals the query's `status`, or every run when the
#     status is empty.
#   - `gh release view` answers from `$RELEASE`, which is `none`, `draft` or `published`. Any other `gh release`
#     call only gets logged.
mkdir "$tmp/bin"
cat > "$tmp/bin/gh" << 'EOF'
#!/usr/bin/env bash
echo "$*" >> "$CALLS"
case "$1 $2" in
  "api "*)
    [[ "$2" == repos/*/actions/workflows/ci.yaml/runs\?* ]] || { echo "unexpected query: $2" >&2; exit 1; }
    sha=$(sed -n 's/.*[?&]head_sha=\([0-9a-f]*\).*/\1/p' <<< "$2")
    status=$(sed -n 's/.*[?&]status=\([a-z_]*\).*/\1/p' <<< "$2")
    runs=$(cat "$RUNS/$sha.json" 2> /dev/null || echo '{"workflow_runs": []}')
    jq --arg status "$status" '{workflow_runs: [.workflow_runs[] | select($status == "" or .conclusion == $status)]}' \
      <<< "$runs" ;;
  "release view")
    case "$RELEASE" in none) exit 1 ;; draft) echo true ;; published) echo false ;; esac ;;
esac
EOF
chmod +x "$tmp/bin/gh"
export CALLS="$tmp/calls" RUNS="$tmp/runs" PATH="$tmp/bin:$PATH" GH_REPO=owner/engine
mkdir "$RUNS"

# The scratch repository's `main` (`origin/main`) holds the commits `first` and `second`. A side branch holds one
# commit, `side`, that `main` does not hold.
repo="$tmp/repo"
git init -q -b main "$repo"
commit() { git -C "$repo" -c user.name=t -c user.email=t@t commit -q --allow-empty -m "$1" && git -C "$repo" rev-parse HEAD; }
first=$(commit first)
second=$(commit second)
git -C "$repo" update-ref refs/remotes/origin/main "$second"
git -C "$repo" checkout -q -b side
side=$(commit side)
for tag in v0.1.0 v1.0.0 v0.2.0-rc1 v0.2.0-beta.1 v0.2.0-rc.01 v0.2.0-rc.1 v01.0.0 0.1.0; do git -C "$repo" tag "$tag" "$second"; done
git -C "$repo" tag v0.3.0 "$first"
git -C "$repo" tag v0.4.0 "$side"
git -C "$repo" tag v0.4.0-rc.1 "$side"
# runs <sha> <event>:<conclusion>...
# Writes the `ci.yaml` runs that the stub returns for <sha>.
runs() {
  jq -n --args '{workflow_runs: [$ARGS.positional[] | split(":") | {event: .[0], conclusion: .[1]}]}' "${@:2}" \
    > "$RUNS/$1.json"
}
runs "$second" pull_request:success push:success
runs "$side" push:success

# gate <case> <commit> <tag> <expected exit> <expected output>
# Runs the gate on <commit> with TAG set to <tag>. The case passes when the exit status is as expected and the
# expected text appears in the gate's output or in the values that it writes to `$GITHUB_OUTPUT`.
gate() {
  local name=$1 at=$2 tag=$3 want=$4 expect=$5 out="$tmp/output" log="$tmp/log" got=0
  : > "$out"
  git -C "$repo" checkout -q --detach "$at"
  (cd "$repo" && TAG=$tag GITHUB_OUTPUT=$out "$root/scripts/release-gate.sh") > "$log" 2>&1 || got=$?
  if [[ "$got" == "$want" ]] && grep -qF -- "$expect" "$log" "$out"; then pass "gate: $name"; else
    fail "gate: $name (exit $got, want $want and '$expect')"; sed 's/^/     /' "$log"; fi
}
gate "a tag on main with a push run" "$second" v0.1.0 0 "name=v0.1.0"
gate "the commit it releases" "$second" v0.1.0 0 "sha=$second"
gate "a later major version" "$second" v1.0.0 0 "name=v1.0.0"
gate "a pre-release without a dot" "$second" v0.2.0-rc1 1 "is not a v followed by MAJOR.MINOR.PATCH"
gate "a pre-release of another kind" "$second" v0.2.0-beta.1 1 "is not a v followed by MAJOR.MINOR.PATCH"
gate "a release candidate leading zero" "$second" v0.2.0-rc.01 1 "is not a v followed by MAJOR.MINOR.PATCH"
gate "a staging pre-release" "$second" v0.2.0-rc.1 0 "name=v0.2.0-rc.1"
gate "a staging pre-release is flagged" "$second" v0.2.0-rc.1 0 "prerelease=true"
gate "a release is not" "$second" v0.1.0 0 "prerelease=false"
gate "a pre-release off main" "$side" v0.4.0-rc.1 1 "$side is not a commit of main"
gate "a leading zero" "$second" v01.0.0 1 "is not a v followed by MAJOR.MINOR.PATCH"
gate "no v" "$second" 0.1.0 1 "is not a v followed by MAJOR.MINOR.PATCH"
gate "a tag naming another commit" "$second" v0.3.0 1 "v0.3.0 does not name the commit $second"
gate "a commit off main" "$side" v0.4.0 1 "$side is not a commit of main"
runs "$second" pull_request:success merge_group:success
gate "only pull request and merge group runs" "$second" v0.1.0 1 "no ci.yaml run that ran every job passed"
runs "$second" push:failure schedule:cancelled
gate "a failed push run" "$second" v0.1.0 1 "no ci.yaml run that ran every job passed"
runs "$second" schedule:success
gate "a nightly run" "$second" v0.1.0 0 "name=v0.1.0"
runs "$second" workflow_dispatch:success
gate "a manual run" "$second" v0.1.0 0 "name=v0.1.0"
rm "$RUNS/$second.json"
gate "no run at all" "$second" v0.1.0 1 "no ci.yaml run that ran every job passed"
gate "a dry run off main warns" "$side" "" 0 "::warning::$side is not a commit of main; a tag would be refused"
gate "a dry run with no run warns" "$second" "" 0 "::warning::no ci.yaml run that ran every job passed"
gate "a dry run's name" "$side" "" 0 "name=dry-run-${side:0:12}"

# This is the publish job's step, run with `bash -e`, which is the shell that a `run` step gets when it names none.
step=$(yq '.jobs.publish.steps[] | select(.name == "Create the draft release") | .run' \
  "$root/.github/workflows/release.yaml")
mkdir -p "$tmp/publish/release/files"
touch "$tmp/publish/release/files/vmlinuz" "$tmp/publish/release/files/release.toml" "$tmp/publish/release/notes.md"
# publish <case> <release state> <expected exit> <expected call pattern> <forbidden call pattern> [tag]
# Runs the step with `$RELEASE` set to <release state>. The case passes when the exit status is as expected, a logged
# `gh` call matches the expected pattern, and no logged call matches the forbidden pattern.
publish() {
  local name=$1 got=0
  : > "$CALLS"
  (cd "$tmp/publish" && RELEASE=$2 TAG=${6:-v0.1.0} bash --noprofile --norc -e -c "$step") > "$tmp/log" 2>&1 || got=$?
  if [[ "$got" == "$3" ]] && grep -qE -- "$4" "$CALLS" && ! grep -qE -- "$5" "$CALLS"; then pass "publish: $name"; else
    fail "publish: $name (exit $got)"; sed 's/^/     /' "$CALLS" "$tmp/log"; fi
}
publish "creates the draft" none 0 \
  "^release create v0.1.0 --draft --verify-tag --title v0.1.0 --notes-file release/notes.md release/files/" "upload|edit"
publish "completes a partial draft" draft 0 \
  "^release upload v0.1.0 --clobber release/files/release.toml release/files/vmlinuz$" "create"
publish "rewrites a draft's notes" draft 0 "^release edit v0.1.0 --notes-file release/notes.md$" "create"
publish "creates a pre-release's draft flagged" none 0 \
  "^release create v0.2.0-rc.1 --draft --prerelease --verify-tag --title v0.2.0-rc.1 " "upload|edit" v0.2.0-rc.1
publish "flags a partial pre-release's draft" draft 0 \
  "^release edit v0.2.0-rc.1 --notes-file release/notes.md --prerelease$" "create" v0.2.0-rc.1
publish "does not flag a release" none 0 "^release create v0.1.0 --draft --verify-tag" "prerelease"
publish "refuses a published release" published 1 "^release view v0.1.0" "create|upload|edit"

exit "$failed"
