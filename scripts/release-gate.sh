#!/usr/bin/env bash
# This script is the release's gate. `.github/workflows/release-build.yaml` runs it in a checkout of the commit to
# build, with every branch and tag fetched. `scripts/release-test.sh` tests it.
#
# When `TAG` is set, the script exits with status 1 unless all of these hold:
#   - `TAG` is a `v` followed by `MAJOR.MINOR.PATCH`, or by `MAJOR.MINOR.PATCH-rc.N` for a staging pre-release.
#   - `TAG` names the checked-out commit.
#   - That commit is on `origin/main`.
#   - The commit has a passing `ci.yaml` run that ran every job. That is a run of a push to `main`, of the nightly
#     schedule or of a manual dispatch.
#
# When `TAG` is empty, the run is a dry run. The script then prints each failure as a warning and goes on.
#
# The script writes three values to `$GITHUB_OUTPUT`: `sha`, `name` and `prerelease`. The `name` is the tag. For a dry
# run, it is `dry-run-` and the first 12 characters of the commit hash. The `prerelease` value is `true` for an
# `-rc.N` tag. When `$GITHUB_STEP_SUMMARY` is set, the script also writes the release's name and commit to it.
#
# The script needs git, jq, and `gh` with `GH_REPO` set and a token that reads the repository's workflow runs.
#
# Usage: TAG=<tag or empty> scripts/release-gate.sh
set -euo pipefail

TAG=${TAG:-}
prerelease=false
sha=$(git rev-parse --verify 'HEAD^{commit}')
refuse() {
  if [[ -n "$TAG" ]]; then
    echo "::error::$1"
    exit 1
  fi
  echo "::warning::$1; a tag would be refused"
}

if [[ -n "$TAG" ]]; then
  [[ "$TAG" =~ ^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-rc\.(0|[1-9][0-9]*))?$ ]] ||
    refuse "$TAG is not a v followed by MAJOR.MINOR.PATCH, or MAJOR.MINOR.PATCH-rc.N"
  if [[ "$TAG" == *-rc.* ]]; then prerelease=true; fi
  [[ "$(git rev-parse --verify --quiet "refs/tags/$TAG^{commit}")" == "$sha" ]] ||
    refuse "$TAG does not name the commit $sha"
  name=$TAG
else
  name="dry-run-${sha:0:12}"
fi
git merge-base --is-ancestor "$sha" origin/main || refuse "$sha is not a commit of main"
# A run for a pull request or a merge group skips the jobs that its changes do not reach, so only the other events
# count.
passed=$(gh api "repos/$GH_REPO/actions/workflows/ci.yaml/runs?head_sha=$sha&status=success&per_page=100" |
  jq '[.workflow_runs[] | select(.event == "push" or .event == "schedule" or .event == "workflow_dispatch")] | length')
((passed > 0)) || refuse "no ci.yaml run that ran every job passed on $sha"

echo "sha=$sha" >> "$GITHUB_OUTPUT"
echo "name=$name" >> "$GITHUB_OUTPUT"
echo "prerelease=$prerelease" >> "$GITHUB_OUTPUT"
echo "Release $name from $sha" | tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"
