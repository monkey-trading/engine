#!/usr/bin/env python3
"""Proves, file by file, that a change alters only comments.

    python3 -I scripts/check-comment-only.py <base> [<head>]
    python3 -I scripts/check-comment-only.py --base <base> --head <head> --list <paths> --prove <out>

The first form checks every file that changed between `<base>` and `<head>`, which defaults to `HEAD`. It compares
each file at the commit where the two meet with the file at `<head>`. It prints one verdict for each file, and a
note for each thing a changed comment feeds. It exits 0 when every changed file changes only comments, 1 when one
does not, and 2 when git cannot read the change.

The second form is the one `ci.yaml`'s `changes` step runs. It reads the changed paths from `<paths>`, one path per
line, and writes the paths it proves to `<out>`, one path per line. It exits 0 even when it proves none, so that an
unproven path runs its usual jobs. `scripts/ci-areas.py` reads `<out>` to run a short set of jobs for each proven
path.

A file is proven when its code is the same with its comments taken away. Each kind of file has its own test:

- Rust: the two files' token streams are equal once comments and `#[doc = "…"]` attributes with a literal value are
  removed. Doc comments are such attributes to the compiler. The code blocks inside doc comments must also be equal,
  because `cargo test --doc` compiles them. That covers blocks fenced by backticks or tildes and indented blocks, but
  not `text`, `txt` or `plain` blocks. A block may sit inside a block quote or a list item. A changed doc attribute
  must hold no code block.
- Solidity: the two files' token streams are equal once comments are removed.
- In Rust and Solidity, the token streams also record where whitespace or a comment separates two tokens. A change
  that splits or joins an operator, such as `a && b` against `a & &b`, therefore differs.
- Python: the two syntax trees are equal once each module, class and function docstring is removed. A file that reads
  `__doc__` is proven only when its docstrings are unchanged too, because it shows them as help text. A file's
  encoding declaration must also stay the same.
- Shell: bash parses each file as the body of a function and prints that function back. Bash leaves comments out of
  what it prints and keeps here-documents, so the two printouts must be equal. A script that reads its own text, such
  as one that prints its header as a usage message, is not proven. Any change to its text can change what it prints.
- TOML: the two parsed documents are equal, with each value of the same type. Each `OWNER` or `REPLACE` marker stays on
  the line of the value it marks.

Any other kind of file is not proven. In every kind, a comment that a tool reads must stay byte for byte. Such
comments are a shebang, an `SPDX-License-Identifier` line, and the directives that `DIRECTIVE` lists. A file that a
Rust source includes with `include_str!` or `include_bytes!` is not proven, because a test may assert on its comments.
The same holds for a file whose path a Rust source names in a string, because a test can read it at run time. Neither
is a file that `COMPARED_AS_TEXT` lists, which a job compares with a generator's output. A file added, removed or
renamed is not proven. A file whose mode changed, such as one made executable, is not proven either.

The script reads TOML with `tomllib`, so it needs Python 3.11 or later.
"""

import ast
import functools
import io
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tokenize
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

