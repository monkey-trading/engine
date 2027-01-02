#!/usr/bin/env bash
# Tests check-merge-approved.sh against a stubbed GitHub API. The cases are:
# - a group of one entry and a group of three entries;
# - a group whose first entry has already merged;
# - a status from another account, a revoked approval and a missing status;
# - a group that the queue does not hold;
# - a ref that names another pull request or another branch;
# - a base commit that is off the branch, and one that is ahead of it.
#
# The test also checks the retries of the script's reads. A 5xx answer or a network error is retried up to a limit,
# with the default delays. A 4xx answer is not retried. The test prints one line per case and exits 1 if any case
# fails.
set -euo pipefail
script="$(cd "$(dirname "$0")" && pwd)/check-merge-approved.sh"
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
export FIXTURES="$tmp/fixtures" PATH="$tmp/bin:$PATH"
mkdir "$tmp/bin" "$FIXTURES"

# Stubs `gh`. It answers the gate's three reads: the queue, the comparison status of a commit against the branch, and
# a commit's statuses, newest first. It logs every call. A `fault` file holding "<pattern> <count> <message>" makes the
# next <count> calls whose arguments contain <pattern> fail with <message>.
cat > "$tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
[[ $1 == api ]] || exit 1
echo "${*//$'\n'/ }" >> "$FIXTURES/calls"
if [[ -f $FIXTURES/fault ]]; then
  read -r pattern count message < "$FIXTURES/fault"
  if [[ $count -gt 0 && "$*" == *"$pattern"* ]]; then
    echo "$pattern $((count - 1)) $message" > "$FIXTURES/fault"
    echo "gh: $message" >&2
    exit 1
  fi
fi
for arg; do
  case $arg in
    graphql) exec cat "$FIXTURES/queue.json" ;;
    */compare/*) printf '{"status":"%s"}\n' "$(cat "$FIXTURES/compare-${arg##*...}")"; exit ;;
    */statuses*) sha=${arg%/statuses*}; exec cat "$FIXTURES/statuses-${sha##*/}" ;;
  esac
done
exit 1
EOF
chmod +x "$tmp/bin/gh"
# Stubs `sleep`. It logs each delay of the backoff and does not wait.
# shellcheck disable=SC2016 # The stub's own variables.
printf '#!/usr/bin/env bash\necho "$1" >> "$FIXTURES/sleeps"\n' > "$tmp/bin/sleep"
chmod +x "$tmp/bin/sleep"

sha() { printf '%040x' "$1"; }
ref() { echo "refs/heads/gh-readonly-queue/$1/pr-$2-$3"; } # branch pr base
entry() { # pr base head pr-head
  printf '{"baseCommit":{"oid":"%s"},"headCommit":%s,"pullRequest":{"number":%s,"headRefOid":"%s"}}' \
    "$2" "$([ "$3" = null ] && echo null || printf '{"oid":"%s"}' "$3")" "$1" "$4"
}
queue() { local IFS=,; echo "{\"data\":{\"repository\":{\"mergeQueue\":{\"entries\":{\"nodes\":[$*]}}}}}" > "$FIXTURES/queue.json"; }
compare() { echo "$2" > "$FIXTURES/compare-$1"; } # commit status
statuses() { # sha state:creator..., newest first
  local sha=$1 list="" status; shift
  for status; do
    list+="${list:+,}{\"context\":\"merge-approved\",\"state\":\"${status%%:*}\",\"creator\":{\"login\":\"${status#*:}\"}}"
  done
  echo "[{\"context\":\"ci-passed\",\"state\":\"success\",\"creator\":{\"login\":\"github-actions[bot]\"}}${list:+,$list}]" \
    > "$FIXTURES/statuses-$sha"
}

fail=0
check() { # name want head-ref group-sha expected-output
  : > "$FIXTURES/calls"; : > "$FIXTURES/sleeps"
  local out got=pass
  out=$(REPO=org/repo BASE_REF=refs/heads/main HEAD_REF=$3 GROUP_SHA=$4 APPROVER=owner "$script" 2>&1) || got=fail
  if [[ $got == "$2" ]] && grep -qF -- "$5" <<<"$out"; then
    echo "ok   $1"
  else
    echo "FAIL $1: $got, wanted $2 with '$5'"; echo "     ${out//$'\n'/$'\n'     }"; fail=1
  fi
}

main=$(sha 1) c1=$(sha 11) c2=$(sha 12) c3=$(sha 13) c4=$(sha 14)
p1=$(sha 21) p2=$(sha 22) p3=$(sha 23) p4=$(sha 24)
compare "$main" identical
compare "$c1" behind
statuses "$p1" success:owner
statuses "$p2" success:owner failure:owner
statuses "$p3" success:owner
statuses "$p4"

queue "$(entry 101 "$main" "$c1" "$p1")"
check "one approved pull request" pass "$(ref main 101 "$main")" "$c1" "#101 at $p1: merge-approved, success from owner."

# Entries behind the group are no part of it, whether or not the queue has built them.
everyone=("$(entry 101 "$main" "$c1" "$p1")" "$(entry 102 "$c1" "$c2" "$p2")" "$(entry 103 "$c2" "$c3" "$p3")"
  "$(entry 104 "$c3" "$c4" "$p4")" "$(entry 105 "$c4" null "$(sha 25)")")
