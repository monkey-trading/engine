---
name: readme-writing
description: >
  Use before writing, rewriting, or editing any README.md or any other page a person outside the
  project reads: SECURITY.md, pages under docs/, operator runbooks under ops/runbooks/, and research
  write-ups. Holds every such page to the console's interface-copy standard: complete, formal
  sentences that a native speaker understands on one reading, in the industry's terms. Covers the
  standard with the owner's examples, the words to use, who each page is for, the order of a
  README's sections, what never goes in a page, the security policy, runbook and research patterns,
  where moved text goes, the command rules, the prose check in CI, and the check before a page
  lands. Modelled on go-ethereum's README. Overrides any older README template in another skill.
---

# Writing a README and other public pages

Every page that a person outside the project reads is held to one standard. That covers the READMEs,
`SECURITY.md`, the pages under `docs/`, the runbooks under `ops/runbooks/` and the research
write-ups. The standard is the one the console's interface-copy rule sets for its help text, which
the owner has called the best written English in the project.

This skill takes the console's voice and sentence rules. Its own sections decide which internals a
page may name, such as the protocol version at which a study was measured.

A README is also the front door. A stranger who has just found the repository wants to know what it
is, how to get it and what it provides. They then want to know how to run it, how to talk to it, how
to help, and under what licence. A README answers those questions in that order, for the code as it
is today, and links out for everything else.

## The standard

Write as an experienced engineer or a broker's documentation team writes. Use complete, formal
sentences that flow, one idea each, in the standard terms of the field. A native English speaker who
reads the page once, from top to bottom, must understand every sentence. The owner's example, from
`docs/api.md`:

> **Before:** The server handles every instruction it accepts as a command. It records its commands
> in its public log in the order in which it processes them, and a command's seq is its sequence
> number in that order, starting from 0.
>
> **After:** The server handles every valid instruction it receives. It records the processed
> commands in a public log in the order that they are processed. Each command carries a `seq`
> identifier, which represents the order of processing and starts at 0.

The Before text is short, yet the reader cannot tell what each "its" refers to. Short sentences are
necessary but not enough. Each sentence must also name its subject, use the words a reader already
knows, and say one thing.

### Sentences

- **Context first, then what happens, then its consequence for the reader.** Put each in its own
  clause, and usually in its own sentence.
- **At most 30 words a sentence.** Most sentences run 15 to 20. A sentence that needs more holds two
  ideas, and becomes two sentences.
- **One condition per clause.** Never stack conditions in one sentence, as in
  `while … while … or while …` or `once … then … unless …`. Two conditions take two sentences, or a
  short list.
- **Name every subject.** Never use "this", "it", "its" or "that" for something the sentence, or the
  one before it, has not named. When two things could be meant, repeat the noun.
- **No compressed asides.** Write `, spread included,` as "including the spread", and write a
  parenthesis that defines a term as a sentence of its own.
