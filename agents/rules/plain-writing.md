# Plain writing

Load before writing or reviewing any text an engineer reads. That covers code comments and documentation in
code, issues and issue comments, pull request titles and descriptions, commit messages, and review comments
and replies. The standard also covers the agent index, and the agent rules and skills. Public pages follow
[readme-writing](../skills/readme-writing/SKILL.md).

**Rule**: write complete, plain sentences that a maintainer new to the code understands on one reading,
in words that maintainer already knows. Brief means saying less, never compressing.

The reader is an engineer on a small team who joined after the code was written. They know the language and
the trade's vocabulary, or can look it up. They do not know the discussion that produced the code, the
issue's history, or the private shorthand of the engine's code and its agent index. They will maintain the
system without an assistant to translate.

**The test.** A competent engineer who is new to the code reads the text once, top to bottom, and understands
every sentence. They do not need to open another file, except one the text names or links.

## Rules for every text

These are the readme-writing skill's sentence rules, adapted for engineering text.

- **Write complete sentences.** A label in a list or a table may be a phrase. So may the opening of a field's,
  constant's or type's documentation, as [Fields and constants](#fields-and-constants) says. Other explanatory
  text may not.
- **Keep sentences to 30 words or fewer,** and most to 15 to 20. A sentence that needs more holds two ideas.
- **Give each sentence one idea and at most one condition.** Two conditions take two sentences, or a list.
- **Name every subject.** Never write "it", "its", "this" or "that" for something the sentence, or the one
  before it, has not named. When two things could be meant, repeat the noun.
- **Write no compressed asides.** Write ", spread included," as "including the spread". Turn a parenthesis
  that defines a term into a sentence of its own.
- **Use a colon only to introduce a list, a table, a code block or a quoted example.** Never use a colon to
  join two halves of a sentence.
- **Never chain facts.** Three facts joined by "and … so …" or "which … whose …" are three sentences.
- **Put context first, then the rule, then its consequence.** In code, that means the reason before the
  mechanism.
- **Write formally.** Write "does not" and "cannot", never a contraction. Never write "we" or "I".
- **Introduce each identifier in a sentence.** Keep the identifier in backticks, and say what it is the
  first time it appears: "Each quote's deadline is stored in `not_after`."
- **Never compress to save space or lines.** A short text says less. It does not squeeze the same content
  into fewer words.

### Words to use

The engine's code and its agent index use a shorthand that a newcomer does not know. Use the plain or
standard term instead. Keep the code's own nouns, such as node, sequencer, engine, unit, leaf and root, and
define each once where its module or crate is documented.

| Instead of | Write |
|---|---|
| names, as in "the parameters name a grid" | sets, specifies, contains or identifies, whichever is meant |
| holds a market | has a position in a market |
| at its marks | valued at mark prices |
| in force | current, or that applies |
| kept, keeps (a value) | stored, stores |
| bound, as a noun | limit, maximum or minimum |
| refused, refuses | rejected, rejects |
| takes, for an input | accepts, receives or reads |
| moves on | advances |
| walks, a walk | iterates over, processes each; define "walk" once where a module uses the term |
| a close, an add, a flip | closing a position, adding to a position, reversing a position |
| a gain | a profit, or a winning trade |
| the read, as a noun | the endpoint, or the function that reads it |
| stamp | timestamp; `ts` where the code says so |
| sequenced time | the sequencer's timestamps, defined once |
| as X does | in the same way as X; better, state the rule |
| from `V81`, since `V81`, before `V81` | in protocol version `V81` and later; in protocol versions up to `V80` |

## Code comments

A comment says what the code cannot: why the code exists, what must stay true, what a value means and in
what unit, and what happens at the edges. It never restates the code line by line.

### Module documentation

A module's documentation gives the model that a maintainer needs before reading the code. Each language has its
own form of it:

- `//!` at the top of a Rust file;
- the file comment of a TypeScript module;
- the contract-level NatSpec of a Solidity contract;
- the docstring of a Python module;
- the header comment of a shell script.

1. **The first sentence says what the module is responsible for.** Rustdoc shows that sentence as the
   module's summary.
2. **A short paragraph then says why the module exists.** It names the problem the module solves.
3. **The next paragraphs say how the module works.** They give the rules and the mechanism, and define each
   term. Use `# Headings` for separate topics and lists for cases.
4. **A sentence names the protocol versions the rules apply to,** where that matters, as a plain fact.
5. **The documentation ends with what the module does not do,** and names the module that does it. A test
   module's documentation says what its tests check, and needs no such paragraph.

Most module documentation runs to 10 to 40 lines. Past about 60 lines, it is documenting several modules,
or it holds operator or client detail that belongs in a runbook or under `docs/`.

### Function, method and type documentation

1. **The first sentence says what the item returns or does,** starting with a verb: "Returns the markets
   whose weekend boundary is at `at`." A predicate starts "Returns whether".
2. **Then one sentence for each condition, edge case and special result,** such as `None`, an empty
   collection, zero or a panic.
3. **Then the reason,** when the reason is not obvious from the code.
4. **Keep each repository's error form exactly:** the summary, then `Error cases:`, then one item per case.

A function's documentation is usually one to four sentences. A type's documentation says what one value of
the type represents. It may open with a noun phrase, by the rule in
[Fields and constants](#fields-and-constants).

### Fields and constants

- **A field's, a constant's or a type's documentation may open with a noun phrase.** The phrase says what one
  value represents and ends with a full stop: "The equity an account needs to keep a position through a
  market's weekend gap." Everything after the phrase is complete sentences.
- **A field's documentation** says what the value represents, its unit, its special values, and when it
  changes.
- **A constant's documentation** says what it limits or sets, its value in words, and why it has that value.
  "The weekend margin applies from two hours before a weekend gap starts."

### Inline comments

An inline comment explains why a step is there, or a fact that the next lines rely on. It is one or more
complete sentences. A safety argument, such as why an unchecked block cannot overflow, keeps every step, one
step to a sentence.

### Tests

A test's name or its documentation says the scenario and the behaviour it proves. A long test may comment
each stage. Helpers are documented as functions are.

### Protocol versions

The engine's rules are versioned, because old logs must replay under the rules they were written under. A
maintainer therefore needs to know which versions a rule applies to. State it as a fact about logs, in a
sentence of its own or as the last clause of one:

- "This is the rule in protocol versions up to `V80`."
- "In protocol version `V112` and later, a market in a pre-open window is also skipped."

Never write "from", "since", "before" or "until" a version, which reads as history. Never open a sentence
with a version and then chain its conditions.

### What never to compress

These carry the meaning, so they always get their own clause or sentence:

- conditions: when, while, unless, until and only if;
- units and scales: milliseconds, basis points, base units and decimal places;
- rounding: its direction, and whom it favours;
- order: what happens first, and what a step reads before or after another;
- trust: which input the host or a client controls, and what bounds it;
- failure: what happens on an error, on `None`, on an empty input and on a panic;
- limits, with their values;
- special values, such as the zero address, `None` and a frontier;
- the reason for an unusual choice.

### What never goes in a comment

- **History,** such as "now", "no longer", "previously" or "was". A comment describes the code as it is.
- **Issue and pull request numbers,** except in a `TODO` that names the issue tracking missing work, or where
  a rule requires the number.
- **Decision dates and owners.** State the fact. Where a value comes from a study or a decision record, name
  the file that holds it.
- **Session shorthand,** such as finding numbers, review rounds, feature labels or draft names.
- **A double-quoted path in a Rust comment.** `scripts/ci-areas-test.py` reads double-quoted paths as files
  that a crate reads. Use backticks.
- **In the console repository, the name of a price source.** Its `src/price-source-names.test.ts` reads
  comments too.

### Before and after

From `crates/core/src/weekend/mod.rs`:

> **Before:** Weekend margins, from `V60`.
>
> A market may carry a weekend margin (`MarketSpec::weekend_margin_bps`): a rate each of its margin bands
> charges at least over its weekend gap, any closure of at least `WEEKEND_GAP_MS` by its calendar, so a
> position held across the gap at the market's own leverage cannot take the gap's jump at the house's
> expense.
>
> **After:** This module sets weekend margins, a minimum margin rate for positions held while a market is shut
> for a long time. Not every market has a weekend margin. Weekend margins apply in protocol version `V60` and
> later.
>
> A market's price can jump between its close and its reopening. A position held through a long closure at
> the market's own leverage could then lose more than its margin, and the house would take the loss. A
> weekend margin prevents this. It is a minimum rate, `MarketSpec::weekend_margin_bps`, that each of the
> market's margin bands charges during the closure.
>
> A weekend gap is any closure in the market's calendar that lasts at least `WEEKEND_GAP_MS`.

From the same file, a function with four reasons for one result:

> **Before:** … or `None` when the equity meets the requirement, read at the tier discount `discount_bps`
> (`gap_margin`), or no position in `closing` can be valued: one in a market never marked, with no FX mark
> to convert at, blocked by a failed split, or from `V112` in a pre-open window at `at`, where nothing fills
> (`Engine::in_window_at`). The rule before `V81`, and from it while no grid applies.
>
> **After:** The requirement uses the tier discount `discount_bps` that `gap_margin` gives. Returns `None` when
> the equity meets the requirement. Also returns `None` when no position in `closing` can be valued. A position
> cannot be valued when its market:
>
> - has never been marked;
> - has no FX mark at which to convert its profit or loss;
> - is blocked by a failed split;
> - is in a pre-open window at `at`, where nothing fills (`Engine::in_window_at`), in protocol version `V112`
>   and later.
>
> This is the rule in protocol versions up to `V80`. In `V81` and later, it is the rule while no offset
> grid applies.

From `crates/node/src/feeds/venue/delay.rs`, a security argument:

> **Before:** It cannot do that to a ping. A TLS stream is ordered and the host cannot forge inside it, so
> the pong answering a ping sent at `t` arrives only after every frame the venue sent before answering, all
> of them sent before `t` included.
>
> **After:** The host cannot do the same to a ping. A TLS stream is ordered, and the host cannot forge data
> inside it. Suppose the feed sends a ping at time `t`. The venue's pong arrives only after every frame the
> venue sent before answering, and those include every frame it sent before `t`.

From `contracts/src/MonkeyMinter.sol`:

> **Before:** `@notice` The timelock names the vault. It moves it to another only once the guardian has
> retired the current vault's signer, from which point that vault's roots claim nothing.
>
> **After:** `@notice` The timelock chooses the vault. It can move minting to another vault only after the
> guardian has retired the current vault's signer. From then on, no root of the old vault can be used to
> claim.

From the console repository's `src/lib/holding-fee.ts`:

> **Before:** The open time after a fill takes a position of `before` units, opened at `openedAt`, to `after`
> units at `now`, under a curve whose last hold is `curveEnd` (`opened_after`): none once flat; now for an
> opening or a flip; for an add, the size-weighted average of now and the open time raised to no earlier
> than `now - curveEnd`, rounded towards now; and the open time as it was for a reduction.
>
> **After:** Returns a position's opening time after a fill. The engine's `opened_after` computes the same value.
>
> Before the fill, the position holds `before` units, opened at `openedAt`. The fill at `now` takes the
> position to `after` units, under a curve whose last holding time is `curveEnd`. The result depends on the
> fill:
>
> - When the fill leaves the position flat, there is no opening time.
> - When the fill opens a position or reverses one, the opening time is `now`.
> - When the fill adds to the position, the opening time is the size-weighted average of `now` and the old
>   opening time, rounded towards `now`. The old opening time counts as no earlier than `now - curveEnd`.
> - When the fill reduces the position, the opening time is unchanged.

## Issues and issue comments

An issue is read by someone deciding whether to take it on, often weeks after it was written. It carries
the context it needs.

1. **The title** is `[scopes] Imperative description`, at most 72 characters, in plain words. It states the
   outcome, such as "[core] Omit the entries a micro-step does not read from its witness".
2. **The first paragraph** states the problem and its consequence: what goes wrong, for whom, and how badly.
   A reader who stops there knows why the issue exists.
3. **Background** defines each term a newcomer would not know, or links where it is defined.
4. **What to build,** or **Fix** for a bug, lists the work. Each item is one or more complete sentences.
5. **Acceptance** lists checkable statements, each with its numbers and units.
6. **Related** names other issues, each with a few words on what it is: "#2239 (the guest's cycle budget)".
   When another issue blocks this one, this issue's body also carries a `Blocked by #<n>` line that names the
   blocker, as `agent-plan-feature` requires.

A feature issue keeps the sections `agent-plan-feature` requires, and a review-loop bug keeps the format
`agent-code-review` requires. A decision or evidence issue keeps the `Decision: …` or `Evidence: …` title that
`agent-plan-feature` gives it. All of them are written in this standard's prose.

- **A decision** names who made it and when, and says why. For example: "The owner decided on 2026-12-28
  that the guest's proving cost must not grow faster than linearly with the size of the state." Never write
  "the coordinator" or "the budget agent" without saying who or what that is.
- **A measurement** says what was measured, on what, with which settings, and when.
- **An issue comment** leads with its point. A status comment says what changed and what comes next. A
  decision comment states the decision and who made it.

From issue #2264:

> **Before:** Reads: every read of a counted set goes through a recorded, refusing accessor. A unit that
> walks or counts a set needs the whole set, checked against its count leaf. A unit that reads one entry
> needs that entry or its proven absence.
>
> **After:** Recorded reads. A counted set is a collection, such as an account's resting orders, whose size
> the state commits in a count leaf. Every read of a counted set must go through an accessor that records
> the read and rejects an entry that the witness left out.
>
> - A unit that iterates over a set, or counts it, needs the whole set, checked against the set's count
>   leaf.
> - A unit that reads one entry needs only that entry, or a proof that the entry is absent.

## Pull request descriptions

The description becomes the squashed commit's message, so a maintainer reads it in `git log` a year later.
Keep `agent-create-pr`'s format: a title, an overview, bullets and the issue line.

- **The overview** is one to three short paragraphs. It states the problem, why it matters, and the
  approach, in the present tense. It never says "now" or "this PR". "This change" is fine.
- **Each bullet** is one logical change, in one to four complete sentences. It leads with the behaviour and
  then names the module or file. A bullet with several cases nests them as a list.
- **A term the reader may not know** is defined in the sentence where it first matters.
- **Every number has its unit,** and a measurement says where it was taken.
- **Configuration, secrets, deploy order and manual steps** each get their own bullet, as `agent-create-pr`
  already requires.

From pull request #2244:

> **Before:** Each connection now has a stamp margin: a quote stamped more than the margin before the newest
> answered ping went out, by the trading server's clock, is dropped, the connection ends with the quotes
> queued behind it, and it reconnects with none queued.
>
> **After:** This change gives each connection a margin, `stamp_margin`, for how old a quote's timestamp may
> be. The trading server compares each quote's timestamp with the time, on its own clock, at which the newest
> answered ping was sent. A quote timestamped more than the margin before that time is dropped. The connection
> then ends, discarding the quotes queued behind that quote, and it reconnects with none queued.

## Commit messages

- **The subject** is `[scopes] Imperative subject`, at most 72 characters, with no full stop. It states what
  the commit changes, in plain words.
- **The body of a branch commit,** where there is one, is `-` bullets. Each bullet is a complete sentence that
  starts with a verb.
- **A squashed commit** takes its subject and body from the pull request. Its body therefore follows the pull
  request section above and `agent-create-pr`'s Body section, not the branch commits' rule.

From pull request #2237, whose subject runs past the 72-character limit and uses "resolve" as a noun:

> **Before:** [node] Wait for the binary volatility worker's resolve instead of its timing
>
> **After:** [node] Poll for each alert in the volatility worker's dev scenario

The change makes the worker's dev scenario poll for each alert's key, for up to 60 s. The scenario slept for
600 ms before. The new subject says what the scenario does in 66 characters.

## Review comments and replies

- A finding's `Issue` and `Suggested fix` fields are complete sentences, at most three each.
- A reply is one or two complete sentences: what was done, and why, or why not.
- Neither restates the comment it answers, and neither carries a severity tag outside the finding's fields.

## The agent index

The agent index, `agents/AGENTS.md`, tells an engineer or an agent where things are and which rule to load.
It is not a second copy of the module documentation.

- **A Structure entry** says what the directory is for, the conventions that span it, and where its detail
  is. A crate's entry points to the crate's README and its Layout table rather than repeating them.
- **A Structure entry states no rule, limit or protocol version.** Those belong in the module documentation of
  the code that implements them. The index names the module.
- **An entry stays under about 40 lines.** Past that, it is documenting modules.
- **The Commands section** gives each command with one sentence on what it does and one on what it needs.
- **The index carries no issue numbers and no history.**
- **A change that adds a module** adds a line to the index only if the entry's table or list of areas
  changes. The module's own documentation says what it does.

From the `crates/wire/` entry:

> **Before:** `verify_pq` and `verify_ecdsa` each half alone, for a protocol that checks the other apart or
> binds no ML-DSA key; a crate-private `PqVerifier` seam lets the property test show an always-true ML-DSA
> check cannot pass an invalid ECDSA half.
>
> **After:** `verify_pq` and `verify_ecdsa` each check one half alone. They serve a protocol that checks the
> other half separately, or that binds no ML-DSA key. A crate-private seam, `PqVerifier`, lets the property
> test show that an ML-DSA check that always passes still cannot accept an invalid ECDSA half.

## How a breach is graded

In a review, a passage that a change adds or edits in any text this standard covers, and that breaks it,
is a Medium finding. That is the same grade a breach on a public page gets. A writing finding is fixed in
the pull request at any review round, and is never filed as an issue. In a rewrite of existing comments, the one
exception is a constant whose reason no record holds. It goes to an issue under rule 6 of
[code-comments](code-comments.md#rewriting-existing-comments). A comment edit in a contract whose code
hash is pinned, or in a file that such a contract imports, moves the pin in the same pull request.
[agent-code-review](../skills/agent-code-review/SKILL.md#the-review-loop) says how such a fix is checked. A fact,
figure, limit or condition that a rewrite drops or changes in meaning is at least High.

The rest of a file, issue or index entry that a change only touches is not a finding against it. A file
not yet rewritten waits for its own rewrite.
