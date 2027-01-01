#!/usr/bin/env bash
# Checks the `changes` job's classifier in `ci.yaml`. The script runs the classifier's step as the workflow runs it,
# with `git` stubbed, against the repository's table, `.github/ci-areas.toml`, and its crates.
#
# The classifier decides which jobs a change runs. A wrong answer either skips a job that the change needs or runs a
# long job for nothing. The script checks these things, in this order:
#   1. The areas that each event and path sets. The paths range from test-only modules, scenario scripts, contracts,
#      the engine's parts and the node's module families to the shared foundations and the workflow itself. The
#      events include a failed diff and the events that run every job.
#   2. The crates that the `clippy` and `test-rest` jobs build.
#   3. The lanes that a `Cargo.lock` change runs.
#   4. The range that each event diffs.
#   5. That every page the prose check lists runs the prose check.
#   6. The wiring of every job: its cancel companion, its place in the needs of ci-passed, its area entry, and an `if`
#      on an area that the classifier sets.
#   7. How CI treats a draft pull request. The script runs the step that reads whether a pull request is a draft, with
#      `gh` stubbed. It compares each job's whole `if` with the one that its kind needs. It also runs the step of
#      ci-passed on the jobs of a draft run, a ready run, a merge group and a push.
#   8. engine-core's test groups. The `test-core` matrix must run each group that `scripts/test-core.sh` lists. That
#      script rejects a test binary that is in no group or in two groups.
#
# The script prints one line for each case, and exits 1 when any case fails. It needs yq, jq, Python 3.11 or later,
# cargo and git. It does not run the jobs that the classifier selects.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
script="$(yq '.jobs.changes.steps[] | select(.id == "classify") | .run' "$root/.github/workflows/ci.yaml")"
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/bin"
# The stub `git` that the classifier's step runs. Its `diff` records the range that it was asked for in $RANGE_FILE and
# prints $FILES as the diff. It fails when $DIFF_FAILS is set, as a missing base would. Its `merge-base` prints `fork`.
# Its `show` prints $BASE_LOCK as the lockfile at `fork`, and fails when $BASE_LOCK is unset. It prints $HEAD_LOCK as
# the lockfile at any other commit. For the comment-only checker, `show` prints any other file at a commit from
# `$SHOW_DIR/<commit>:<path>`, when that fixture file exists.
cat > "$tmp/bin/git" <<'EOF'
#!/usr/bin/env bash
case "$1" in
  diff)
    echo "${*: -1}" > "$RANGE_FILE"
    [[ -z "${DIFF_FAILS:-}" ]] || exit 128
    printf '%s\n' "$FILES" ;;
  merge-base) echo fork ;;
  show)
    case "$2" in
      fork:Cargo.lock) [[ -n "${BASE_LOCK:-}" ]] || exit 128; cat "$BASE_LOCK" ;;
      *:Cargo.lock) cat "$HEAD_LOCK" ;;
      *) [[ -n "${SHOW_DIR:-}" && -f "$SHOW_DIR/$2" ]] || exit 128; cat "$SHOW_DIR/$2" ;;
    esac ;;
  *) exit 128 ;;
esac
EOF
chmod +x "$tmp/bin/git"

feeds="toxicity loss_trigger rwa_feeds cme_feeds share_feeds venue_load node_load soak"
anvil="vault_deposits sub_accounts daily_rotation short_turns"
prebuilt="metrics_alerts alert_outbox browser_origin dashboard_data proxy_protocol batch_orders ct_watch \
  snapshot_restart signed_api production_secrets log_heads watch"
node="$prebuilt $anvil $feeds scenario_tests attestation_verifier recovery_scale trace_horizon acme engine_build guest"
api="signed_api browser_origin proxy_protocol batch_orders dashboard_data acme scenario_tests node_load soak sub_accounts engine_build"
# The areas that a Rust change runs. These variables name the areas for four kinds of change:
# - `node_code` is a change to engine-node's code, which no crate depends on.
# - `core_code` is a change to engine-core's code, which engine-node also builds.
# - `core_tests` is a change to engine-core's tests alone.
# - `node_input` is a change to a file outside the crates that engine-node's tests read.
node_code="rust_sources clippy test_rest engine_node"
core_code="rust_sources clippy test_rest engine_core engine_node"
core_tests="rust_sources clippy engine_core"
node_input="clippy test_rest engine_node"
# The variable `lanes` lists every lane, and the variable `every` lists every area.
lanes="clippy test_rest engine_core engine_node"
every="contracts image agent_scripts merge_approval ci_changes snp_host prose docs_site release rust_sources \
  reference_logs_frozen cargo_deny $node wasm_verifier stark_verifier papers $lanes"

failed=0
export RANGE_FILE="$tmp/range"
# run <event> <file>...: Runs the classifier's step in the runner's shell, in the repository. A pull request's base and
# head commits are `base` and `head`, and the commit of a merge group or a push is `group`. The step's outputs are
# left in $tmp/output.
run() {
  local event=$1; shift
  : > "$tmp/output"; : > "$RANGE_FILE"
  (cd "$root" && FILES="$(printf '%s\n' "$@")" PATH="$tmp/bin:$PATH" EVENT=$event BASE=base HEAD=head SHA=group \
    RUNNER_TEMP="$tmp" GITHUB_OUTPUT="$tmp/output" bash --noprofile --norc -eo pipefail -c "$script" > /dev/null)
}
# case_ <event> <expected areas> <file>...: Checks that the files together set exactly the expected areas.
case_() {
  local event=$1 expected=$2 got want; shift 2
  run "$event" "$@"
  got=$(sed -n 's/=true$//p' "$tmp/output" | sort | xargs)
  want=$(tr -s ' ' '\n' <<<"$expected" | sort -u | xargs)
  if [[ "$got" == "$want" ]]; then
    echo "ok   $event $*"
  else
    echo "FAIL $event $*"; echo "     want: $want"; echo "     got:  $got"; failed=1
  fi
}
# each <event> <expected areas> <file>...: Runs case_ for each file on its own, so that no file's areas stand in for
# another file's areas.
each() {
  local event=$1 expected=$2 file; shift 2
  for file in "$@"; do case_ "$event" "$expected" "$file"; done
}
# packages <event> <clippy's crates> <test-rest's crates> <file>...: Checks the crates that the two jobs build.
packages() {
  local event=$1 want="clippy_packages=$2 test_rest_packages=$3" got; shift 3
  run "$event" "$@"
  got=$(grep -E '^(clippy|test_rest)_packages=' "$tmp/output" | xargs)
  if [[ "$got" == "$want" ]]; then
    echo "ok   $event $* builds its crates"
  else
    echo "FAIL $event $* builds its crates"; echo "     want: $want"; echo "     got:  $got"; failed=1
  fi
}

# workflow_case <name> <got> <want>: Checks that a value of the workflow equals the value that the test expects.
workflow_case() {
  local name=$1 got=$2 want=$3
  if [[ "$got" == "$want" ]]; then echo "ok   $name"; else echo "FAIL $name"; echo "     want: $want"; echo "     got:  $got"; failed=1; fi
}

each pull_request "" research/launch-caps/run.py research/zkvm-replay/results/cycles.csv
# Every Markdown page runs the prose check, which lists any page that carries its marker.
each pull_request "prose" agents/AGENTS.md research/zkvm-replay/results/report.md
each pull_request "prose" README.md docs/trading-rules.md docs/a-new-page.md SECURITY.md
each pull_request "prose" research/zkvm-replay/README.md image/README.md crates/core/README.md crates/wire/README.md \
  crates/node/README.md crates/verify/README.md crates/verify-wasm/README.md crates/a-new-crate/README.md