# Comments that a tool reads, kept byte for byte: forge's per-test configuration and formatter switches, Solidity
# linters, Python and shell linters, and licence identifiers.
DIRECTIVE = re.compile(
    r"forge-config:|forgefmt:|solhint-|slither-|@custom:|SPDX-License-Identifier|shellcheck|noqa|type:\s*ignore"
    r"|fmt:\s*(?:off|on|skip)|pragma:|eslint-|@ts-|prettier-"
)
# The markers of a value still to set. `scripts/release-files.py` rejects a release tag while one is left. A change
# keeps each marker on the line of the value it marks, though the text after one may change.
MARKERS = re.compile(r"# (?:OWNER|REPLACE)")
# Clippy reads only that a safety comment is there, so its text may change and its marker may not.
SAFETY = "SAFETY:"
# The directories that hold Rust sources, which `included_paths` reads.
RUST_DIRS = ("crates", "guest", "contracts/sp1-vectors", "research")
# Contracts whose code hash something pins, and what pins it.
PINNED = {
    "contracts/src/SubAccount.sol": "test/fixtures/sub_account_code.json and the release configurations",
    "contracts/src/SubAccountFactory.sol": "test/fixtures/sub_account_code.json and the release configurations",
    "contracts/src/ExitVerifier.sol": "EXIT_VERIFIER_BLUEPRINT_CODEHASH in contracts/src/Vault.sol",
    "contracts/src/StateTree.sol": "EXIT_VERIFIER_BLUEPRINT_CODEHASH in contracts/src/Vault.sol",
}
# The paths that a job compares as text, including their comments, and the reason for each.
COMPARED_AS_TEXT = (
    ("contracts/src/sp1/generated/",
     "the `dev-stark-verifier` job compares it byte for byte with the SP1 generator's output, including comments"),
)
CLAP = re.compile(r"derive\([^)]*\b(?:Parser|Args|Subcommand|ValueEnum)\b")
INCLUDE = re.compile(r'include_(?:str|bytes)!\(\s*"([^"]+)"\s*\)')
# A repository path in a Rust string, such as "ops/runbooks/production-node.toml" or "/../../config/dev.toml". The
# captured path leaves out any leading `../`, `./` or `/`.
NAMED_PATH = re.compile(r'"(?:\.\./|\./|/)*([\w.-]+(?:/[\w.-]+)+\.(?:toml|sh|py|sol|rs))"')
# A `#[path]` attribute, whose string names a module that the compiler reads as code, not as text.
MODULE_PATH = re.compile(r'#\[path\s*=\s*"[^"]*"\s*\]')


class Unproven(Exception):
    """The reason a file is not proven to change only comments."""


# ── Rust ──

RUST_TOKEN = re.compile(
    r"""(?P<space>\s+)
    |(?P<line>//[^\n]*)
    |(?P<block>/\*)
    |(?P<raw>(?<![\w])[bc]?r(?P<hashes>\#*)")
    |(?P<string>(?<![\w])[bc]?"(?:\\.|[^"\\])*")
    |(?P<char>(?<![\w])b?'(?:\\(?:u\{[0-9a-fA-F_]*\}|x[0-9a-fA-F]{2}|.)|[^'\\\n])')
    |(?P<lifetime>'[A-Za-z_]\w*)
    |(?P<word>\w+)
    |(?P<punct>.)""",
    re.VERBOSE | re.DOTALL,
)


def rust_lex(text):
    """Returns the Rust file's code tokens and its comments' text, in order. The tokens are the pair that
    `strip_doc_attributes` returns: the tokens without doc attributes, and those attributes' literals.

    Error cases:
    - a block comment or raw string that never closes
    """
    tokens, comments, i, gap = [], [], 0, False
    while i < len(text):
        match = RUST_TOKEN.match(text, i)
        kind = match.lastgroup if match.lastgroup != "hashes" else "raw"
        if kind == "space":
            i, gap = match.end(), True
        elif kind == "line":
            comments.append(match.group())
            i, gap = match.end(), True
        elif kind == "block":
            end, depth, j = None, 1, i + 2
            while j < len(text):
                if text.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif text.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                    if depth == 0:
                        end = j
                        break
                else:
                    j += 1
            if end is None:
                raise Unproven("a block comment never closes")
            comments.append(text[i:end])
            i, gap = end, True
        elif match.group("raw") is not None:
            close = '"' + match.group("hashes")
            end = text.find(close, match.end())
            if end < 0:
                raise Unproven("a raw string never closes")
            tokens.append(("string", text[i:end + len(close)], gap))
            i, gap = end + len(close), False
        else:
            tokens.append((kind, match.group(), gap))
            i, gap = match.end(), False
    return strip_doc_attributes(tokens), comments


