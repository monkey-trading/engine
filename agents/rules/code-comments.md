# Code comments

Load before writing or reviewing comments or documentation in code: Rust `//!`, `///` and `//`, Solidity
NatSpec and comments, TypeScript TSDoc and comments, and shell, Python and TOML comments.

**Rule**: A comment says what the code cannot, in complete sentences that a maintainer new to the code
understands on one reading. Brief means saying less, never compressing.

- Every sentence follows [plain-writing](plain-writing.md).
- A module's documentation says what the module is responsible for, why it exists, how it works, and what it
  leaves to other modules. Where it matters, the documentation also names the protocol versions that its rules
  apply to.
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