each pull_request "prose" ops/runbooks/alerts.md ops/runbooks/README.md
# A change to the protocol papers' sources, lock or build script runs the build of the papers. A change to their
# README runs only the prose check.
each pull_request "papers" papers/whitepaper/whitepaper.tex papers/shared/references.bib papers/bundle.lock \
  scripts/build-papers.sh scripts/check-papers-bundle.sh scripts/build-papers-test.sh
case_ pull_request "prose" papers/README.md
case_ pull_request "prose $node_input" ops/runbooks/deploy-and-rollback.md
case_ pull_request "$every" crates/node/tests/fixtures/README.md
case_ pull_request "contracts prose" contracts/README.md
case_ pull_request "prose" scripts/check-prose-test.sh
# The documentation site's pages run its build and the prose check. Its generator and lockfile run its build only.
case_ pull_request "docs_site prose" site/src/content/docs/introduction/faq.md
each pull_request "docs_site" site/package-lock.json site/scripts/generate.mjs
case_ pull_request "prose ci_changes docs_site" scripts/check-prose.py
# A file that the comment-only checker proves changes only comments runs its kind's short areas. A Rust file runs the
# formatting check, the line-cap check, clippy on its crate and the prose check. A Solidity file runs the contracts'
# tests. A change to one character of code runs the file's usual jobs.
export SHOW_DIR="$tmp/show"
delay=crates/node/src/feeds/venue/delay.rs minter=contracts/src/MonkeyMinter.sol
mkdir -p "$SHOW_DIR/fork:${delay%/*}" "$SHOW_DIR/head:${delay%/*}" "$SHOW_DIR/fork:${minter%/*}" "$SHOW_DIR/head:${minter%/*}"
cp "$root/$delay" "$SHOW_DIR/fork:$delay"
cp "$root/$minter" "$SHOW_DIR/fork:$minter"
sed 's|^//! How far behind|//! The way to measure how far behind|' "$root/$delay" > "$SHOW_DIR/head:$delay"
sed 's|^/// @title MonkeyMinter|/// @title The MonkeyMinter|' "$root/$minter" > "$SHOW_DIR/head:$minter"
# Each edit must change its fixture, or the case would compare a file with itself.
for edited in "$delay" "$minter"; do
  if cmp -s "$SHOW_DIR/fork:$edited" "$SHOW_DIR/head:$edited"; then
    echo "FAIL the fixture's comment edit leaves $edited unchanged"; failed=1
  fi
done
case_ pull_request "rust_sources prose clippy" "$delay"
packages pull_request "engine-node" "" "$delay"
case_ pull_request "contracts" "$minter"
sed 's|max_delay|max_delay_ms|' "$root/$delay" > "$SHOW_DIR/head:$delay"
packages pull_request "engine-node" "engine-node" "$delay"
unset SHOW_DIR
case_ pull_request "$node_code $feeds scenario_tests recovery_scale" crates/node/src/feeds/tests/toxicity.rs
for hybrid_tls in crates/node/src/standby/tls/archive_tests.rs crates/node/src/tls/provider/tests.rs \
  crates/node/src/tls/tests/key_exchange.rs crates/node/src/feeds/venue/transport/tests.rs; do
  case_ pull_request "$node_code scenario_tests" "$hybrid_tls"
done
# A test module in engine-core's source builds into nothing that engine-node runs. It still runs engine-node's tests,
# because the path alone does not show that the file is a test module. Engine-core's integration tests do not run
# them.
case_ pull_request "$core_code" crates/core/src/volume_tier/tests.rs
each pull_request "$core_tests" crates/core/tests/toxicity.rs crates/core/examples/verify_proof.rs
packages pull_request "engine-core" "" crates/core/tests/toxicity.rs
case_ pull_request "$node_code" crates/node/src/stats/tests/closeout_cost.rs
# A test-only helper that an ignored scenario test reaches runs that scenario.
case_ pull_request "$node_code scenario_tests" crates/node/src/sequencer/resting_bench.rs
case_ pull_request "$node_code daily_rotation scenario_tests vault_deposits attestation_verifier recovery_scale" \
  crates/node/src/api/serve_tests.rs
case_ pull_request "$node_code scenario_tests node_load soak recovery_scale" crates/node/src/node/recovery/history_tests.rs
# A test file that a scenario script or a CI step runs by name runs that job.
each pull_request "$node_code scenario_tests" crates/node/src/storage/tests/scenario.rs \
  crates/node/src/daily_snapshots/upload/tests.rs
case_ pull_request "$core_code scenario_tests" crates/core/src/levels/tests.rs
case_ pull_request "$node_code scenario_tests watch engine_build" crates/node/src/watch/tests/late.rs
case_ pull_request "$node_code vault_deposits" crates/node/src/sequencer/tests/operator/size_caps.rs
case_ pull_request "$node_code short_turns" crates/node/src/liveness/chain/tests.rs
case_ pull_request "$node_code trace_horizon" crates/node/src/sequencer/tests/trace_horizon.rs
case_ pull_request "$core_code scenario_tests recovery_scale image guest trace_horizon" crates/core/src/machine/horizon/mod.rs
case_ pull_request "$node_code scenario_tests recovery_scale soak" crates/node/src/sequencer/recovery_scale/daily.rs
# The node's shared code runs every scenario and the image.
for foundation in crates/node/src/sequencer/pipeline.rs crates/node/src/config/mod.rs crates/node/src/node/mod.rs \
  crates/node/src/tee/keys.rs crates/node/src/trusted_time/mod.rs crates/node/src/log/mod.rs \
  crates/node/src/sequencer/quotes.rs; do
  case_ pull_request "$node_code image $node wasm_verifier" "$foundation"
done
packages pull_request "engine-node" "engine-node" crates/node/src/sequencer/pipeline.rs
# The same holds for engine-wire, which every crate except engine-core builds.
case_ pull_request "$node_code image $node wasm_verifier" crates/wire/src/lib.rs
packages pull_request "engine-node engine-verify engine-verify-wasm engine-wire" \
  "engine-node engine-verify engine-verify-wasm engine-wire" crates/wire/src/lib.rs
# A change to the engine runs the scenarios on deterministic time, the recovery scenario and the image. A part of the
# engine that a scenario drives end to end runs that scenario too.
each pull_request "$core_code scenario_tests recovery_scale image guest" crates/core/src/engine/mod.rs crates/core/src/pricing.rs
packages pull_request "engine-core engine-node" "engine-node" crates/core/src/engine/mod.rs
each pull_request "$core_code scenario_tests recovery_scale image guest vault_deposits sub_accounts" crates/core/src/staking.rs \
  crates/core/src/emissions.rs crates/core/src/merkle/exit.rs crates/core/src/withdrawal.rs \
  crates/core/src/custody_indexes/naming.rs
case_ pull_request "$core_code scenario_tests recovery_scale image guest sub_accounts" crates/core/src/sub_accounts.rs
case_ pull_request "$core_code scenario_tests recovery_scale image guest vault_deposits daily_rotation" crates/core/src/election.rs
case_ pull_request "$core_code scenario_tests recovery_scale image guest daily_rotation short_turns" \
  crates/core/src/governance/rotation.rs
each pull_request "$core_code scenario_tests recovery_scale image guest daily_rotation" crates/core/src/governance/mod.rs \
  crates/core/src/carry/mod.rs