- **No colon chains.** A colon introduces a list or a table, never the second half of a sentence.
- **No chains of facts.** Three facts joined by "and … so …" are three sentences.
- **No engine shorthand as nouns.** Write "closing a position", not "a close", and use the standard
  term from [Words to use](#words-to-use).
- **Formal register.** Write "does not", "cannot" and "you would", never a contraction. Never write
  "we" or "I", except for a security policy's commitments
  ([A security policy](#a-security-policy-securitymd)).
- **Introduce each code identifier in a full sentence.** Keep the identifier a reader meets in
  commands or output, and say what it is the first time: "Each command carries a sequence number,
  `seq`, which starts at 0."
- **Read it aloud.** Rewrite any sentence that you would not say to a colleague, or would have to
  say twice.

### Before and after

The owner's example above comes first. These pairs come from this repository's own rewrites.

| Before | After |
|---|---|
| A market has no price, and nothing in it fills, while fewer than two venues have quoted in that second, while their quotes spread wider than its divergence bound, in basis points (bps, hundredths of a percent) of the index, or while its exchange is closed. | A market is priced only while at least two of its venues have quoted within the last second. Their quotes must also agree to within the market's divergence limit. Otherwise the market has no price, and no order in it can be executed. The same is true while the market's exchange is closed. |
| Each closes the whole position once the price you would close it at, spread included, reaches it: a stop loss at that price, gap included, and a take profit at its level or better. | When the price at which the position would close, including the spread, reaches a take profit or stop loss level, the whole position is closed. A take profit executes at its level or better. A stop loss executes at the prevailing price, which may be worse than its level if the market gaps. |
| A losing close pays nothing. A winning close pays a share of the gain it realises, after both fills' spreads, that falls with how long the position was held: | No fee is charged on a losing trade. On a winning trade, a share of the realised profit is charged as a fee, after the spreads paid on opening and closing. The share falls the longer the position has been held. |
| An add moves the open time to the size-weighted average of when the units were added, counting units already held as no more than 15 minutes old, so an add neither restarts the clock nor borrows a small old position's age. | When you add to a position, its opening time becomes the size-weighted average of the times at which each part was added. Any part held for longer than 15 minutes counts as 15 minutes old. Adding to a position therefore neither restarts its holding time nor lets a large new trade benefit from the age of a small old one. |
| The node publishes each command it sequences with the events it produced, and the enclave signs a Merkle root over the whole state at each checkpoint, so anyone can replay the log and check the state they are shown. | The trading server publishes every instruction it processes, together with its effects. At each checkpoint the enclave signs a fingerprint of the entire state, a Merkle root. Anyone can replay the published record and confirm that the state they are shown is the one the rules produce. |

### Words to use

The engine's code and its agent index use a shorthand that no reader outside the project knows. A
public page uses the plain or industry term instead. Where a reader meets the code's name in a
command, a config key or output, the page keeps that name and defines it once in a full sentence.

| Instead of | Write |
|---|---|
| the node, a node, in prose | the trading server; a page showing commands or config says once that a node is a running trading server |
| a command, for what a client sends | an instruction or a request; a command is what the server records in its log |
| seq, stamp | the sequence number and the timestamp, naming `seq` once where output shows it |
| a close, an add, a reversal | closing a position, adding to a position, reversing a position |
| a fill opens, a close pays | the part of the trade that opens a position; the trader pays |
| realised gain | realised profit; a winning trade |
| realised gain or loss | realised profit or loss; a winning or losing trade |
| resting orders | working orders, for traders; developers meet `resting` in the API, defined once |
| refused, takes an order | rejected, accepts an order |
| in force, bound | current or that applies; limit or maximum |
| the house, NAV | the house, defined once as the account that takes the other side of every trade; net asset value (NAV) |
| epoch, period | staking period, reward period; `epoch` kept where output shows it, defined once |
| signer | signing key |
| leaf, root | an entry of the state, and the state root, a fingerprint of the whole state; a page that needs the tree's own terms defines leaf and root once |
| walks every holder | processes every holder; a page that needs the term defines a walk once |
| the account read | the account endpoint, `GET /v1/accounts/{address}` |
| bps | basis points (bps), hundredths of a percent, defined once |
| `from V59`, `since V90` | the rule as it is today; see [What never goes in a page](#what-never-goes-in-a-page) |

Product names stay as they are: MONKEY, USDC, Monkey Trading. A term the reader meets in commands or
their output, such as enclave, attestation or checkpoint, is defined once and then used. It is not
replaced with a friendlier word.

## Who reads it

Write for two readers, in this order:

1. **Someone deciding whether this is for them.** They read the title line and the first paragraph,
   and perhaps the status. Everything they need in order to decide is there.
2. **Someone trying to use it.** They skim the headings to find their case, copy a command and run
   it. Everything they need for their case is under one heading, in the order they will do it.

A maintainer who already knows the code is not the audience. Their reference is the code, its module
docs, `agents/AGENTS.md` and the runbooks. The module docs and `agents/AGENTS.md` follow
[plain-writing](../../rules/plain-writing.md), and the runbooks follow this skill. An index entry or comment
not yet rewritten to plain-writing is still compressed, so read such text for facts, never for voice.

## The model: go-ethereum's README

Read [go-ethereum's README](https://github.com/ethereum/go-ethereum#readme) before writing one. Note
what it does:

- **One line of identity** sits under the title: "Golang execution layer implementation of the
  Ethereum protocol." It has no adjectives and no pitch.
- **Building** names the prerequisites with their versions, then gives the one command.
- **Executables** is one table of each binary, what it is for, and an example invocation.
- **Running** opens with concrete hardware requirements. It then walks the common cases in order of
  how many people have them, from a full node on mainnet to a private network.
- **Each case** states the reader's goal and gives the exact command. It then says what the command
  does and which defaults it sets.
- **Warnings** appear once, in bold, where the reader could hurt themselves, and say what the danger
  is.
- **Depth is linked, not copied.** The full flag list and the developer guide live on their own
  pages.
- **Contribution** is short. It names the steps of a pull request, the formatting conventions and
  the commit prefix, with an example.
- **License** says which code is under which licence, and which file holds each licence's text.

## What goes in a root README

Use these sections in this order, and leave out any that has nothing true to say:

1. **Title and one line.** Give the project's name and one sentence that says what it is, in the
   reader's terms. A short paragraph may follow on what makes it different, stated as facts the code
   makes true.
2. **Status.** Give one short paragraph or a small table. Say what runs for real, what runs against
   local stand-ins, what is not built yet, and whether it holds real funds. Use the present tense,
   with no dates of past work and no list of everything that has landed.
3. **How it works.** Give the model a user needs to predict the system's behaviour. Say what happens
   to an order, what it costs, when it can be rejected, and what the user can check. Describe the
   rules that apply, use a table where the reader compares values, and link the detail.
4. **Getting it.** List the prerequisites with exact versions, then give the build command. Say
   where any releases or images are.
5. **What you get.** Give a table of the binaries, packages or services, one line each, with an
   example invocation. A project with one binary tables its subcommands, then its other artefacts.
6. **Running it.** Walk the common cases, most common first, each under its own heading. Each case
   gives the reader's goal and the exact command, in a fenced `shell` block. It then says what the
   command does, its defaults (ports, data directory, which parts are mocked) and how to tell it
   worked.
7. **Talking to it.** Describe the interfaces a program uses, such as the API, the stream and the
   CLI. Give the options that turn them on and their defaults, and link the full reference.
8. **Verifying it**, where the project makes trust claims. Give the exact commands a reader runs to
   check each claim, and say what each check proves.
9. **Contributing.** Say how to send a change, give the coding conventions in a few bullets, and
   give the commit and title format with an example. Say what CI checks, that a maintainer approves
   each pull request, and where to ask first about a large change.
10. **Security.** Give one line that points to `SECURITY.md` and says how to report privately.
11. **License.** Say which code is under which licence, and name the file that holds each licence.

A root README usually runs to 150 to 300 lines. A README past 400 lines is carrying something that
belongs in a linked page.

When the rules a user meets need more than about 100 lines, "How it works" keeps only the model. It
gives a few paragraphs and the one or two tables a newcomer needs. The full rules go in a linked
page under `docs/`. Formal sentences run longer than compressed ones, so a README a little over 300
lines is better than a shorter one in shorthand.

## What goes in a crate, package or directory README

A crate README tells someone who opens the directory what the crate is for, and how to use and test
it. It uses these sections, spelled as written and in this order, so that a link finds the same
section in every crate:

1. **Title and one line:** the crate's name and what it does.
2. **What it is for:** a short paragraph on its job, what depends on it, and the one or two
   properties it guarantees, such as no IO or no floats.
3. **`## Usage`:** the entry points a caller uses, with a short example.
4. **`## Layout`:** at most a table of its top-level modules, one line each. Never one row per file.
5. **`## Configuration`:** the environment variables or config sections it reads, with defaults.
   Leave the section out if there are none.
6. **`## Testing`:** the commands that test it, and any that need extra tools or a quiet machine.
7. **`## License`:** one sentence that names the licence and links the file that holds its text,
   such as
   `Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).` The
   root README says which code is under which licence.

The title line and the paragraph on what the crate is for sit under the title, with no heading of
their own. A section that only maintainers need, such as how to add a protocol version, goes after
`## Testing` and before `## License`.

A crate README runs to 40 to 150 lines. A crate that needs more is documenting its internals, which
belong next to the code ([Where moved text goes](#where-moved-text-goes)). An operational directory,
such as an image or a runbooks index, may run longer when its procedure is the content. The steps an
operator follows in order stay together on one page.

## What never goes in a page

- **History.** A page states the rules that apply. It never narrates a change, with phrases such as
  `from V59`, `now`, `no longer`, `previously` or `since #123`. Version history lives in the code's
  version list, the release notes and git.
- **Versions a rule applies to**, except where a reader must know them. A replay of an old log is
  one such case. One sentence then names the versions as a plain fact, such as
  `protocol version V98 and later` or `versions up to V97`, and links the version list.
- **Accretion.** A change never appends a sentence that describes itself. It rewrites the passage it
  affects so that the passage reads as if written today, and deletes what is no longer true.
- **Inventories.** Never list every file, test, script, alert or config key. Name the few the reader
  needs, and link the directory or reference that holds the rest.
- **Internal references.** Never give an issue number, a decision id, a pull request, a branch, a
  review round, a finding id or an audit label. If a fact matters, state the fact. Another project's
  identifiers and dates, such as a security advisory's id in a research write-up, are sources and
  stay.
- **How the project is run.** Never describe waves, milestones, agent workflow, review loops or
  session notes. The rules a contributor meets go in the contribution section, one sentence each,
  and everything else stays in `agents/`.
- **Unbacked claims.** Never write "fast", "secure", "robust", "seamless", "battle-tested",
  "production-grade", "comprehensive", "powerful" or "simply". State the number or the mechanism.
- **Other organisations' names**, competitors and reference products. Name a vendor the code uses
  where the reader needs it.
- **Legal analysis** of any kind.
- **Decoration.** Use no emoji, and no badge unless it is true and useful, such as CI status, docs
  or chat. A short page has no table of contents, and no heading sits over a single sentence.

## Where moved text goes

A rewrite that takes text out of a page moves each true fact to where its reader looks for it:

- **Rust internals** go to the `//!` documentation of the module that implements them.
- **Contract internals** go to the contract's Solidity NatSpec.
- **Operator procedure** goes to the runbook under `ops/runbooks/` that covers it.
- **Client-facing reference,** such as the API's routes or the rules a trader meets, goes to a page
  under `docs/`.

Text that becomes a comment follows [code-comments](../../rules/code-comments.md). It is cut to the
sentences the code needs, not pasted whole.

A page longer than about 300 lines opens, after its first paragraph, with a list of links to its
`##` sections, so that a reader can go straight to their case. A shorter page has no such list.

## Other public pages

A page that has grown by one paragraph per change is rewritten as a whole, as a README is, with
every true fact kept.

### A security policy (`SECURITY.md`)

Its readers are a researcher deciding whether to report something, and an auditor or user deciding
what the system can be trusted for. Its sections, in order:

1. **Reporting a vulnerability:** where and how to report privately, what to include, and what not
   to do. Short, at the top.
2. **What happens next:** response times, how a report is handled, and how fixes are disclosed and
   credited.
3. **Safe harbour.**
4. **Scope:** the components covered, one line each. Then the findings that matter most, those that
   start from an operator's key, what is out of scope, and what counts as a new finding.
5. **Supported versions** and **bug bounty**, both short.

The policy stays at about 200 lines, plus the bug bounty section. Near the top and from the scope,
it links `docs/security-model.md`, which says what each component is trusted for and its known
limits.

The model has one `##` heading per component, such as the engine, the trading server, custody, the
enclave, price feeds and operator rotation. Each section says first what the component guarantees,
then lists its known limits. The model opens with links to its sections, grouped as a reader would
look for them.

Each limit is one item of one to three sentences. It says what an attacker or a failure can do, and
what limits it. Where it applies, it says what a report about the limit must add to count as new.
Each limit sits under the component a reader would look in, never in one long running section.

A limit is a commitment. A rewrite keeps every limit with its exact value, and never softens or
drops one to shorten the page. A limit describes the system as it is today, never with "until", a
version or an issue number.

The policy speaks as "we" for the project's commitments: its response times, containment, disclosure
and safe harbour. This is the one exception to the rule against "we". The security model, every
other public page and the console keep that rule.

### An operator runbook (`ops/runbooks/`)

Its reader is an operator under pressure, often during an incident. Each runbook, or each procedure
within one, follows the same order:

1. **When to use it:** the alert, symptom or decision that brings the operator here, in one or two
   sentences.
2. **What is happening:** the cause in plain words, and what it affects for clients.
3. **What to do:** numbered steps, one action each, with the exact command in a fenced block and the
   output that shows it worked.
4. **How to tell it is resolved,** and **when to escalate,** and to whom.

Background that the operator does not need in order to act goes after the procedure, or in the
module docs. A warning sits in bold at the step it applies to.

### A research write-up (`research/*/README.md`)

1. **The question and its answer:** what the study set out to decide, and the result with its
   numbers, in the first few paragraphs.
2. **The method:** what was built and measured, and the commit and protocol version it was measured
   at, stated once as a plain fact.
3. **The data and its sources:** what each data set holds, and where it came from.
4. **The limits** of the result.
5. **How to re-run it**, from a fresh clone.

The detailed results and a recommendation may sit between the answer and the method. Define each
term a stranger would not know, such as cycle, witness or dispute, the first time it appears.

## Prose and layout

Follow [writing-style](../../rules/writing-style.md), and also:

- **Second person and present tense:** "You can run the trading server against a local chain." "The
  engine rejects an order when…"
- **Short paragraphs,** of at most five lines. A paragraph that lists more than three things is a
  list.
- **Lists** for flags, options, steps and requirements. **Tables** for anything the reader compares
  across rows. **Prose** for how things work and why.
- **Define a term once,** the first time it appears, in words that a trader or developer outside the
  project knows. A page that both read defines each side's terms for the other.
- **For developers,** define basis point, mark price, notional and margin. **For traders,** define
  enclave, attestation and replay.
- **Values not yet confirmed** carry the word "proposed" next to the value. They are never left out,
  and never stated as settled.
- **Concrete over general:** give versions, sizes, ports, defaults, times and limits, with units.
- **One warning per hazard,** in bold, where the reader would act on it, saying what goes wrong.
  Never stack notes at the top.
- **Wrap prose at 100 columns,** with one space after a full stop, in the spelling the repository
  already uses. Never break a table, URL, code span or link text across lines. Break a long command
  with `\` at an argument boundary.

## Commands

- Every command block copies and runs as it is. It has no prompts, no elided output, and no
  placeholder the reader cannot fill.
- Use `<angle-brackets>` only for values the reader must supply, and say what they are right under
  the block.
- Run every command in a README from a fresh clone, or a fresh worktree, at the commit that adds it.
  Observe its stated result. When it needs a tool, the prerequisites list the tool with a version.
- A command that needs hardware or hours the writer lacks still goes in the README. The README says
  what the command needs and what it produces.
- Show each command with its real defaults, such as ports and paths, and name the setting that
  overrides each. Where a default is in use on your machine, verify the command with overrides.
  Never stop or disturb whatever holds the default.
- Put the expected result after the command: what prints, which port listens, or which file appears.
- Prefer the repository's own scripts and its `cargo`, `npm` or `forge` commands to long
  hand-written pipelines.
- A pull request that changes a public page lists, after the bullets of its body and before the issue
  line, one line per command it ran and the result. It then names each command it did not run, why, and
  what ran in its place.

That list in the body is the evidence that [Check before it lands](#check-before-it-lands) asks for.
It is the one exception to the rule in `agent-create-pr` against a test plan in the body.

## Status and limits

State status as a short present-tense table or paragraph:

| Part | State |
|---|---|
| Trading engine | Runs end to end on one machine |
| Custody | Runs against a local chain |
| Hardware attestation | Being built |

Say plainly what holds no real funds, what is mocked and what is not built. Keep the limits that a
user must know, such as prices being unavailable or withdrawals queueing, in "How it works". Never
put them in a disclaimer.

## When to update a page

- A change to a command, flag, default, port, path, prerequisite or user-visible rule updates the
  passage that states it, in the same pull request.
- A new feature updates "How it works" only if it changes a user's prediction of the system's
  behaviour. It then rewrites that passage, rather than adding a paragraph.
- A protocol version that changes a rule users meet rewrites the passage as the rule that applies.
- A change to internals updates the module docs, not the README.

## The prose check

`scripts/check-prose.py` checks the prose of every page that starts with the line
`<!-- prose-check -->`, a comment that a rendered page does not show. It reports each sentence of
more than 30 words, each paragraph or list item of more than five lines, and each contraction. It
also reports each commit hash that is not a link, and each protocol version told as history.

A commit hash is 7 to 40 hexadecimal digits after the word "commit". Outside code spans and links,
the check also reports any word of 7 to 40 such digits that mixes numbers and letters. Such a word is
reported when its letters are all lower case or all upper case. A digest, or a name such as `ed25519`, therefore passes in a code
span unless the word "commit" comes before it.

The check leaves out front matter, code blocks, tables, headings, HTML, comments, link definitions
and alert titles, and it reads the text of a footnote as prose. GitHub reads front matter only on a
page's first line, which the marker holds on a marked page. GitHub therefore shows any front matter
below the marker as page content, and the check reads that content the same way.

Write a phrase this skill forbids as a code span when a page must quote it. A commit hash after the
word "commit" is reported even in a code span, so link it instead. Run the check on any page:

```shell
python3 -I scripts/check-prose.py <page>
```

A page takes the marker as its first line in the pull request that rewrites it to this standard,
and keeps it. The marker sits in the page, so that pull request touches no other file.
`python3 -I scripts/check-prose.py --list` prints the marked pages. A first line that tries to be
the marker and is not, such as `<!--prose-check-->`, is reported, and the check fails. That report
comes from `--list` and from the run with no page named, which find the pages.

CI runs the check over the marked pages on every pull request that changes a public page, so a page
without the marker is not checked. Passing it does not make a page clear, so a reviewer still reads
the page against the list below.

## Check before it lands

A reviewer reads every passage that a change adds or edits on a public page against this list. A
passage that fails an item is a Medium finding, except a dropped or changed fact, figure or limit,
which is at least High ([severity](../agent-code-review/references/severity.md)). A page that a
change rewrites whole is read whole. The rest of a page that a change only touches is not a finding
against it.

The prose check holds a marked page whole, and a page not yet rewritten waits for its own rewrite.

- [ ] The first line says what this is, in words a stranger understands.
- [ ] A reader can find their case from the headings alone.
- [ ] Every command was run from a fresh clone and its result is stated, or the pull request names
  why it was not run and what ran in its place.
- [ ] No sentence narrates history, a version transition, or how the project is run.
- [ ] No issue, pull request, decision or finding number appears.
- [ ] No list of every file, alert, key or test appears.
- [ ] Every number has a unit, and every claim is a mechanism or a measurement.
- [ ] Each warning is stated once, where it applies.
- [ ] The prose calls the running service the trading server. "Node" appears only where commands,
  config keys or output use it, and is defined once.
- [ ] The length is within the target, or the excess has moved to a linked page.
- [ ] Every sentence names its subject, holds one idea and one condition, and uses the words in
  [Words to use](#words-to-use). No sentence compresses a condition into an aside.
- [ ] A rewritten page keeps every fact, figure and limit of the page it replaces.
- [ ] A page rewritten to this standard passes `python3 -I scripts/check-prose.py <page>` and starts
  with the line `<!-- prose-check -->`.
- [ ] No change removes the marker from a page that has it.
- [ ] Read top to bottom as a stranger, every sentence is understood on the first reading. Cut every
  sentence that reader would skip.
