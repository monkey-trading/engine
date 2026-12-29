# Agent code review: severity guide

Load for every [agent-code-review](../SKILL.md) run, and hand its absolute path to every
multi-agent reviewer. Grade each finding by its impact; confidence is a separate field.

- **Critical** — loss of funds, a security breach, data corruption, or an active bypass of a
  safety or process rule.
- **High** — wrong behavior on a realistic path, a silent failure, a lost or duplicated effect
  after a restart, an unsafe rollout, or a violation of a safety or process rule.
- **Medium** — wrong behavior on an edge path, an untested changed branch, a test that does not test what it
  claims, a failure path nobody would notice, a passage of a public page that breaks
  [readme-writing](../../readme-writing/SKILL.md), or a passage of any text that
  [plain-writing](../../../rules/plain-writing.md) covers and that breaks plain-writing. A paragraph after
  this list says how such a passage is graded.
- **Low** — maintainability or consistency cost with no behavior impact.
- **Nit** — style or wording that neither readme-writing nor plain-writing covers.

A public page is a README, `SECURITY.md`, a page under `docs/` or `ops/runbooks/`, or a research
write-up (`research/*/README.md`). A passage that a change adds or edits on a public page, and that
breaks the readme-writing skill or fails an item of its "Check before it lands" list, is a Medium,
not a Nit. A fact, figure or limit that a rewrite drops or changes in meaning is at least High.

The rest of the page is not graded against the change. A page that `scripts/check-prose.py` lists
is held whole by that check. A page not yet rewritten waits for its own rewrite, so a change that
edits one line of it is not asked to rewrite the rest.

A passage that a change adds or edits in any text plain-writing covers, and that breaks plain-writing, is a
Medium, not a Nit. That text is code comments, issues and issue comments, pull request titles and descriptions,
commit messages, review comments and replies, the agent index, and the agent rules and skills. A fact, figure,
limit or condition that a rewrite drops or changes in meaning is at least High. The rest of a file that a
change only touches is not graded against the change.

Safety and process rules are those whose breach does harm by itself: `no-deploy`, secrets, pushes
or GitHub posts without approval, and `no-guessing-current-state`. Any other rule or skill — `use`
statements, naming, formatting, `minimal-change` — is graded by its impact like any other finding,
usually Low or Nit. Readme-writing on a public page, and plain-writing, are graded as the paragraphs
above say.