case_ pull_request "$core_code scenario_tests recovery_scale image guest daily_rotation short_turns" crates/core/src/turns/length.rs
case_ pull_request "$core_code scenario_tests recovery_scale image guest toxicity" crates/core/src/toxicity/mod.rs
case_ pull_request "$core_code scenario_tests recovery_scale image guest loss_trigger" crates/core/src/house_loss/mod.rs
each pull_request "$core_code scenario_tests recovery_scale image guest vault_deposits" crates/core/src/inputs.rs \
  crates/core/src/execution/quote.rs
each pull_request "$core_code scenario_tests recovery_scale image guest batch_orders engine_build" crates/core/src/execution/batch.rs \
  crates/core/src/execution/cancel.rs
case_ pull_request "$core_code scenario_tests recovery_scale image guest $feeds" crates/core/src/price.rs
each pull_request "$core_code scenario_tests recovery_scale image guest rwa_feeds share_feeds cme_feeds" crates/core/src/session/mod.rs \
  crates/core/src/futures.rs
case_ pull_request "$core_code scenario_tests recovery_scale image guest" crates/core/src/session_keys.rs
# The manifests and the lockfile determine the crate graph on which this test's answers rest, so they run this test
# too.
case_ pull_request "$core_code scenario_tests recovery_scale image guest short_turns trace_horizon cargo_deny ci_changes" \
  crates/core/Cargo.toml
case_ pull_request "$node_code image $node wasm_verifier cargo_deny ci_changes" crates/node/Cargo.toml
# The workspace's manifest runs every lane, and it runs `fmt`, which formats to the manifest's edition.
case_ pull_request "$lanes rust_sources image $node wasm_verifier cargo_deny ci_changes" Cargo.toml
each pull_request "rust_sources" rustfmt.toml scripts/check-file-loc.sh scripts/check-file-loc-test.sh
case_ pull_request "cargo_deny" deny.toml
# The guest's workspaces run the cargo-deny job, which checks them beside the guest's builds.
each pull_request "guest cargo_deny" guest/deny.toml guest/program/Cargo.lock guest/host/Cargo.toml
case_ pull_request "guest rust_sources" guest/host/src/main.rs
# The example that writes the inputs that the guest job runs.
case_ pull_request "$core_tests guest" crates/core/examples/guest_inputs.rs
case_ pull_request "reference_logs_frozen" scripts/check-reference-logs.sh
case_ pull_request "$core_tests reference_logs_frozen engine_node test_rest guest" crates/core/tests/reference/v999.jsonl
case_ pull_request "$node_code reference_logs_frozen" crates/node/tests/reference/v999.jsonl
case_ pull_request "rust_sources clippy test_rest engine_node wasm_verifier" crates/wire/tests/vectors.json
packages pull_request "engine-node engine-verify-wasm engine-wire" "engine-node engine-verify-wasm engine-wire" \
  crates/wire/tests/vectors.json
case_ pull_request "$node_code ct_watch scenario_tests engine_build" crates/node/src/ct_watch/mod.rs
# The log watcher runs the proof scenario of the daily rotation job, which drives the watcher's proofs.
each pull_request "$node_code watch scenario_tests daily_rotation engine_build" crates/node/src/watch/mod.rs \
  crates/node/src/watch/prove/mod.rs crates/node/src/watch/prove/send.rs
each pull_request "$node_code scenario_tests soak" crates/node/src/archive/uploader.rs crates/node/src/archive/scenario.rs \
  crates/node/src/archive/uploader/tests.rs crates/node/src/archive/read/scenario.rs \
  crates/node/src/archive/read/segments/tests.rs crates/node/src/archive/uploader/tails.rs \
  crates/node/src/archive/read/tail.rs crates/node/src/archive/read/tail/scenario.rs crates/node/src/archive/window/mod.rs \
  crates/node/src/archive/window/scenario.rs crates/node/src/archive/window/tests/restore.rs
case_ pull_request "$node_code scenario_tests recovery_scale" crates/node/src/sequencer/recovery_scale/snapshot_archive.rs
each pull_request "scenario_tests" scripts/dev-log-archive.sh scripts/dev-archive-read.sh scripts/dev-snapshot-archive.sh \
  scripts/dev-log-tail.sh scripts/dev-log-window.sh
for feed in crates/node/src/feeds/coinbase.rs crates/node/src/feeds/mod.rs crates/node/src/node/price_feeds.rs; do
  case_ pull_request "$node_code $feeds scenario_tests metrics_alerts production_secrets engine_build" "$feed"
done
case_ pull_request "$node_code $anvil log_heads watch scenario_tests recovery_scale node_load soak engine_build" \
  crates/node/src/handover/stand_in.rs
for rotation in crates/node/src/handover/tail.rs crates/node/src/node/member/turn.rs crates/node/src/seed_relay/mod.rs \
  crates/node/src/sequencer/turns.rs crates/node/src/custody/registry.rs crates/node/src/api/awards.rs; do
  case_ pull_request "$node_code $anvil log_heads watch scenario_tests recovery_scale engine_build" "$rotation"
done
for reader in crates/node/src/archive/read/segments.rs crates/node/src/archive/read/source.rs \
  crates/node/src/archive/window/restore.rs crates/node/src/archive/window/bounds.rs; do
  case_ pull_request "$node_code $anvil log_heads watch scenario_tests recovery_scale soak engine_build" "$reader"
done
case_ pull_request \
  "$node_code vault_deposits sub_accounts scenario_tests production_secrets log_heads watch snapshot_restart recovery_scale short_turns engine_build" \
  crates/node/src/checkpoints/rpc/schedule.rs
custody="vault_deposits sub_accounts scenario_tests production_secrets log_heads watch snapshot_restart recovery_scale"
each pull_request "$node_code $custody engine_build" crates/node/src/custody/quorum.rs crates/node/src/checkpoints/mod.rs \
  crates/node/src/sequencer/payouts.rs
# Family code that an ignored scenario test calls from its own file runs that scenario too.
each pull_request "$node_code $custody daily_rotation engine_build" crates/node/src/exit/mod.rs crates/node/src/custody/mod.rs
case_ pull_request "$node_code $custody attestation_verifier engine_build" crates/node/src/withdrawals.rs
case_ pull_request "$node_code $custody short_turns daily_rotation engine_build" crates/node/src/checkpoints/store.rs
# The log watcher's reads and transactions through the custody quorum run the watcher's scenarios. Only the watcher
# uses this code.
each pull_request "$node_code watch scenario_tests daily_rotation engine_build" crates/node/src/custody/watch_reader.rs \
  crates/node/src/custody/watch_reader/proofs.rs crates/node/src/custody/rpc/transactions.rs
# A route that a scenario requests, from its scripts or its ignored tests, runs that scenario.
case_ pull_request "$node_code $api daily_rotation loss_trigger production_secrets short_turns snapshot_restart toxicity \
  vault_deposits venue_load watch engine_build" crates/node/src/api/account.rs
case_ pull_request "$node_code $api alert_outbox attestation_verifier daily_rotation log_heads production_secrets \
  short_turns snapshot_restart vault_deposits watch recovery_scale engine_build" crates/node/src/api/mod.rs
each pull_request "$node_code $api daily_rotation production_secrets short_turns snapshot_restart vault_deposits watch \
  recovery_scale engine_build" crates/node/src/api/actions.rs crates/node/src/api/reads.rs
case_ pull_request "$node_code $api production_secrets snapshot_restart vault_deposits watch engine_build" \
  crates/node/src/api/access.rs
case_ pull_request "$node_code $api attestation_verifier daily_rotation snapshot_restart vault_deposits" \
  crates/node/src/api/history.rs