def strip_doc_attributes(tokens):
    """Returns the tokens without each `#[doc = <literal>]` and `#![doc = <literal>]`, and the literals those
    attributes held. The compiler turns each doc comment into such an attribute, so the attributes are removed too.

    Each token is a (kind, text, gap) triple, where `gap` says whether whitespace or a comment separates it from the
    token before. The token after a removed attribute counts as separated, as it would be after a doc comment.
    """
    out, literals, i, separate = [], [], 0, False
    while i < len(tokens):
        j = i + 1
        if tokens[i][:2] == ("punct", "#") and j < len(tokens) and tokens[j][:2] == ("punct", "!"):
            j += 1
        shape = [("punct", "["), ("word", "doc"), ("punct", "=")]
        if tokens[i][:2] == ("punct", "#") and [token[:2] for token in tokens[j:j + 3]] == shape \
                and j + 4 < len(tokens) and tokens[j + 3][0] == "string" and tokens[j + 4][:2] == ("punct", "]"):
            literals.append(tokens[j + 3][1])
            i, separate = j + 5, True
            continue
        kind, text, gap = tokens[i]
        out.append((kind, text, gap or separate))
        i, separate = i + 1, False
    return out, literals


FENCE = re.compile(r"^(`{3,}|~{3,})(.*)$")
# The marker that opens a Markdown list item, such as `- ` or `1. `.
LIST_MARKER = re.compile(r"^(?:[-*+]|\d+[.)])\s+")
# A block quote's marker and the one space after it, which follow spaces and any list item markers. Rustdoc removes the
# comment's common indentation before it reads Markdown, so the spaces before a marker cannot be told from a quote
# inside an indented list item, and any number of them is read as a quote.
QUOTE_MARKER = re.compile(r"^ *(?:(?:[-*+]|\d+[.)])[ \t]+)*>[ ]?")
# A fence that follows only spaces, tabs, quote markers or list markers.
FENCE_AFTER_MARKERS = re.compile(r"^[\s>*+\-\d.)]*(?:`{3}|~{3})")
# A code block inside a `#[doc = "…"]` literal once its escapes are decoded: a fence, or a line indented by four
# spaces or a tab. The literal's start counts as a line start, since doc attributes are joined by line breaks.
CODE_IN_LITERAL = re.compile(r"```|~~~|(?:^|[\n\r])(?: {4}|\t)")
# One escape in a string literal, after its backslash: a character, a byte or a Unicode escape, or a line continuation.
ESCAPE = re.compile(r"""x([0-9a-fA-F]{2})|u\{([0-9a-fA-F_]{1,11})\}|([nrt0\\'"])|\r?\n\s*""")
ESCAPED = {"n": "\n", "r": "\r", "t": "\t", "0": "\0", "\\": "\\", "'": "'", '"': '"'}


def decode_literal(literal):
    """Returns the text that a string literal holds once its escapes are decoded, as rustc decodes a doc attribute's.

    Error cases:
    - the literal is not a string, or holds an escape that is not valid in one
    """
    raw = re.fullmatch(r'r(#*)"(.*)"\1', literal, re.DOTALL)
    if raw:
        return raw.group(2)
    if not (literal.startswith('"') and literal.endswith('"') and len(literal) >= 2):
        raise Unproven("a `#[doc = …]` literal is of a kind that the checker cannot decode")
    body, out, i = literal[1:-1], [], 0
    while i < len(body):
        if body[i] != "\\":
            out.append(body[i])
            i += 1
            continue
        escape = ESCAPE.match(body, i + 1)
        if escape is None:
            raise Unproven("a `#[doc = \"…\"]` literal holds an escape that the checker cannot decode")
        hex_byte, unicode_digits, simple = escape.groups()
        if hex_byte is not None:
            if int(hex_byte, 16) > 0x7F:
                raise Unproven("a `#[doc = \"…\"]` literal holds an `\\x` escape above 0x7F")
            out.append(chr(int(hex_byte, 16)))
        elif unicode_digits is not None:
            try:
                out.append(chr(int(unicode_digits.replace("_", ""), 16)))
            except (ValueError, OverflowError):
                raise Unproven("a `#[doc = \"…\"]` literal holds a `\\u{…}` escape that is no character") from None
        elif simple is not None:
            out.append(ESCAPED[simple])
        i = escape.end()
    return "".join(out)