queue "${everyone[@]}"
check "three approved pull requests, from the head down" pass "$(ref main 103 "$c2")" "$c3" "#101 at $p1"
check "an entry behind the group needs no approval" pass "$(ref main 102 "$c1")" "$c2" "#102 at $p2"
check "an unapproved entry behind the group fails its own group" fail "$(ref main 104 "$c3")" "$c4" \
  "#104 at $p4: the latest merge-approved status is missing"

queue "$(entry 102 "$c1" "$c2" "$p2")" "$(entry 103 "$c2" "$c3" "$p3")"
check "a group whose first entry merged stops at the branch" pass "$(ref main 103 "$c2")" "$c3" "#102 at $p2"

queue "${everyone[@]}"
statuses "$p2" success:other success:owner
check "a later status from another account" fail "$(ref main 103 "$c2")" "$c3" "#102 at $p2: the latest merge-approved status is success from other"
statuses "$p2" failure:owner success:owner
check "an approval the owner revoked" fail "$(ref main 103 "$c2")" "$c3" "is failure from owner"
statuses "$p2"
check "a head without merge-approved" fail "$(ref main 103 "$c2")" "$c3" "#102 at $p2: the latest merge-approved status is missing"
statuses "$p2" success:owner

check "a ref naming another pull request" fail "$(ref main 999 "$c2")" "$c3" "no entry for #999"
check "a ref on another branch" fail "$(ref dev 103 "$c2")" "$c3" "is not a merge queue ref for main"
check "a ref outside the queue" fail refs/heads/main "$c3" "is not a merge queue ref for main"
check "a group the queue does not hold" fail "$(ref main 103 "$c2")" "$(sha 99)" "no entry for #103"
echo '{"data":{"repository":{"mergeQueue":null}}}' > "$FIXTURES/queue.json"
check "no merge queue" fail "$(ref main 103 "$c2")" "$c3" "no entry for #103"

# An entry inside the group has left the queue, so the chain stops at a commit that is ahead of the branch.
queue "$(entry 101 "$main" "$c1" "$p1")" "$(entry 103 "$c2" "$c3" "$p3")"
compare "$c2" ahead
check "a group whose middle entry left the queue" fail "$(ref main 103 "$c2")" "$c3" "is not on main (compare: ahead)"

queue "${everyone[@]}"
compare "$main" diverged
check "a base off the branch" fail "$(ref main 103 "$c2")" "$c3" "is not on main (compare: diverged)"

# A read is retried only after a 5xx answer or a transport error, and the default delays are 10 s and then 30 s.
queue "${everyone[@]}"
compare "$main" identical
calls() { wc -l < "$FIXTURES/calls" | tr -d ' '; }
sleeps() { tr '\n' ' ' < "$FIXTURES/sleeps"; }
retry_case() { # name want fault calls sleeps output [retry delays]
  : > "$FIXTURES/calls"; : > "$FIXTURES/sleeps"
  echo "$3" > "$FIXTURES/fault"
  local out got=pass
  out=$(REPO=org/repo BASE_REF=refs/heads/main HEAD_REF=$(ref main 103 "$c2") GROUP_SHA=$c3 APPROVER=owner \
    MERGE_APPROVED_RETRY_DELAYS=${7-10 30} "$script" 2>&1) || got=fail
  if [[ $got == "$2" && $(calls) -eq $4 && $(sleeps) == "$5" ]] && grep -qF -- "$6" <<<"$out"; then
    echo "ok   $1"
  else
    echo "FAIL $1: $got, $(calls) calls, slept '$(sleeps)', wanted $2, $4 calls, '$5' with '$6'"
    echo "     ${out//$'\n'/$'\n'     }"; fail=1
  fi
  rm -f "$FIXTURES/fault"
}
retry_case "a server error on the queue read, then success" pass "graphql 1 Server Error (HTTP 500)" 6 "10 " "#102 at $p2"
retry_case "a server error on a statuses read, then two more" pass "statuses 2 Bad Gateway (HTTP 502)" 7 "10 30 " "#102 at $p2"
retry_case "a non-JSON 504, then success" pass "compare 1 HTTP 504" 6 "10 " "#102 at $p2"
retry_case "a network error, then success" pass "compare 1 Get \"https://api.github.com\": dial tcp: i/o timeout" 6 "10 " "#102 at $p2"
retry_case "a server error that persists" fail "graphql 99 Server Error (HTTP 500)" 3 "10 30 " "failed after 3 attempts"
retry_case "a persistent error keeps gh's message" fail "graphql 99 Server Error (HTTP 500)" 3 "10 30 " "gh: Server Error (HTTP 500)"
retry_case "a delay override sets the bound" fail "graphql 99 Server Error (HTTP 500)" 4 "1 2 3 " "failed after 4 attempts" "1 2 3"
retry_case "retries past the budget stop" fail "graphql 99 Server Error (HTTP 500)" 2 "10 " "failed after 2 attempts" "10 200"
retry_case "a missing branch is not retried" fail "compare 99 Not Found (HTTP 404)" 2 "" "Not Found (HTTP 404)"
retry_case "a 408 naming a timeout is not retried" fail "graphql 99 Request Timeout (HTTP 408)" 1 "" "HTTP 408"
retry_case "a rate limit is not retried" fail "graphql 99 API rate limit exceeded (HTTP 403)" 1 "" "HTTP 403"
retry_case "a GraphQL error naming a timeout is not retried" fail "graphql 99 This may be the result of a timeout" 1 "" "timeout"

exit "$fail"