case_ pull_request "$node_code $api snapshot_restart vault_deposits engine_build" crates/node/src/api/stats.rs
case_ pull_request "$node_code $api daily_rotation snapshot_restart vault_deposits engine_build" \
  crates/node/src/api/house_state.rs
each pull_request "$node_code $api daily_rotation short_turns vault_deposits" crates/node/src/api/admin.rs \
  crates/node/src/api/notes.rs crates/node/src/api/operating.rs
case_ pull_request "$node_code $anvil log_heads watch scenario_tests recovery_scale alert_outbox attestation_verifier \
  engine_build" crates/node/src/api/archive.rs
case_ pull_request "$node_code $anvil log_heads watch scenario_tests recovery_scale signed_api engine_build" \
  crates/node/src/api/operator.rs
case_ pull_request "$node_code production_secrets share_feeds engine_build" crates/node/src/node/secrets.rs
each pull_request "$node_code vault_deposits snapshot_restart $api" crates/node/src/access.rs crates/node/src/api/state.rs
case_ pull_request \
  "$node_code vault_deposits dashboard_data proxy_protocol batch_orders production_secrets snapshot_restart watch engine_build" \
  crates/node/examples/access_source.rs
case_ pull_request \
  "$core_tests vault_deposits dashboard_data proxy_protocol batch_orders production_secrets snapshot_restart watch engine_build" \
  crates/core/examples/sign_request.rs
case_ pull_request "$core_tests scenario_tests engine_node test_rest" crates/core/tests/fixtures/binary_params.json
case_ pull_request "$node_code log_heads watch engine_build" crates/node/examples/mock_pq_sign.rs
case_ pull_request "$node_code vault_deposits $api" crates/node/src/limits/mod.rs
case_ pull_request "$node_code $api" crates/node/src/tls/mod.rs
case_ pull_request "$node_code attestation_verifier $api ct_watch snapshot_restart vault_deposits watch engine_build" \
  crates/node/src/api/attestation.rs
case_ pull_request "$node_code $api attestation_verifier daily_rotation recovery_scale short_turns vault_deposits" \
  crates/node/src/api/stream/mod.rs
# The stream's modules run the same jobs as the stream's handler.
each pull_request "$node_code $api attestation_verifier daily_rotation recovery_scale short_turns vault_deposits" \
  crates/node/src/api/stream/backfill.rs crates/node/src/api/stream/start.rs crates/node/src/api/stream/quotes/mod.rs
# The shared test harness runs the short-turns job too. That job's binary runs only under its feature, and it compiles
# the harness.
each pull_request "rust_sources $lanes scenario_tests node_load soak recovery_scale short_turns" \
  crates/core/tests/common/mod.rs crates/core/tests/common/versions.rs crates/core/tests/common/launch_book/build.rs
case_ pull_request "$node_code snapshot_restart recovery_scale soak engine_build" crates/node/src/snapshot/mod.rs
case_ pull_request "$node_code production_secrets engine_build" crates/node/src/secrets/mod.rs
case_ pull_request \
  "$node_code attestation_verifier wasm_verifier signed_api dashboard_data ct_watch vault_deposits engine_build" \
  crates/node/src/verify/mod.rs
case_ pull_request "rust_sources clippy test_rest engine_node image attestation_verifier wasm_verifier signed_api ct_watch \
  engine_build" crates/verify/src/lib.rs
# Built alone, engine-verify keeps the feature that the tests of engine-node and engine-verify-wasm turn on. Its
# example requires that feature, so the example is linted.
case_ pull_request "rust_sources clippy test_rest wasm_verifier" crates/verify/examples/verifier_fixtures.rs
packages pull_request "engine-verify" "engine-verify" crates/verify/examples/verifier_fixtures.rs
run pull_request crates/verify/examples/verifier_fixtures.rs
workflow_case "engine-verify alone builds with the feature other crates turn on in it" \
  "$(grep -E '^(clippy|test_rest)_features=' "$tmp/output" | xargs)" \
  "clippy_features=engine-verify/test-fixtures test_rest_features=engine-verify/test-fixtures"
packages pull_request "engine-node engine-verify engine-verify-wasm" "engine-node engine-verify engine-verify-wasm" \
  crates/verify/src/lib.rs
each pull_request "$node_code scenario_tests dashboard_data metrics_alerts snapshot_restart node_load soak recovery_scale \
  engine_build" crates/node/src/stats/mod.rs crates/node/src/metrics/latency.rs crates/node/src/storage/watch.rs
case_ pull_request "$node_code scenario_tests dashboard_data metrics_alerts snapshot_restart node_load soak recovery_scale \
  venue_load engine_build" crates/node/src/monitor/mod.rs
# A metric that a scenario scrapes runs that scenario, in the files that register and serve the metric.
each pull_request "$node_code scenario_tests dashboard_data metrics_alerts snapshot_restart node_load soak recovery_scale \
  venue_load vault_deposits acme alert_outbox ct_watch production_secrets engine_build" crates/node/src/metrics/mod.rs \
  crates/node/src/metrics/listener.rs
case_ pull_request "$node_code metrics_alerts alert_outbox ct_watch production_secrets engine_build" crates/node/src/alerts/mod.rs
case_ pull_request \
  "$node_code scenario_tests dashboard_data production_secrets vault_deposits ct_watch signed_api short_turns engine_build" \
  crates/node/src/admin/mod.rs
case_ pull_request "$node_code $anvil $feeds scenario_tests attestation_verifier recovery_scale trace_horizon guest" \
  crates/node/src/test_support/mod.rs
each pull_request "$node_code $anvil" crates/node/src/custody/tests/election_scenario.rs crates/node/src/log_check/tests.rs
each pull_request "$node_code scenario_tests" crates/node/src/stats/launch_bench.rs \
  crates/node/src/sequencer/wait_bench/mass.rs crates/node/src/stats/bench.rs
# The harness of the guest scenario runs that scenario. The guest job's dev node trades through the harness.
case_ pull_request "$node_code scenario_tests guest" crates/node/src/api/access_tests/spreads.rs
each pull_request "$core_tests scenario_tests" crates/core/tests/hot_path_benchmark.rs \
  crates/core/tests/launch_book_benchmark.rs crates/core/tests/launch_book_benchmark/cases.rs \
  crates/core/tests/binaries_benchmark.rs crates/core/tests/mass_events_benchmark.rs \
  crates/core/tests/mass_events_benchmark/closeouts.rs
case_ pull_request "scenario_tests" scripts/dev-marks-backfill.sh
case_ pull_request "scenario_tests" scripts/dev-activation-steps.sh
each pull_request "$node_code scenario_tests" crates/node/src/flow_report/mod.rs crates/node/src/flow_report/tests.rs \
  crates/node/src/api/access_tests/flow_report.rs
case_ pull_request "scenario_tests" scripts/dev-flow-report.sh
case_ pull_request "trace_horizon" scripts/dev-trace-horizon.sh
# A file outside the crates that the tests of both engine-core and engine-node read runs both lanes.
for launch_input in config/production-genesis.toml research/cap-calibration/data/derived/market_mix.csv; do
  # The documentation site generates its launch values page from the production genesis.
  site=""; [[ $launch_input != config/production-genesis.toml ]] || site=docs_site
  case_ pull_request "$lanes scenario_tests node_load soak recovery_scale $site" "$launch_input"
  packages pull_request "engine-core engine-node" "engine-node" "$launch_input"
