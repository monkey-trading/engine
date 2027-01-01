# Code comments

Load before writing or reviewing comments or documentation in code: Rust `//!`, `///` and `//`, Solidity
NatSpec and comments, TypeScript TSDoc and comments, and shell, Python and TOML comments.

**Rule**: A comment says what the code cannot, in complete sentences that a maintainer new to the code
understands on one reading. Brief means saying less, never compressing.

- Every sentence follows [plain-writing](plain-writing.md).
- A module's documentation says what the module is responsible for, why it exists, how it works, and what it
  leaves to other modules. A test module's documentation says what its tests check, and needs no closing paragraph
  on what it leaves to other modules. Where it matters, the documentation also names the protocol versions that its
  rules apply to.
- A function's documentation starts with what it returns or does. One sentence follows for each condition or
  edge case, then the reason when the code cannot show it.
- A field's documentation says what the value represents, its unit and its special values. A constant's
  also says why it has its value. A field's, constant's or type's documentation may open with a noun phrase,
  by plain-writing's [Fields and constants](plain-writing.md#fields-and-constants) rule.
- An inline comment says why a step is there, or what the next lines rely on. It never restates the code.
- Conditions, units, rounding, order, trust, failure behaviour, limits, special values and the reason for an
  unusual choice each get their own clause or sentence.
- A comment carries no history, no issue number, no decision date and no session shorthand. A `TODO` may
  name the issue that tracks the missing work.
- Never shorten a comment to keep a file under its line cap.

Language conventions live in the rust-implementation and smart-contract-solidity-implementation skills.

## Rewriting existing comments

A change that rewrites comments already in the tree, and leaves the code as it is, also follows these rules.

1. Treat each claim in the original comment as unchecked. Read the code that the claim describes, and correct the
   claim where the code does something else. Many existing comments are wrong.
2. Keep the original's loose word where the code does not settle it. Write "only", "every", "unchanged", "at most"
   or a number only after reading the code path that makes it true.
3. Write each closing "does not" paragraph by hand, and each list of outcomes, `None` results or error cases. Before
   writing one, read the branches and callers that the paragraph or list covers. A script may find where one is
   missing, but it never writes one.
4. A fix for a review finding is a rewrite too. Check it against the code before pushing it, including the code's
   failure paths.
5. Split a directory's rewrite into changes that each rewrite the comments of at most 20 files. A reviewer reads a
   small change completely. In a large change, a file can pass several rounds of review without being read closely.
6. Never invent a reason for a value. When nothing records why a constant has its value, list it in an issue. File
   one issue for each area that holds such constants.
7. When a fix of a claim fails review, remove the claim rather than sharpen it. Say what the code or the test does.
   When the test compares values, name the fields that it compares. The code stays the full account of the rest.
8. A rewrite of this kind gets three full review rounds. After them, a comment that a round flags as High has its
   claim deleted, not rewritten, and the change's description lists each deletion. The loop ends on a round that
   accepts no Critical finding and no High other than such deletions. That round's Mediums that break neither
   plain-writing nor readme-writing go to `bug` issues. A change to code has no such limit.
   Run clippy on a rewrite of this kind before it is handed over. Rustfmt and `scripts/check-comment-only.py` do not
   check doc lints such as `doc_lazy_continuation`.