def doc_code_blocks(comments):
    """Returns the code blocks of the doc comments as compiled doctests see them, other than `text`, `txt` and
    `plain` blocks. A block is fenced by three or more backticks or tildes, or is indented by four spaces. It may sit
    at the top level, inside a block quote or after a list item's marker.

    Error cases:
    - a fenced block never closes
    """
    lines = []
    for comment in comments:
        if comment.startswith(("///", "//!")) and not comment.startswith("////"):
            lines.append(comment[3:])
        elif comment.startswith(("/**", "/*!")) and not comment.startswith("/***"):
            lines.extend(re.sub(r"^\s*\*?", "", line) for line in comment[3:-2].splitlines())
    blocks, current, fence, info, quoted = [], None, None, None, 0
    for line in lines:
        # A line indented by four spaces may be indented code, or a quote whose markers follow common indentation.
        # Both are read, so a change inside it is seen either way.
        if current is None and line.removeprefix(" ").startswith("    ") and line.strip():
            blocks.append(("indented", line))
        # A block quote can hold code blocks, so its markers are removed first. Inside a fence only the markers of the
        # quote that held its opening are removed, so a `>` that the code itself starts a line with stays.
        depth = 0
        while QUOTE_MARKER.match(line) and (current is None or depth < quoted):
            line = " " + QUOTE_MARKER.sub("", line, count=1)
            depth += 1
        stripped = line.strip()
        opening = FENCE.match(LIST_MARKER.sub("", stripped, count=1)) if current is None else None
        if current is None and opening:
            fence, info, current, quoted = opening.group(1), opening.group(2).strip(), [], depth
        elif current is not None and stripped.startswith(fence[0] * len(fence)) and not stripped.strip(fence[0]):
            if info not in ("text", "txt", "plain"):
                blocks.append((info, "\n".join(current)))
            current = None
        elif current is not None:
            current.append(line)
        elif line.removeprefix(" ").startswith("    ") and stripped:
            blocks.append(("indented", line))
        elif FENCE_AFTER_MARKERS.match(line):
            raise Unproven("a code fence follows quote or list markers that the checker cannot read")
    if current is not None:
        raise Unproven("a fenced code block in a doc comment never closes")
    return blocks


def check_rust(path, old, new, notes):
    (old_tokens, old_literals), old_comments = rust_lex(old)
    (new_tokens, new_literals), new_comments = rust_lex(new)
    if old_tokens != new_tokens:
        raise Unproven(f"the code differs near {first_difference(old_tokens, new_tokens)}")
    if old_literals != new_literals and any(
            CODE_IN_LITERAL.search(decode_literal(literal)) for literal in old_literals + new_literals):
        raise Unproven("a `#[doc = \"…\"]` attribute changed, and its text may hold a doctest")
    if doc_code_blocks(old_comments) != doc_code_blocks(new_comments):
        raise Unproven("a code block in a doc comment differs, and `cargo test --doc` compiles it")
    check_directives(old_comments, new_comments)
    if old_comments != new_comments:
        if CLAP.search(new):
            notes.append("its doc comments include `clap`'s --help text: keep docs/command-line.md in step")
        if "wasm_bindgen" in new:
            notes.append("its doc comments are copied into the browser verifier's JavaScript, which the console pins")
        if "JsonSchema" in new:
            notes.append("its doc comments become schema descriptions, which only the test-only `bounds` feature builds")


def first_difference(old, new):
    """Returns a note that identifies the first token that differs, and says when only the space before it changed."""
    for index, (a, b) in enumerate(zip(old, new)):
        if a[:2] != b[:2]:
            return f"token {index}: {a[1]!r} became {b[1]!r}"
        if a != b:
            return f"token {index}: the space before {a[1]!r} was added or removed, which can join two operators"
    return f"token {min(len(old), len(new))}: one side ends"


# ── Solidity ──

