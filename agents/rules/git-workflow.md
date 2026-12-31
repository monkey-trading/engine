# Git workflow

Load on request before creating a branch, committing, pushing, or opening or updating a PR.

**Rule**: Branch, commit, verify, and push the same way every time.

## Branches

- GitHub flow: feature and fix branches → protected `main`. Never commit directly to `main`.
- One feature never spans several pushed branches or stacked PRs
  ([agent-build-feature](../skills/agent-build-feature/SKILL.md)). Local branches that merge into
  the feature branch, such as one per subagent worktree, are fine.
- Rebase a branch on the latest `main` before opening its PR; the PR lands as one squashed
  commit.
- Name new branches `{gh user}/<slug>[-gh<issue>...]`:
  - `{gh user}` — the operator's GitHub login, from `gh api user --jq .login`.
  - `<slug>` — 2–5 kebab-case words, max 40 chars, `a-z 0-9 -`, no leading or trailing hyphen.
    Drop filler words.
  - `gh<issue>` — the GitHub issue number the branch works on (e.g. `gh12`). Ask whether there is
    one when the request does not say; omit it when the user confirms there is none. Several
    issues are appended in order.
- An existing branch, including a PR's head branch, keeps its original name.
- A new branch starts with no fix notes: whoever creates it removes any
  `agents/.processes/fixes/<branch>.md` left in the main checkout
  ([agent-code-review](../skills/agent-code-review/SKILL.md#fixing-an-accepted-finding)), so a
  reused name inherits no stale invariants.

```
{gh user}/size-spread-tiers
{gh user}/size-spread-tiers-gh12
{gh user}/size-spread-tiers-gh12-gh15
```

## Commits

- Commit only finished work, after the user approves the exact message — unless they already told
  you to commit. One commit per coherent change.
- Message: `[<scopes>] Subject`, optionally followed by a blank line and `-` bullets of logical
  changes. The squash builds the `main` commit from the PR title and body, so branch commits may
  stay one line; the detail belongs in the PR body.
  - Scopes are the areas touched, comma-separated: `[core]` (`crates/core`), `[node]`
    (`crates/node`), `[config]`, `[contracts]`, `[agents]`, `[workspace]` (root manifests and
    tooling) — e.g. `[core,node]`.
  - The subject is imperative, specific and in plain words. It has at most 72 characters including the tag,
    and no full stop at the end.
  - Bullets use `-`, never `*`. Each is a complete sentence that starts with a verb such as `Add`,
    `Update`, `Fix`, `Remove`, or `Refactor`, and describes a logical change, not file-by-file detail.
  - The subject and bullets follow [plain-writing](plain-writing.md).
  - State what the commit does; no narration of discussion, design history, or review.
- No AI signatures anywhere — commits, PR titles and bodies, or GitHub comments: no
  `Co-Authored-By`, `Generated with`, or tool badges.

## Local checks before push

Before a push that opens or updates a PR, check only what the change affects. On a ready PR, CI runs
every job the changed paths can affect, and skips the rest. On a draft PR, CI runs only the fast jobs
those paths affect, which the [agent index](../AGENTS.md)'s CI entry lists. The PR's merge group in the
merge queue runs every job that its changes against `main` affect. A push to `main` and the nightly run
each run every job.

- Take the validation commands of the `.github/workflows/` jobs the changed paths trigger — format
  check, build or lint, and the tests covering the change — and run them scoped to the affected
  crates, each exiting zero. Run formatters as checkers, never as writers. In
  [ci.yaml](../../.github/workflows/ci.yaml) those are `cargo fmt --all -- --check`,
  `./scripts/check-file-loc.sh`, `cargo clippy -p <crate> --all-targets -- -D warnings` and
  `cargo test -p <crate>` for each affected crate and each crate that depends on it, with the features
  `python3 -I scripts/ci-areas.py classify <file listing the changed paths>` prints for them
  (`engine-verify/test-fixtures` whenever engine-verify is built), `./scripts/check-reference-logs.sh` when
  `crates/core/tests/reference/` changes, and `cargo deny check` when dependencies change. When
  `scripts/check-file-loc.sh` or its test changes, also run `./scripts/check-file-loc-test.sh`.
- A push to a draft PR may carry failing or skipped checks when the PR says which; `ci-passed`
  passes before the PR is marked ready. The first failed job cancels the rest of the PR's run, so
  a push carrying a known failure gets no result from the jobs it cancels.
- When the change touches a shared or public surface, add its direct consumers, since a check
  scoped to one crate never builds them: a change to `engine-core`'s public API also checks
  `engine-node`.
- Leave fuzzing, benchmarks, and long-running replays to CI.
- Never run a publishing or mutating step: registry logins, image builds that push, releases,
  deploys, cache or artifact uploads, or repository writes.
- [context-discipline](context-discipline.md) counts a request to open or update the PR as
  approval for these checks; keep their output out of the prompt as it says.
- After the push, a ready PR's CI is the full check of the changed paths once all its jobs have
  run. Read its result before asking for review. A draft's result covers only the fast jobs, and
  the long jobs run once the PR is marked ready.

## Push

- Push only on a request for that push; a request to make or commit changes is not one. A request
  to open or update a PR is.
- Read every check result before pushing. Never chain checks and the push in one command: a
  pipeline or a grep over a log can exit zero on a failed run.
- Force-push only your own unreviewed history, and only with `--force-with-lease`.
- Push a new branch the first time with `git push -u origin HEAD`, which tracks its own remote
  branch.