done
each pull_request "$node_code node_load soak recovery_scale scenario_tests" crates/node/src/load_scenario/mod.rs \
  crates/node/src/load_scenario/generator/traders/mod.rs
case_ pull_request "$node_code scenario_tests node_load soak recovery_scale" crates/node/src/sequencer/seeded.rs
each pull_request "$node_code recovery_scale soak scenario_tests node_load" crates/node/src/sequencer/recovery_scale/mod.rs \
  crates/node/src/sequencer/recovery_scale/flow.rs
case_ pull_request "$node_input node_load soak vault_deposits venue_load recovery_scale scenario_tests" \
  ops/runbooks/production-node.toml
case_ pull_request "$lanes vault_deposits scenario_tests node_load soak recovery_scale" ops/runbooks/production-deployment.toml
each pull_request "$node_input" config/ct-watch.toml ops/grafana/engine-node.json ops/prometheus/engine-node-rules.yml
case_ pull_request "$node_code attestation_verifier" crates/node/src/verify/tests/mod.rs
case_ pull_request "$core_tests short_turns" crates/core/tests/short_turns.rs
# A test binary with an ignored test that a scenario script runs runs that scenario. The files that the binary takes
# through `#[path]` run it too.
each pull_request "$core_tests scenario_tests" crates/core/tests/micro_steps.rs crates/core/tests/micro_steps/mass.rs \
  crates/core/tests/withdrawals/setup.rs
# The activation steps have three cases. The node test that its scenario runs by name runs that scenario. The test
# binary of engine-core with the same name runs only its own lane, because a `test-core` group runs it. The
# benchmark of the migrations runs the scenarios on deterministic time.
case_ pull_request "$node_code scenario_tests" crates/node/src/api/access_tests/micro_steps/activation_steps.rs
case_ pull_request "$core_tests" crates/core/tests/activation_steps.rs
case_ pull_request "$core_tests scenario_tests" crates/core/tests/mass_events_benchmark/migrations.rs
case_ pull_request "rust_sources clippy test_rest wasm_verifier" crates/verify-wasm/src/lib.rs
packages pull_request "engine-verify-wasm" "engine-verify-wasm" crates/verify-wasm/src/lib.rs
case_ pull_request "contracts $anvil production_secrets log_heads watch engine_build" contracts/src/Vault.sol
case_ pull_request "contracts $anvil production_secrets log_heads watch engine_build $node_input" \
  contracts/src/pq/f1600/f1600_170.hex
each pull_request "contracts" contracts/test/Vault.t.sol contracts/test/fixtures/seed-relay/mainnet.json
case_ pull_request "contracts $node_input" contracts/test/fixtures/withdrawal.json
case_ pull_request "$core_tests contracts engine_node test_rest" crates/core/tests/fixtures/input_records.json
case_ pull_request "contracts log_heads watch engine_build $node_input" contracts/test/fixtures/hybrid.json
case_ pull_request "contracts $node_input" contracts/test/fixtures/log-heads-hybrid.json
case_ pull_request "contracts $node_input" contracts/test/fixtures/standby-vouch-hybrid.json
case_ pull_request "contracts clippy test_rest" contracts/test/fixtures/ml-dsa-65/keys.json
packages pull_request "engine-wire" "engine-wire" contracts/test/fixtures/ml-dsa-65/keys.json
case_ pull_request "vault_deposits production_secrets log_heads watch engine_build" scripts/dev-pq-stack.sh
case_ pull_request "vault_deposits dashboard_data proxy_protocol batch_orders production_secrets snapshot_restart watch engine_build" scripts/dev-access-fixture.sh
case_ pull_request "$core_tests contracts engine_node test_rest" crates/core/tests/fixtures/sub_accounts.json
case_ pull_request "contracts release $node_input" contracts/test/fixtures/sub_account_code.json
case_ pull_request "image $node $node_input" config/dev.toml
case_ pull_request "toxicity" scripts/dev-toxicity.sh
case_ pull_request "sub_accounts" scripts/dev-sub-accounts.sh
case_ pull_request "vault_deposits" scripts/dev-bond-escrow.sh
case_ pull_request "daily_rotation" scripts/dev-availability.sh
for availability in crates/node/src/availability/mod.rs crates/node/src/watch/availability/challenge.rs \
  crates/node/src/custody/watch_reader/availability.rs crates/node/src/custody/rpc/availability.rs; do
  case_ pull_request "$node_code daily_rotation watch scenario_tests engine_build" "$availability"
done
case_ pull_request "daily_rotation" scripts/dev-price-vote.sh
case_ pull_request "daily_rotation" scripts/dev-bond-appeal.sh
for vote in crates/node/src/vote/mod.rs crates/node/src/vote/voter/mod.rs crates/node/src/price_challenges.rs \
  crates/node/src/custody/watch_reader/vote.rs; do
  case_ pull_request "$node_code daily_rotation watch scenario_tests engine_build" "$vote"
done
case_ pull_request "$node_code sub_accounts" crates/node/src/api/access_tests/sub_accounts/standing.rs
case_ pull_request "signed_api engine_build" scripts/dev-status-notice.sh
case_ pull_request "venue_load" scripts/dev-venue-load.sh
case_ pull_request "node_load" scripts/dev-load.sh
case_ pull_request "soak" scripts/dev-soak.sh
case_ pull_request "recovery_scale" scripts/dev-recovery-scale.sh
case_ pull_request "share_feeds" scripts/dev-share-feeds.sh
case_ pull_request "scenario_tests" scripts/dev-holding-fee.sh
case_ pull_request "scenario_tests" scripts/dev-hybrid-tls.sh
case_ pull_request "scenario_tests watch engine_build" scripts/dev-watch-late.sh
case_ pull_request "$node_code" crates/node/src/watch/tests/check.rs
case_ pull_request "$node_input watch daily_rotation vault_deposits engine_build" config/watch.toml
case_ pull_request "daily_rotation" scripts/dev-watch-proves.sh
case_ pull_request "daily_rotation" scripts/dev-input-proofs.sh
case_ pull_request "watch engine_build" scripts/dev-watch.sh
case_ pull_request "watch engine_build" scripts/dev-watch-load.sh
case_ pull_request "watch engine_build" scripts/dev-watch-load-test.sh
case_ pull_request "ct_watch engine_build" scripts/dev-ct-log.py
case_ pull_request "contracts $anvil production_secrets log_heads watch engine_build" contracts/test/mocks/MockUSDC.sol
# The SP1 proof verifier runs its own job. Its contracts, fixtures and tests also run the contracts' job. The guest's
# job builds the host tool over the verifier's library. The daily rotation job feeds the fixture proof to the deployed
# verifier, and the node's tests read the fixture proof.
case_ pull_request "stark_verifier guest rust_sources" contracts/sp1-vectors/src/main.rs
each pull_request "stark_verifier guest cargo_deny" contracts/sp1-vectors/Cargo.lock contracts/sp1-vectors/deny.toml
case_ pull_request "stark_verifier guest prose" contracts/sp1-vectors/README.md
each pull_request "contracts stark_verifier daily_rotation guest" contracts/src/sp1/Basefold.sol \
  contracts/src/IStepVerifier.sol contracts/test/mocks/FirstVerifiedDecides.sol
case_ pull_request "contracts stark_verifier daily_rotation guest clippy engine_node test_rest" \
  contracts/test/fixtures/sp1/proof/meta.json