SOLIDITY_TOKEN = re.compile(
    r"""(?P<space>\s+)
    |(?P<line>//[^\n]*)
    |(?P<block>/\*.*?\*/)
    |(?P<string>"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*')
    |(?P<word>\w+)
    |(?P<punct>.)""",
    re.VERBOSE | re.DOTALL,
)


def solidity_lex(text):
    """Returns the Solidity file's code tokens, as (kind, text, gap) triples, and its comments' text, in order. `gap`
    says whether whitespace or a comment separates a token from the one before, so `a++ + b` and `a + ++b` differ.

    Error cases:
    - a block comment that never closes
    """
    tokens, comments, i, gap = [], [], 0, False
    while i < len(text):
        match = SOLIDITY_TOKEN.match(text, i)
        if text.startswith("/*", i) and match.lastgroup != "block":
            raise Unproven("a block comment never closes")
        if match.lastgroup in ("line", "block"):
            comments.append(match.group())
            gap = True
        elif match.lastgroup == "space":
            gap = True
        else:
            tokens.append((match.lastgroup, match.group(), gap))
            gap = False
        i = match.end()
    return tokens, comments


def check_solidity(path, old, new, notes):
    old_tokens, old_comments = solidity_lex(old)
    new_tokens, new_comments = solidity_lex(new)
    if old_tokens != new_tokens:
        raise Unproven(f"the code differs near {first_difference(old_tokens, new_tokens)}")
    check_directives(old_comments, new_comments)
    notes.append("its comments enter the metadata hash, so the bytecode of it and of every contract importing it changes")
    if path in PINNED:
        notes.append(f"its code hash is pinned by {PINNED[path]}: update the pin in the same change")


# ── Python ──

def without_docstrings(tree):
    for node in ast.walk(tree):
        if isinstance(node, (ast.Module, ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef)) and node.body:
            first = node.body[0]
            if isinstance(first, ast.Expr) and isinstance(first.value, ast.Constant) \
                    and isinstance(first.value.value, str):
                node.body = node.body[1:] or [ast.Pass()]
    return ast.dump(tree)


# A Python file's encoding declaration, on its first or second line, which Python decodes the file by.
CODING = re.compile(r"^[ \t\f]*#.*?coding[:=][ \t]*([-\w.]+)")


def coding_lines(text):
    """Returns the encoding declarations on the file's first two lines."""
    return [line for line in text.splitlines()[:2] if CODING.match(line)]


def check_python(path, old, new, notes):
    if coding_lines(old) != coding_lines(new):
        raise Unproven("its encoding declaration changed, and Python decodes the file by it")
    try:
        old_tree, new_tree = ast.parse(old), ast.parse(new)
    except SyntaxError as error:
        raise Unproven(f"Python cannot parse it: {error.msg}") from error
    if "__doc__" in new and ast.dump(old_tree) != ast.dump(new_tree):
        raise Unproven("it reads `__doc__`, so its docstrings are help text and count as code")
    if without_docstrings(old_tree) != without_docstrings(new_tree):
        raise Unproven("the code differs")
    check_directives(python_comments(old), python_comments(new))


def python_comments(text):
    """Returns every comment in a Python file, including those that follow code on a line."""
    tokens = tokenize.generate_tokens(io.StringIO(text).readline)
    return [token.string for token in tokens if token.type == tokenize.COMMENT]


def hash_comments(text):
    return [line.strip() for line in text.splitlines() if line.lstrip().startswith("#")]


# ── Shell ──

def bash_body(text):
    """Returns bash's printout of `text` parsed as the body of a function, which leaves its comments out.

    Bash first checks the text alone with `-n`, which runs nothing. A text that parses alone cannot close the
    function early, so sourcing the function then runs none of the text.

    Error cases:
    - bash cannot parse the text
    """
    bash = shutil.which("bash") or "/bin/bash"
    with tempfile.TemporaryDirectory() as directory:
        alone = Path(directory) / "alone.sh"
        alone.write_text(text)
        parsed = subprocess.run([bash, "-n", str(alone)], capture_output=True, text=True, timeout=60, env={})
        if parsed.returncode != 0:
            raise Unproven(f"bash cannot parse it: {parsed.stderr.strip()[:200]}")
        script = Path(directory) / "body.sh"
        script.write_text("__comment_only_body__() {\n" + text + "\n}\n")
        result = subprocess.run([bash, "-c", 'source "$1" && declare -f __comment_only_body__', "_", str(script)],
                                capture_output=True, text=True, timeout=60, env={})
    if result.returncode != 0:
        raise Unproven(f"bash cannot parse it: {result.stderr.strip()[:200]}")
    return result.stdout


