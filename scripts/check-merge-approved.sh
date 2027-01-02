#!/usr/bin/env bash
# Passes a merge group only when every pull request in it has the owner's go-ahead. A pull request has it when the
# latest `merge-approved` commit status on its current head is `success` and was posted by $APPROVER.
# `.github/workflows/merge-approval.yaml` runs the script on every merge group. The script exits 0 when every pull
# request in the group has the go-ahead, and exits with a nonzero status otherwise.
#
# The script finds the group's pull requests through the merge queue. Each queue entry's commit sits on the entry
# ahead of it, so following base commits down from the group's head names every pull request in the group. The chain
# stops at the first commit that no entry owns. That commit must be on the target branch.
#
# Environment:
# - GH_TOKEN authenticates `gh`.
# - REPO is the repository, as `owner/name`.
# - BASE_REF, HEAD_REF and GROUP_SHA are the merge group's target branch, ref and head commit.
# - APPROVER is the owner's GitHub login.
# - MERGE_APPROVED_RETRY_DELAYS is optional. It lists the seconds to wait before each retry of a read. The default is
#   "10 30".
# - MERGE_APPROVED_RETRY_BUDGET is optional. It limits the seconds of delay that all reads together may use. The
#   default is 120.

set -euo pipefail

: "${REPO:?}" "${BASE_REF:?}" "${HEAD_REF:?}" "${GROUP_SHA:?}" "${APPROVER:?}"
branch=${BASE_REF#refs/heads/}

# Runs `gh api` and retries it after each delay in MERGE_APPROVED_RETRY_DELAYS. It retries only when the call failed
# on a 5xx answer, or on a transport error before any answer came. A 4xx answer, a GraphQL error and any other
# failure fail at once, so a retry never changes the verdict. The delays of all reads together stay within
# MERGE_APPROVED_RETRY_BUDGET seconds, which is inside the job's five-minute timeout.
slept=0
gh_read() {
  local out err status code attempt=0 delay transient
  local -a delays
  read -r -a delays <<<"${MERGE_APPROVED_RETRY_DELAYS:-10 30}"
  err=$(mktemp)
  while true; do
    status=0
    out=$(gh api "$@" 2>"$err") || status=$?
    if [[ $status -eq 0 ]]; then
      rm -f "$err"
      printf '%s\n' "$out"
      return 0
    fi
    # `gh` prints "(HTTP 502)" after a JSON error message, and a bare "HTTP 502" for any other body.
    code=$(grep -oE 'HTTP [0-9]{3}' "$err" | head -n 1 | cut -d' ' -f2 || true)
    transient=0
    if [[ $code == 5?? ]]; then
      transient=1
    elif [[ -z $code ]] && grep -qE \
      'dial tcp|i/o timeout|TLS handshake timeout|Client\.Timeout exceeded|context deadline exceeded|: EOF|unexpected EOF|GOAWAY|connection reset by peer|connection refused|no such host|error connecting|network is unreachable|no route to host|broken pipe' "$err"; then
      transient=1
    fi
    delay=${delays[attempt]:-}
    if (( transient == 0 )) || [[ -z $delay ]] || (( slept + delay > ${MERGE_APPROVED_RETRY_BUDGET:-120} )); then
      cat "$err" >&2
      (( attempt == 0 )) || echo "::error::gh api $1 failed after $((attempt + 1)) attempts." >&2
      rm -f "$err"
      return "$status"
    fi
    attempt=$((attempt + 1))
    slept=$((slept + delay))
    echo "::warning::gh api failed ($(head -n 1 "$err")); retry $attempt in ${delay}s." >&2
    sleep "$delay"
  done
}

# The queue names a group's ref after the pull request that the group was built for.
if [[ ! $HEAD_REF =~ ^refs/heads/gh-readonly-queue/$branch/pr-([0-9]+)-[0-9a-f]{40}$ ]]; then
  echo "::error::$HEAD_REF is not a merge queue ref for $branch."
  exit 1
fi
group_pr=${BASH_REMATCH[1]}

# shellcheck disable=SC2016 # GraphQL variables, not shell ones.
queue=$(gh_read graphql -f owner="${REPO%/*}" -f name="${REPO#*/}" -f branch="$branch" -f query='
  query($owner: String!, $name: String!, $branch: String!) {
    repository(owner: $owner, name: $name) {
      mergeQueue(branch: $branch) {
        entries(first: 100) {
          nodes { baseCommit { oid } headCommit { oid } pullRequest { number headRefOid } }
        }
      }
    }
  }')

# Follows the base commits down from the group's head. Each step gives one queue entry, and the chain stops at the
# first commit that is no entry's. `prs` lists the entries' pull requests, and `root` is the commit where the chain
# stopped.
chain=$(jq -c --arg head "$GROUP_SHA" '
  (.data.repository.mergeQueue.entries.nodes // []
    | map(select(.headCommit != null) | {key: .headCommit.oid, value: .}) | from_entries) as $entries
  | [$head | recurse($entries[.].baseCommit.oid // empty)] as $commits
  | {root: $commits[-1], prs: [$commits[:-1][] | $entries[.].pullRequest]}' <<<"$queue")

if [[ $(jq -r '.prs[0].number // empty' <<<"$chain") != "$group_pr" ]]; then
  echo "::error::The merge queue has no entry for #$group_pr at $GROUP_SHA."
  exit 1
fi

# The group may hold nothing but its entries' commits on top of the branch. The comparison status must therefore be
# `identical` or `behind`.
root=$(jq -r .root <<<"$chain")
on_branch=$(gh_read "repos/$REPO/compare/$branch...$root" | jq -r .status)
if [[ $on_branch != identical && $on_branch != behind ]]; then
  echo "::error::$root, under the group's queue entries, is not on $branch (compare: $on_branch)."
  exit 1
fi

failed=0
for pr in $(jq -r '.prs[] | "\(.number):\(.headRefOid)"' <<<"$chain"); do
  number=${pr%%:*} head=${pr#*:}
  # GitHub lists statuses newest first. The branch rules read the latest status of each context, so the first
  # `merge-approved` status is the one that counts.
  latest=$(gh_read --paginate "repos/$REPO/commits/$head/statuses?per_page=100" | jq -rs '
    add // [] | map(select(.context == "merge-approved")) | first
    | if . == null then "missing" else "\(.state) from \(.creator.login)" end')
  if [[ $latest == "success from $APPROVER" ]]; then
    echo "#$number at $head: merge-approved, $latest."
  else
    echo "::error::#$number at $head: the latest merge-approved status is $latest, not success from $APPROVER."
    failed=1
  fi
done
exit "$failed"