case_ pull_request "contracts" contracts/test/sp1/Sp1Verifier.t.sol
case_ pull_request "contracts $anvil production_secrets log_heads watch engine_build stark_verifier" contracts/foundry.toml
case_ pull_request "stark_verifier" scripts/dev-stark-verifier.sh
case_ pull_request "$node wasm_verifier" scripts/dev-unlisted.sh
case_ pull_request "image acme release guest papers" image/retry
case_ pull_request "image guest" image/Dockerfile
case_ pull_request "image guest $node_input" scripts/pinned-rust.sh
case_ pull_request "ci_changes" scripts/ci-changes-test.sh
case_ pull_request "ci_changes clippy engine_core" scripts/test-core.sh
for snp in scripts/snp-host-check.sh scripts/snp-host-check-test.sh scripts/snp-launch.sh scripts/snp-launch-test.sh; do
  case_ pull_request "snp_host" "$snp"
done
case_ pull_request "$node_input" scripts/snp-node-config.py
each pull_request "release" .github/workflows/release.yaml .github/workflows/release-build.yaml
each pull_request "release" scripts/release-gate.sh scripts/release-test.sh
case_ pull_request "release $node_input" scripts/release-files.py
# The watcher image contains the release configurations, which its check in the image job reads.
each pull_request "image $node_input" config/release/production.toml config/release/staging.toml
case_ pull_request "$every" .github/actions/build-image/action.yaml
case_ pull_request "$every" .github/actions/build-watcher-image/action.yaml
each pull_request "image" scripts/build-watcher-image.sh scripts/check-watcher-image.sh
case_ pull_request "image guest" scripts/oci-image.sh
case_ pull_request "$every" .github/actions/docker-mirror/action.yaml
case_ pull_request "$every" .github/actions/node-test-swap/action.yaml
each pull_request "" scripts/snp-local-chain.sh scripts/snp-bench-guest.sh
# The classifier, its table and its unit tests run every job, in the same way as a change to the workflow does.
for classifier in .github/workflows/ci.yaml .github/ci-areas.toml scripts/ci-areas.py scripts/ci-areas-test.py; do
  case_ pull_request "$every" "$classifier"
done
case_ pull_request "$every" a-path-no-arm-names
DIFF_FAILS=1 case_ pull_request "$every" README.md
# A merge group runs what its diff against main needs, in the same way as a pull request. A group that changes only
# documentation runs only the prose check. A group that changes only engine-node runs no engine-core job. A lockfile
# change runs the lanes of the crates that its packages reach. A workflow change runs every job.
case_ merge_group "prose" README.md docs/api.md ops/runbooks/alerts.md research/zkvm-replay/README.md
case_ merge_group "snp_host" scripts/snp-launch.sh
case_ merge_group "$node_code $feeds scenario_tests recovery_scale" crates/node/src/feeds/tests/toxicity.rs
case_ merge_group "$node_code scenario_tests" crates/node/src/standby/tls/archive_tests.rs
packages merge_group "engine-node" "engine-node" crates/node/src/feeds/tests/toxicity.rs
case_ merge_group "$every" README.md .github/workflows/ci.yaml
case_ push "$every" README.md
case_ schedule "$every" README.md
case_ workflow_dispatch "$every" README.md
# The lockfiles are main's lockfile, and main's lockfile with the entry of one package changed. The changed packages are
# `rsa`, which only engine-verify depends on, and `axum`, which only engine-node depends on.
mkdir "$tmp/locks"
export BASE_LOCK="$tmp/locks/base" HEAD_LOCK="$tmp/locks/head"
cp "$root/Cargo.lock" "$BASE_LOCK"
changed_lock() {
  python3 -I - "$BASE_LOCK" "$HEAD_LOCK" "$1" <<'EOF'
import re, sys
base, head, name = sys.argv[1:]
text = open(base).read()
entry = re.compile(r'(\[\[package\]\]\nname = "' + re.escape(name) + r'"\nversion = "[^"]*"\nsource = "[^"]*"\nchecksum = ")([0-9a-f]+)"')
assert len(entry.findall(text)) == 1, name
open(head, "w").write(entry.sub(lambda m: m.group(1) + "0" * len(m.group(2)) + '"', text))
EOF
}
changed_lock rsa
for event in pull_request merge_group; do
  case_ "$event" "cargo_deny ci_changes clippy test_rest engine_node image attestation_verifier wasm_verifier signed_api \
    ct_watch engine_build" Cargo.lock
  packages "$event" "engine-node engine-verify engine-verify-wasm" "engine-node engine-verify engine-verify-wasm" Cargo.lock
done
changed_lock axum
case_ merge_group "cargo_deny ci_changes clippy test_rest engine_node image $node wasm_verifier" Cargo.lock
packages merge_group "engine-node" "engine-node" Cargo.lock
cp "$BASE_LOCK" "$HEAD_LOCK"
case_ pull_request "cargo_deny image ci_changes" Cargo.lock
# When the base has no lockfile, every package counts as changed.
cp "$BASE_LOCK" "$HEAD_LOCK"
BASE_LOCK='' case_ pull_request "cargo_deny ci_changes $lanes image $node wasm_verifier" Cargo.lock
# A classifier that fails fails the step. Here it fails on a lockfile with a dependency that names no package. Every job
# after the step is skipped, and ci-passed fails at the classifier.
printf '[[package]]\nname = "engine-core"\nversion = "0.1.0"\ndependencies = ["missing"]\n' > "$HEAD_LOCK"
if (cd "$root" && FILES=Cargo.lock PATH="$tmp/bin:$PATH" EVENT=pull_request BASE=base HEAD=head SHA=group \
  RUNNER_TEMP="$tmp" GITHUB_OUTPUT="$tmp/output" bash --noprofile --norc -eo pipefail -c "$script" > /dev/null 2>&1); then
  echo "FAIL a classifier that fails passes the step"; failed=1
else
  echo "ok   a classifier that fails fails the step"
fi
unset BASE_LOCK HEAD_LOCK
# Every page that the prose check lists runs the prose check when a pull request changes the page.
pages=$(python3 -I "$root/scripts/check-prose.py" --list)
[[ -n "$pages" ]] || { echo "FAIL the prose check lists no page"; failed=1; }
while read -r page; do
  run pull_request "$page"
  if grep -qx "prose=true" "$tmp/output"; then echo "ok   $page runs prose"; else echo "FAIL $page does not run prose"; failed=1; fi
done <<< "$pages"
# range <event> <expected range, or nothing for no diff>: Checks the range that the event diffs.
range() {
  run "$1" a-path-no-arm-names
  if [[ "$(cat "$RANGE_FILE")" == "$2" ]]; then
    echo "ok   $1 diffs '$2'"
  else
    echo "FAIL $1 diffs '$(cat "$RANGE_FILE")', not '$2'"; failed=1
  fi
}
range pull_request base...head
range merge_group origin/main...group
range push ""
# Every job needs the following wiring:
# - a `cancel-` companion job that watches it;
# - a place in the needs of ci-passed;
# - an entry in ci-passed's script that maps the job to an area;
# - an `if` on an area that the `changes` job outputs, which are the areas that the classifier prints.
# The classify step must also run under `bash`, which the runner starts with `pipefail`, as `run` does.
wf="$root/.github/workflows/ci.yaml"
for build in short-turns short-horizon; do
  workflow_case "clippy lints the $build build whenever it lints engine-core or engine-node" \
    "$(yq ".jobs.clippy.steps[] | select(.name == \"Clippy the $build build\") | .if" "$wf")" \
    "contains(format(' {0} ', needs.changes.outputs.clippy_packages), ' engine-core ') || contains(format(' {0} ', needs.changes.outputs.clippy_packages), ' engine-node ')"