# A command that reads the script's own text, which can print its comments as usage text.
READS_ITSELF = re.compile(r"\b(?:sed|head|tail|cat|awk|grep)\b[^\n]*(?:\$0\b|\$\{0\}|BASH_SOURCE)")


def check_shell(path, old, new, notes):
    if bash_body(old) != bash_body(new):
        raise Unproven("the code differs")
    if READS_ITSELF.search(old) or READS_ITSELF.search(new):
        raise Unproven("it reads its own text, so a change to its comments or lines can change what it prints")
    check_directives(hash_comments(old), hash_comments(new))


# ── TOML ──

def typed(value):
    """Returns `value` with each scalar paired with its type, so that `1`, `1.0` and `true` compare as different."""
    if isinstance(value, dict):
        return ("table", tuple(sorted((key, typed(item)) for key, item in value.items())))
    if isinstance(value, list):
        return ("array", tuple(typed(item) for item in value))
    return (type(value).__name__, value)


# The configuration files that `scripts/release-files.py` writes into a release, whose attested hash covers them.
RELEASE_CONFIG = re.compile(r"^config/(?:release/[^/]+|benchmark-publishers|production-genesis)\.toml$")


def check_toml(path, old, new, notes):
    try:
        same = typed(tomllib.loads(old)) == typed(tomllib.loads(new))
    except tomllib.TOMLDecodeError as error:
        raise Unproven(f"it is not valid TOML: {error}") from error
    if not same:
        raise Unproven("the parsed values differ")
    check_directives(hash_comments(old), hash_comments(new))
    if RELEASE_CONFIG.match(path):
        notes.append("a release configuration includes it as text, so the attested configuration's hash changes")


# ── Shared ──

CHECKS = {".rs": check_rust, ".sol": check_solidity, ".py": check_python, ".sh": check_shell, ".toml": check_toml}


def check_directives(old_comments, new_comments):
    def directives(comments):
        found = []
        for comment in comments:
            for line in comment.splitlines():
                if DIRECTIVE.search(line) or line.startswith("#!"):
                    found.append(line.strip())
                elif SAFETY in line:
                    found.append(SAFETY)
        return found
    if directives(old_comments) != directives(new_comments):
        raise Unproven("a comment that a tool reads changed")


@functools.cache
def included_paths(root):
    """Returns the files that a Rust source may read as text.

    Those are the files that a Rust source reads with `include_str!` or `include_bytes!`, and the files that a Rust
    source names in a string outside a `#[path]` attribute. A test that names a file can read it with `read_to_string`
    and assert on its comments. A named path is looked up from the repository's root, from the source's crate and from
    the source's directory.
    """
    found = set()
    for top in RUST_DIRS:
        for directory, names, files in os.walk(Path(root) / top):
            names[:] = [name for name in names if name not in ("target", "node_modules", "dependencies")]
            for name in files:
                if name.endswith(".rs"):
                    source = Path(directory) / name
                    text = source.read_text(errors="replace")
                    for target in INCLUDE.findall(text):
                        resolved = os.path.normpath(source.parent / target)
                        found.add(os.path.relpath(resolved, root))
                    bases = {Path(root), crate_of(source, root), source.parent}
                    for named in NAMED_PATH.findall(MODULE_PATH.sub("", text)):
                        for base in bases:
                            if (base / named).is_file():
                                found.add(os.path.relpath(os.path.normpath(base / named), root))
    return found