done
workflow_case "the classify step runs under bash" "$(yq '.jobs.changes.steps[] | select(.id == "classify") | .shell' "$wf")" \
  "bash"
outputs=$(yq '.jobs.changes.outputs | keys | .[]' "$wf" | grep -vx draft | sort | xargs)
workflow_case "the changes job outputs what the classifier prints" "$outputs" \
  "$(cd "$root" && python3 -I scripts/ci-areas.py all | cut -d= -f1 | sort | xargs)"
passed_script="$(yq '.jobs."ci-passed".steps[0].run' "$wf")"
while read -r job; do
  workflow_case "cancel-$job watches $job" "$(yq ".jobs.\"cancel-$job\".needs" "$wf")" "$job"
  workflow_case "$job is a need of ci-passed" "$(yq ".jobs.\"ci-passed\".needs | contains([\"$job\"])" "$wf")" "true"
  workflow_case "ci-passed maps $job to an area" "$(grep -cE "(^|[ {,])\"?$job\"?: " <<<"$passed_script")" "1"
  area=$(grep -oE "(^|[ {,])\"?$job\"?: \"[a-z_]+\"" <<<"$passed_script" | sed -E 's/.*: "([a-z_]+)"/\1/')
  workflow_case "ci-passed maps $job to an output of changes" "$(grep -cw -- "$area" <<<"${outputs// /$'\n'}")" "1"
  workflow_case "$job runs on its area" "$(yq ".jobs.\"$job\".if" "$wf" | grep -c "needs.changes.outputs.$area == 'true'")" "1"
done < <(yq '.jobs | keys | .[]' "$wf" | grep -v -e '^changes$' -e '^ci-passed$' -e '^main-failure-issue$' -e '^cancel-')
# A draft pull request runs only the fast jobs, so marking it ready must start a run. The `changes` job outputs `draft`
# from a step of its own.
workflow_case "marking a pull request ready starts a run" "$(yq '.on.pull_request.types | join(" ")' "$wf")" \
  "opened synchronize reopened ready_for_review"
# shellcheck disable=SC2016 # the workflow's own expression, not the shell's.
workflow_case "the changes job outputs the draft step's answer" "$(yq '.jobs.changes.outputs.draft' "$wf")" \
  '${{ steps.draft.outputs.draft }}'
# These cases run the draft step as the workflow runs it. The stub `gh` records each request in $GH_LOG. It answers
# the request with the next word of $GH_ANSWER, and fails it when that word is `fail`. Once the words run out, it
# answers with the last word again. It fails every request when $GH_ANSWER is empty. The stub `sleep` returns at once,
# and the stub `timeout` runs its command with no time limit.
mkdir "$tmp/gh"
cat > "$tmp/gh/gh" <<'EOF'
#!/usr/bin/env bash
echo "$*" >> "$GH_LOG"
read -ra answers <<< "${GH_ANSWER:-}"
(( ${#answers[@]} )) || exit 1
request=$(wc -l < "$GH_LOG")
answer=${answers[request <= ${#answers[@]} ? request - 1 : ${#answers[@]} - 1]}
[[ "$answer" != fail ]] || exit 1
echo "$answer"
EOF
printf '#!/usr/bin/env bash\nshift\nexec "$@"\n' > "$tmp/gh/timeout"
printf '#!/usr/bin/env bash\n' > "$tmp/gh/sleep"
chmod +x "$tmp/gh/gh" "$tmp/gh/timeout" "$tmp/gh/sleep"
draft_script="$(yq '.jobs.changes.steps[] | select(.id == "draft") | .run' "$wf")"
# draft_case <name> <event> <gh's answers in order, or nothing for failed requests> <expected draft> <expected requests>
draft_case() {
  local got=""
  : > "$tmp/output"; : > "$tmp/gh.log"
  (GH_ANSWER=$3 GH_LOG="$tmp/gh.log" PATH="$tmp/gh:$PATH" EVENT=$2 NUMBER=7 GH_REPO=owner/repo \
    GITHUB_OUTPUT="$tmp/output" bash --noprofile --norc -eo pipefail -c "$draft_script" > /dev/null 2>&1) \
    || got="the step failed"
  got=${got:-"$(cat "$tmp/output") after $(wc -l < "$tmp/gh.log" | xargs) requests"}
  workflow_case "$1" "$got" "draft=$4 after $5 requests"
}
draft_case "a push to a draft pull request reads it as a draft" pull_request true true 1
workflow_case "the draft step reads the pull request's current state" "$(cat "$tmp/gh.log")" \
  "api repos/owner/repo/pulls/7 --jq .draft"
draft_case "a push to a ready pull request, or marking it ready, reads it as ready" pull_request false false 1
draft_case "a pull request whose state three requests cannot read runs every job" pull_request "" false 3
draft_case "an answer that is neither true nor false runs every job" pull_request null false 1
draft_case "a draft whose first request fails reads it as a draft on the second" pull_request "fail true" true 2
draft_case "a ready pull request whose first request fails reads it as ready on the second" pull_request "fail false" \
  false 2
for event in merge_group push schedule workflow_dispatch; do
  draft_case "a $event run is no draft and reads no pull request" "$event" true false 0
done
# Each job's whole `if` is compared with the one its kind needs. A fast job's `if` is its area's condition alone. A
# compare job's `if` is its area's condition and two conditions that keep it off pull requests and merge groups.
# Every other job is a long job. Its `if` is its area's condition and the draft condition, joined by `&&`. The `if` of
# `release-dry-run` also requires a pull request or a merge group. ci-passed's `$long` lists exactly the long jobs. A
# new fast job goes in the `fast` list.
fast=$(xargs -n1 <<<"fmt file-loc clippy test-core test-rest test-production reference-examples reference-logs
  reference-logs-frozen cargo-deny contracts release-checks review-delta merge-approval ci-changes snp-host prose
  papers docs-site")
long=""
while read -r job; do
  condition=$(yq ".jobs.\"$job\".if" "$wf")
  area=$(grep -oE "(^|[ {,])\"?$job\"?: \"[a-z_]+\"" <<<"$passed_script" | sed -E 's/.*: "([a-z_]+)"/\1/')
  if grep -qxF -- "$job" <<<"$fast"; then
    workflow_case "$job runs on a draft" "$condition" "needs.changes.outputs.$area == 'true'"
  elif [[ "$job" == *-compare ]]; then
    workflow_case "$job runs on no pull request" "$condition" \
      "needs.changes.outputs.$area == 'true' && github.event_name != 'pull_request' && github.event_name != 'merge_group'"
  else
    expected="needs.changes.outputs.$area == 'true' && needs.changes.outputs.draft != 'true'"
    [[ "$job" != release-dry-run ]] \
      || expected+=" && (github.event_name == 'pull_request' || github.event_name == 'merge_group')"
    workflow_case "$job skips on a draft" "$condition" "$expected"
    long="$long $job"
  fi
done < <(yq '.jobs | keys | .[]' "$wf" | grep -v -e '^changes$' -e '^ci-passed$' -e '^main-failure-issue$' -e '^cancel-')
# shellcheck disable=SC2016 # jq's variable `$long`, not the shell's.
workflow_case "ci-passed lets each job that skips on a draft skip there" \
  "$(tr -s '\n ' ' ' <<<"$passed_script" | grep -oE '\[[^]]*\] as \$long' | grep -oE '"[a-z0-9-]+"' | tr -d '"' \
    | sort | xargs)" "$(xargs -n1 <<<"$long" | sort | xargs)"
# These cases run ci-passed's own step on the needs of a made-up run. In that run, every area is true, and `changes`
# outputs `draft` as the case gives it. Every job succeeds, except the jobs that the case names, which skip. The stub
# `gh` answers whether the pull request is a draft when ci-passed runs, and $GH_LOG counts its requests.
areas=$(cd "$root" && python3 -I scripts/ci-areas.py all \
  | jq -Rn '[inputs | capture("^(?<key>[^=]+)=(?<value>.*)$")] | from_entries')
# passed_case <name> <event> <draft> <gh's answers in order, or nothing for failed requests> <expected exit>
#   <skipped job>...
passed_case() {
  local name=$1 event=$2 draft=$3 answer=$4 want=$5 needs got=0; shift 5
  needs=$(yq -o=json '.jobs."ci-passed".needs' "$wf" | jq --argjson outputs "$areas" --arg draft "$draft" '
    $ARGS.positional as $skipped
    | map({key: ., value: {result: (. as $job | if any($skipped[]; . == $job) then "skipped" else "success" end)}})
    | from_entries | .changes.outputs = ($outputs + {draft: $draft})' --args "$@")
  : > "$tmp/gh.log"
  NEEDS=$needs EVENT=$event NUMBER=7 GH_REPO=owner/repo GH_ANSWER=$answer GH_LOG="$tmp/gh.log" PATH="$tmp/gh:$PATH" \
    bash --noprofile --norc -eo pipefail -c "$passed_script" > /dev/null 2>&1 || got=$?
  workflow_case "$name" "$got after $(wc -l < "$tmp/gh.log" | xargs) requests" "$want"
}
compares="wasm-verifier-compare guest-compare image-compare"
# shellcheck disable=SC2086 # each list is the jobs it names.
{
  passed_case "a ready pull request's ci-passed passes when every job a pull request runs succeeds" pull_request false \
    true "0 after 0 requests" $compares
  passed_case "a draft's ci-passed passes when every long job skips" pull_request true true "0 after 1 requests" \
    $compares $long
  passed_case "a draft's ci-passed fails when a fast job skips that its area runs" pull_request true true \
    "1 after 1 requests" $compares $long clippy
  passed_case "a rerun of a draft's run fails once the pull request is ready" pull_request true false \
    "1 after 1 requests" $compares $long
  passed_case "a draft's ci-passed fails when three requests cannot read the pull request" pull_request true "" \
    "1 after 3 requests" $compares $long
  passed_case "a draft's ci-passed passes when its second request reads it as a draft" pull_request true "fail true" \
    "0 after 2 requests" $compares $long
  passed_case "a rerun's ci-passed fails when its second request reads the pull request as ready" pull_request true \
    "fail false" "1 after 2 requests" $compares $long
  passed_case "a ready pull request's ci-passed fails when a long job skips that its area runs" pull_request false \
    true "1 after 0 requests" $compares dev-load
  passed_case "a merge group's ci-passed passes when every job a merge group runs succeeds" merge_group false true \
    "0 after 0 requests" $compares
  passed_case "a merge group's ci-passed fails when a long job skips that its area runs" merge_group false true \
    "1 after 0 requests" $compares guest
  passed_case "a pull request's ci-passed fails when a build skips whose compare job may" pull_request false true \
    "1 after 0 requests" $compares image
  passed_case "a push's ci-passed passes when every job a push runs succeeds" push false true "0 after 0 requests" \
    release-dry-run
}
# shellcheck disable=SC2016 # the steps' own text, not the shell's.
workflow_case "test-core runs engine-core's groups" "$(yq '.jobs."test-core".steps[-1].run' "$wf")" \
  'scripts/test-core.sh "$GROUP"'
# shellcheck disable=SC2016
for job in clippy test-rest; do
  workflow_case "$job builds the crates the classifier names" \
    "$(yq ".jobs.\"$job\".steps[] | select(.env.PACKAGES) | .env.PACKAGES" "$wf")" \
    "\${{ needs.changes.outputs.${job/-/_}_packages }}"
done
workflow_case "test-rest tests every crate but engine-core in a full run" \
  "$(cd "$root" && python3 -I scripts/ci-areas.py all | grep -E '^(clippy|test_rest)_packages=' | xargs)" \
  "clippy_packages=engine-core engine-node engine-verify engine-verify-wasm engine-wire test_rest_packages=engine-node engine-verify engine-verify-wasm engine-wire"
workflow_case "the test-core matrix runs every group of scripts/test-core.sh" \
  "$(yq '.jobs."test-core".strategy.matrix.include[].group' "$wf" | xargs)" "$("$root/scripts/test-core.sh" groups)"
# The check of the groups, with a stub cargo that lists the test binaries that the case names. The check passes for one
# binary in each group, and for one binary that two patterns of one group name. It fails, and says which case it is,
# for any of these: no binary, a binary that no group's patterns name, a binary that two groups' patterns name, or a
# group with no binary.
mkdir "$tmp/cargo"
cat > "$tmp/cargo/cargo" <<'EOF'
#!/usr/bin/env bash
if [[ "$1" == test ]]; then echo "$*" >> "$CARGO_LOG"; exit 0; fi
[[ "$1" == metadata ]] || exit 1
jq -n --arg names "$BINARIES" \
  '{packages: [{name: "engine-core", targets: ([{name: "engine_core", kind: ["lib"]}]
    + ($names | split(" ") | map({name: ., kind: ["test"]})))}]}'
EOF
chmod +x "$tmp/cargo/cargo"
# groups_case <name> <binaries> <expected exit> <expected message, or nothing>
groups_case() {
  local got=0 said
  BINARIES=$2 PATH="$tmp/cargo:$PATH" "$root/scripts/test-core.sh" check 2> "$tmp/groups" || got=$?
  said=$(cat "$tmp/groups")
  workflow_case "$1" "$got${said:+ $said}" "$3${4:+ $4}"
}
groups_case "one binary in each group passes the groups' check" "launch_book_benchmark reference_logs pricing access" 0
groups_case "a binary in no group fails the groups' check" \
  "launch_book_benchmark reference_logs pricing access a_new_area" 1 \
  "engine-core test binary a_new_area is in no group: name it in one of scripts/test-core.sh's"
groups_case "a binary in two groups fails the groups' check" \
  "launch_book_benchmark reference_logs pricing access toxicity_benchmark" 1 \
  "engine-core test binary toxicity_benchmark is in more than one group (state trading): keep it in one"
groups_case "a group with no binary fails the groups' check" "launch_book_benchmark reference_logs pricing" 1 \
  "group custody names no engine-core test binary"
groups_case "no binary fails the groups' check" "" 1 "cargo lists no engine-core test binary"
# What each group runs. Each binary runs once, under its own group. The `state` group also runs the library's unit
# tests, its doc tests and the examples.
export CARGO_LOG="$tmp/cargo.log"
: > "$CARGO_LOG"
for group in $("$root/scripts/test-core.sh" groups); do
  BINARIES="reference_logs root_deltas pricing toxicity_score access operator_share" PATH="$tmp/cargo:$PATH" \
    "$root/scripts/test-core.sh" "$group" > /dev/null
done
workflow_case "the groups run every binary once, and state the library's unit and doc tests and the examples" \
  "$(cat "$CARGO_LOG")" "$(printf '%s\n' \
    "test -p engine-core --locked --test root_deltas --lib --examples" \
    "test -p engine-core --locked --doc" \
    "test -p engine-core --locked --test reference_logs" \
    "test -p engine-core --locked --test pricing --test toxicity_score" \
    "test -p engine-core --locked --test access --test operator_share")"
exit "$failed"