def crate_of(source, root):
    """Returns the directory of the nearest `Cargo.toml` above `source`, or the repository's root when none is."""
    for directory in Path(source).parents:
        if (directory / "Cargo.toml").is_file() or directory == Path(root):
            return directory
    return Path(root)


def marker_lines(text):
    """Returns, for each line that holds a marker, the code before the line's comment and the marker."""
    found = []
    for line in text.splitlines():
        marker = MARKERS.search(line)
        if marker:
            found.append((line.split("#", 1)[0].strip(), marker.group()))
    return found


def show(revision, path):
    """Returns the file at `revision`, or None when git cannot show it."""
    result = subprocess.run(["git", "show", f"{revision}:{path}"], capture_output=True, cwd=ROOT)
    return result.stdout.decode("utf-8", errors="strict") if result.returncode == 0 else None


def mode(revision, path):
    """Returns the file's mode at `revision`, such as `100755` for an executable, or None when git cannot read it."""
    result = subprocess.run(["git", "ls-tree", revision, "--", path], capture_output=True, text=True, cwd=ROOT)
    return result.stdout.split(" ", 1)[0] if result.returncode == 0 and result.stdout else None


def prove(base, head, path, included):
    """Returns the notes for a path that changes only comments. `included` returns the files Rust sources read as
    text, and is called only for a path both sides of which git can show.

    Error cases:
    - the path is not proven, with the reason
    """
    check = CHECKS.get(Path(path).suffix)
    if check is None:
        raise Unproven("the checker does not read this kind of file")
    try:
        old, new = show(base, path), show(head, path)
    except UnicodeDecodeError as error:
        raise Unproven("it is not UTF-8 text") from error
    if old is None or new is None:
        raise Unproven("it is added, removed or renamed, or git cannot show both sides")
    if path in included():
        raise Unproven("a Rust source reads it as text or names it as a path, and a test may assert on its comments")
    for prefix, reason in COMPARED_AS_TEXT:
        if path.startswith(prefix):
            raise Unproven(reason)
    if mode(base, path) != mode(head, path):
        raise Unproven("its file mode changed")
    if marker_lines(old) != marker_lines(new):
        raise Unproven("an `OWNER` or `REPLACE` marker of a value still to set was added, removed or moved")
    notes = []
    check(path, old, new, notes)
    return notes


def git(*args):
    result = subprocess.run(["git", *args], capture_output=True, text=True, cwd=ROOT)
    if result.returncode != 0:
        raise OSError(f"git {' '.join(args)}: {result.stderr.strip()}")
    return result.stdout


def main(argv):
    if argv[:1] == ["--base"] and len(argv) == 8 and argv[2] == "--head" and argv[4] == "--list" \
            and argv[6] == "--prove":
        base, head, listed, out = argv[1], argv[3], argv[5], argv[7]
        paths = [line for line in Path(listed).read_text().splitlines() if line]
        proven = []
        for path in paths:
            try:
                prove(base, head, path, lambda: included_paths(ROOT))
                proven.append(path)
            except (Unproven, OSError, subprocess.TimeoutExpired):
                pass
        Path(out).write_text("".join(f"{path}\n" for path in proven))
        print(f"check-comment-only: {len(proven)} of {len(paths)} changed paths change only comments")
        return 0
    if len(argv) not in (1, 2) or argv[0].startswith("-"):
        print(__doc__.split("\n\n")[1], file=sys.stderr)
        return 2
    try:
        head = argv[1] if len(argv) == 2 else "HEAD"
        base = git("merge-base", argv[0], head).strip()
        paths = git("diff", "--name-only", "--no-renames", f"{base}...{head}").splitlines()
    except OSError as error:
        print(f"check-comment-only: {error}", file=sys.stderr)
        return 2
    failed = False
    for path in paths:
        try:
            notes = prove(base, head, path, lambda: included_paths(ROOT))
            print(f"comment-only  {path}")
            for note in notes:
                print(f"  note: {note}")
        except (Unproven, subprocess.TimeoutExpired) as error:
            print(f"CHANGED       {path}: {error}")
            failed = True
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
