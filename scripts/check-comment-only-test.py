#!/usr/bin/env python3
"""Tests scripts/check-comment-only.py, the checker that proves a change alters only comments.

    python3 -I scripts/check-comment-only-test.py

The unit tests give the checker pairs of versions of each kind of file. A pair that changes only comments must be
proven. A pair that hides a code change near a comment must not be. The end-to-end tests copy the checker into a
scratch git repository, commit two versions, and run both of its forms there. The tests need Python 3.11 or later,
bash and git.
"""

import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

# Loading the script by its path would otherwise leave its bytecode beside it.
sys.dont_write_bytecode = True
SCRIPT = Path(__file__).resolve().with_name("check-comment-only.py")
spec = importlib.util.spec_from_file_location("check_comment_only", SCRIPT)
checker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(checker)

RUST = textwrap.dedent('''\
    //! A module that adds numbers.

    use std::fmt;

    /// Returns the sum of `a` and `b`.
    pub fn add<'a>(a: u64, b: u64, label: &'a str) -> (u64, char, &'a str) {
        // Adding cannot overflow here.
        let raw = r#"not // a comment"#;
        let quoted = "/* not a comment */";
        (a + b, '"', label) // trailing comment
    }

    #[doc = "An attribute written as code."]
    pub struct Sum;
    ''')

SOLIDITY = textwrap.dedent('''\
    // SPDX-License-Identifier: Apache-2.0
    pragma solidity 0.8.36;

    /// @notice A contract that adds numbers.
    contract Adder {
        /// @notice Returns the sum.
        function add(uint256 a, uint256 b) external pure returns (uint256) {
            // No overflow: the compiler checks it.
            string memory s = "// not a comment";
            return a + b;
        }
    }
    ''')

PYTHON = textwrap.dedent('''\
    """A script that adds numbers."""

    import sys  # noqa: F401


    def add(a, b):
        """Returns the sum."""
        # Adding is enough.
        return a + b
    ''')

SHELL = textwrap.dedent('''\
    #!/usr/bin/env bash
    # Prints a greeting.
    set -euo pipefail
    # Greets the world.
    echo hello \\
      world
    cat <<EOF
    # this line is data
    EOF
    ''')


def swap(text, *pairs):
    """Returns `text` with each (old, new) pair replaced, failing when an old text is not there."""
    for old, new in pairs:
        assert old in text, f"{old!r} is not in the fixture"
        text = text.replace(old, new)
    return text


def proven(check, old, new, path="x"):
    """Returns the notes when `check` proves the pair, and raises `Unproven` otherwise."""
    notes = []
    check(path, old, new, notes)
    return notes


class RustTest(unittest.TestCase):
    def test_a_changed_line_comment_doc_comment_or_doc_attribute_is_proven(self):
        new = swap(RUST, ("A module that adds numbers.", "This module adds two numbers."),
                   ("Returns the sum of `a` and `b`.", "Returns `a` plus `b`. It never overflows."),
                   ("// Adding cannot overflow here.", "// The caller keeps both values small."),
                   ('#[doc = "An attribute written as code."]', '#[doc = "A plainer attribute."]'))
        proven(checker.check_rust, RUST, new)

    def test_a_comment_moved_split_or_removed_is_proven(self):
        new = swap(RUST, ("    // Adding cannot overflow here.\n", ""),
                   ("(a + b, '\"', label) // trailing comment", "// The result.\n    (a + b, '\"', label)"),
                   ("/// Returns the sum of `a` and `b`.", "/// Returns the sum.\n///\n/// It adds `a` and `b`."))
        proven(checker.check_rust, RUST, new)

    def test_one_character_of_code_is_not_proven(self):
        for old, new in [("a + b", "a - b"), ("u64, b", "u32, b"), ("'\"'", "'x'"), ("pub struct", "struct")]:
            with self.subTest(change=new):
                with self.assertRaises(checker.Unproven):
                    proven(checker.check_rust, RUST, swap(RUST, (old, new)))

    def test_a_change_inside_a_string_that_looks_like_a_comment_is_not_proven(self):
        for old, new in [("not // a comment", "not // the comment"), ("/* not a comment */", "/* a change */")]:
            with self.subTest(change=new):
                with self.assertRaises(checker.Unproven):
                    proven(checker.check_rust, RUST, swap(RUST, (old, new)))

    def test_code_turned_into_a_comment_is_not_proven(self):
        new = RUST.replace("pub struct Sum;", "// pub struct Sum;")
        self.assertNotEqual(new, RUST)
        with self.assertRaises(checker.Unproven):
            proven(checker.check_rust, RUST, new)

    def test_nested_block_comments_count_their_depth(self):
        old = "/* outer /* inner */ still a comment */\nfn f() {}\n"
        proven(checker.check_rust, old, "/* rewritten /* inner */ still a comment */\nfn f() {}\n")
        with self.assertRaises(checker.Unproven):
            proven(checker.check_rust, old, "/* outer /* inner */ still a comment */\nfn g() {}\n")
        with self.assertRaises(checker.Unproven):
            proven(checker.check_rust, old, "/* never closed\nfn f() {}\n")

    def test_a_changed_doctest_is_not_proven_and_a_changed_text_block_is(self):
        old = "/// Example:\n///\n/// ```\n/// assert_eq!(1, 1);\n/// ```\nfn f() {}\n"
        with self.assertRaises(checker.Unproven):
            proven(checker.check_rust, old, old.replace("assert_eq!(1, 1)", "assert_eq!(1, 2)"))
        text = swap(old, ("/// ```\n/// assert", "/// ```text\n/// assert"))
        proven(checker.check_rust, text, swap(text, ("assert_eq!(1, 1)", "any words at all")))

    def test_a_changed_doctest_in_every_block_form_is_not_proven(self):
        tilde = "/// ~~~\n/// assert_eq!(1, 1);\n/// ~~~\nfn f() {}\n"
        indented = "/// Example:\n///\n///     assert_eq!(1, 1);\nfn f() {}\n"
        attribute = '#[doc = "```\\nassert_eq!(1, 1);\\n```"]\nfn f() {}\n'
        for old in (tilde, indented, attribute):
            with self.subTest(old=old), self.assertRaises(checker.Unproven):
                proven(checker.check_rust, old, swap(old, ("assert_eq!(1, 1)", "assert_eq!(1, 2)")))
        unclosed = "/// ```\n/// assert_eq!(1, 1);\nfn f() {}\n"
        with self.assertRaises(checker.Unproven):
            proven(checker.check_rust, unclosed, swap(unclosed, ("assert_eq!(1, 1)", "assert_eq!(1, 2)")))

    def test_a_changed_doctest_in_an_escaped_doc_attribute_is_not_proven(self):
        for fence in ("\\x60\\x60\\x60", "\\u{60}\\u{60}\\u{60}", "\\u{0060}``\\x60", "~~~"):
            old = f'#[doc = "{fence}\\nassert!(true);\\n{fence}"]\nfn f() {{}}\n'
            with self.subTest(fence=fence), self.assertRaises(checker.Unproven):
                proven(checker.check_rust, old, swap(old, ("assert!(true)", "assert!(false)")))
        added = 'fn f() {}\n'
        with self.assertRaises(checker.Unproven):
            proven(checker.check_rust, added, '#[doc = "\\x60\\x60\\x60\\nassert!(false);\\n\\x60\\x60\\x60"]\n' + added)
        raw = '#[doc = r"```\nassert!(true);\n```"]\nfn f() {}\n'
        with self.assertRaises(checker.Unproven):
            proven(checker.check_rust, raw, swap(raw, ("assert!(true)", "assert!(false)")))

    def test_a_changed_indented_doctest_in_a_doc_attribute_is_not_proven(self):
        for literal in ("a\\n\\n\\tassert!(true);", "a\\r\\r    assert!(true);", "    assert!(true);", "a\\r\\n\\r\\n    assert!(true);"):
            old = f'#[doc = ""]\n#[doc = "{literal}"]\nfn f() {{}}\n'
            with self.subTest(literal=literal), self.assertRaises(checker.Unproven):
                proven(checker.check_rust, old, swap(old, ("assert!(true)", "assert!(false)")))

    def test_an_escaped_backslash_or_a_line_continuation_is_decoded_as_rust_does(self):
        old = '#[doc = "A literal \\\\x60 and a continued \\\n        line."]\nfn f() {}\n'
        proven(checker.check_rust, old, swap(old, ("A literal", "The literal")))
        fenced = '#[doc = "\\\n    ```\\nassert!(true);\\n```"]\nfn f() {}\n'
        with self.assertRaises(checker.Unproven):
            proven(checker.check_rust, fenced, swap(fenced, ("assert!(true)", "assert!(false)")))

    def test_a_doc_attribute_that_holds_no_code_or_cannot_be_decoded(self):
        old = '#[doc = "A plain \\u{60}word\\u{60} and a \\"quote\\"."]\nfn f() {}\n'
        proven(checker.check_rust, old, swap(old, ("A plain", "A plainer")))
        for before, after in (("\\q```", "\\q ```"), ("\\xFF", "\\xFE"), ("\\u{110000}", "\\u{110001}")):
            text = f'#[doc = "{before}"]\nfn f() {{}}\n'
            with self.subTest(literal=before), self.assertRaises(checker.Unproven):
                proven(checker.check_rust, text, text.replace(before, after))
        byte = '#[doc = b"x"]\nfn f() {}\n'
        with self.assertRaises(checker.Unproven):
            proven(checker.check_rust, byte, byte.replace('"x"', '"y"'))

    def test_a_changed_doctest_in_a_block_quote_or_a_list_is_not_proven(self):
        for old in ("/// >     assert_eq!(1, 1);\nfn f() {}\n", "/// > ```\n/// > assert_eq!(1, 1);\n/// > ```\nfn f() {}\n",
                    "/// - ```\n///   assert_eq!(1, 1);\n///   ```\nfn f() {}\n"):
            with self.subTest(old=old), self.assertRaises(checker.Unproven):
                proven(checker.check_rust, old, swap(old, ("assert_eq!(1, 1)", "assert_eq!(1, 2)")))

    def test_a_changed_doctest_in_an_indented_or_nested_block_quote_is_not_proven(self):
        forms = ("///   > ```\n///   > assert_eq!(1, 1);\n///   > ```\nfn f() {}\n",
                 "/// - > ```\n///   > assert_eq!(1, 1);\n///   > ```\nfn f() {}\n",
                 "/// 1. > ```\n///    > assert_eq!(1, 1);\n///    > ```\nfn f() {}\n",
                 "/// > > ```\n/// > > assert_eq!(1, 1);\n/// > > ```\nfn f() {}\n",
                 "/// - > - ```\n///   >   assert_eq!(1, 1);\n///   >   ```\nfn f() {}\n",
                 "///    > ```\n///    > assert_eq!(1, 1);\n///    > ```\nfn f() {}\n",
                 "///   >     assert_eq!(1, 1);\nfn f() {}\n")
        for old in forms:
            with self.subTest(old=old), self.assertRaises(checker.Unproven):
                proven(checker.check_rust, old, swap(old, ("assert_eq!(1, 1)", "assert_eq!(1, 2)")))

    def test_a_line_that_starts_with_a_marker_inside_a_fence_is_code(self):
        for old in ("/// ```\n///     > 2;\n/// ```\nfn f() {}\n", "/// > ```\n/// > > 2;\n/// > ```\nfn f() {}\n"):
            with self.subTest(old=old), self.assertRaises(checker.Unproven):
                proven(checker.check_rust, old, swap(old, ("> 2;", ">> 2;" if "    >" in old else "> 3;")))

    def test_a_doctest_in_a_quote_that_is_not_a_doctest_may_change(self):
        old = "///   > ```text\n///   > words\n///   > ```\nfn f() {}\n"
        proven(checker.check_rust, old, swap(old, ("words", "other words")))

    def test_a_fence_after_markers_that_the_checker_cannot_read_is_not_proven(self):
        for old in ("/// - - ```\n///     assert_eq!(1, 1);\n/// ```\nfn f() {}\n", "///\t> ```\n///\t> x\n///\t> ```\nfn f() {}\n"):
            with self.subTest(old=old), self.assertRaises(checker.Unproven):
                proven(checker.check_rust, old, old + "// A comment.\n")

    def test_a_space_that_splits_or_joins_an_operator_is_not_proven(self):
        old = "fn f(a: bool, b: bool) -> bool { a && b }\n"
        with self.assertRaises(checker.Unproven):
            proven(checker.check_rust, old, swap(old, ("a && b", "a & &b")))

    def test_a_safety_comment_keeps_its_marker(self):
        old = "// SAFETY: the pointer is valid.\nfn f() {}\n"
        proven(checker.check_rust, old, "// SAFETY: the caller keeps the pointer valid for the call.\nfn f() {}\n")
        with self.assertRaises(checker.Unproven):
            proven(checker.check_rust, old, "// The pointer is valid.\nfn f() {}\n")

    def test_notes_what_a_changed_doc_comment_feeds(self):
        old = "#[derive(Parser)]\n/// Runs it.\nstruct Cli;\n"
        notes = proven(checker.check_rust, old, old.replace("Runs it.", "Runs the server."))
        self.assertTrue(any("--help" in note for note in notes))
        self.assertEqual(proven(checker.check_rust, old, old), [])


class SolidityTest(unittest.TestCase):
    def test_a_changed_natspec_or_comment_is_proven_and_noted(self):
        new = swap(SOLIDITY, ("A contract that adds numbers.", "This contract adds two numbers."),
                   ("// No overflow: the compiler checks it.", "// The compiler checks for overflow."))
        notes = proven(checker.check_solidity, SOLIDITY, new)
        self.assertTrue(any("metadata" in note for note in notes))

    def test_a_pinned_contract_is_noted(self):
        notes = proven(checker.check_solidity, SOLIDITY, SOLIDITY, "contracts/src/SubAccount.sol")
        self.assertTrue(any("sub_account_code.json" in note for note in notes))

    def test_code_or_a_string_or_a_licence_line_is_not_proven(self):
        changes = [("a + b", "a * b"), ("// not a comment", "// changed"),
                   ("Apache-2.0", "MIT"), ("pragma solidity 0.8.36", "pragma solidity 0.8.35")]
        for old, new in changes:
            with self.subTest(change=new):
                with self.assertRaises(checker.Unproven):
                    proven(checker.check_solidity, SOLIDITY, swap(SOLIDITY, (old, new)))

    def test_a_forge_configuration_comment_is_not_proven(self):
        old = "contract T {\n    /// forge-config: default.fuzz.runs = 100\n    function test_a() public {}\n}\n"
        with self.assertRaises(checker.Unproven):
            proven(checker.check_solidity, old, old.replace("100", "1000"))

    def test_a_space_that_splits_or_joins_an_operator_is_not_proven(self):
        old = swap(SOLIDITY, ("return a + b;", "return a++ + b;"))
        with self.assertRaises(checker.Unproven):
            proven(checker.check_solidity, old, swap(old, ("a++ + b", "a + ++b")), "x.sol")


class PythonTest(unittest.TestCase):
    def test_a_changed_comment_or_docstring_is_proven(self):
        new = swap(PYTHON, ("A script that adds numbers.", "This script adds two numbers."),
                   ("# Adding is enough.", "# The sum needs nothing more."))
        proven(checker.check_python, PYTHON, new)

    def test_code_is_not_proven(self):
        with self.assertRaises(checker.Unproven):
            proven(checker.check_python, PYTHON, PYTHON.replace("a + b", "b + a"))

    def test_a_file_that_reads_its_docstring_is_proven_only_with_the_docstring_unchanged(self):
        old = PYTHON + "\nHELP = __doc__\n"
        proven(checker.check_python, old, swap(old, ("# Adding is enough.", "# The sum is enough.")))
        with self.assertRaises(checker.Unproven):
            proven(checker.check_python, old, old.replace("A script that adds", "A script that sums"))

    def test_a_linter_directive_is_not_proven(self):
        with self.assertRaises(checker.Unproven):
            proven(checker.check_python, PYTHON, PYTHON.replace("# noqa: F401", "# noqa"))

    def test_a_changed_encoding_declaration_is_not_proven(self):
        with self.assertRaises(checker.Unproven):
            proven(checker.check_python, PYTHON, "# coding: ascii\n" + PYTHON)


class ShellTest(unittest.TestCase):
    def test_a_changed_comment_is_proven(self):
        proven(checker.check_shell, SHELL, swap(SHELL, ("# Greets the world.", "# Prints hello world.")))

    def test_a_here_document_line_that_looks_like_a_comment_is_not_proven(self):
        with self.assertRaises(checker.Unproven):
            proven(checker.check_shell, SHELL, SHELL.replace("# this line is data", "# other data"))

    def test_a_comment_inside_a_continued_command_is_not_proven(self):
        with self.assertRaises(checker.Unproven):
            proven(checker.check_shell, SHELL, SHELL.replace("echo hello \\\n", "echo hello \\\n# note\n"))

    def test_code_or_the_shebang_is_not_proven(self):
        for old, new in [("set -euo pipefail", "set -eu"), ("#!/usr/bin/env bash", "#!/bin/sh")]:
            with self.subTest(change=new):
                with self.assertRaises(checker.Unproven):
                    proven(checker.check_shell, SHELL, swap(SHELL, (old, new)))

    def test_a_script_that_prints_its_own_comments_is_not_proven(self):
        old = "#!/usr/bin/env bash\n# Usage: run me.\nsed -n '2p' \"$0\"\n"
        with self.assertRaises(checker.Unproven):
            proven(checker.check_shell, old, swap(old, ("# Usage: run me.", "# Usage: run this script.")))

    def test_a_script_that_prints_its_own_lines_keeps_their_positions(self):
        old = "#!/usr/bin/env bash\n# Usage: run me.\nsed -n '2p' \"$0\"\n"
        with self.assertRaises(checker.Unproven):
            proven(checker.check_shell, old, swap(old, ("bash\n#", "bash\n\n#")))

    def test_a_text_that_closes_the_function_early_runs_nothing(self):
        with tempfile.TemporaryDirectory() as directory:
            marker = Path(directory) / "ran"
            new = SHELL + f"}}\ntouch {marker}\n__comment_only_body__() {{\n" + SHELL
            with self.assertRaises(checker.Unproven):
                proven(checker.check_shell, SHELL, new)
            self.assertFalse(marker.exists())


class TomlTest(unittest.TestCase):
    def test_a_changed_comment_is_proven_and_a_changed_value_is_not(self):
        old = "# The port.\nport = 8080\n"
        proven(checker.check_toml, old, "# The port the API listens on.\nport = 8080\n")
        with self.assertRaises(checker.Unproven):
            proven(checker.check_toml, old, "# The port.\nport = 8081\n")

    def test_a_value_of_another_type_is_not_proven(self):
        for old, new in (("enabled = false\n", "enabled = 0\n"), ("port = 1\n", "port = 1.0\n"),
                         ("ports = [1]\n", "ports = [true]\n")):
            with self.subTest(new=new), self.assertRaises(checker.Unproven):
                proven(checker.check_toml, old, new)

    def test_a_release_configuration_is_noted(self):
        notes = proven(checker.check_toml, "a = 1\n", "a = 1 # one\n", "config/release/production.toml")
        self.assertTrue(any("attested" in note for note in notes))


class EndToEndTest(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.root)
        (self.root / "scripts").mkdir()
        shutil.copy(SCRIPT, self.root / "scripts" / SCRIPT.name)
        self.git("init", "-q", "-b", "main")
        self.write("crates/a/src/lib.rs", RUST)
        self.write("crates/a/src/read.rs", 'const TEXT: &str = include_str!("lib.rs");\n')
        self.write("contracts/src/Adder.sol", SOLIDITY)
        self.write("scripts/run.sh", SHELL)
        self.write("notes.md", "Notes.\n")
        self.commit("base")
        self.base = self.git("rev-parse", "HEAD").strip()

    def git(self, *args):
        return subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.com", *args], cwd=self.root,
                              check=True, capture_output=True, text=True).stdout

    def write(self, path, text):
        (self.root / path).parent.mkdir(parents=True, exist_ok=True)
        (self.root / path).write_text(text)

    def commit(self, message):
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)

    def check(self, *args):
        result = subprocess.run(["python3", "-I", "scripts/check-comment-only.py", *args], cwd=self.root,
                                capture_output=True, text=True)
        return result.returncode, result.stdout

    def test_a_change_to_comments_alone_passes_and_one_character_of_code_fails(self):
        self.write("contracts/src/Adder.sol", SOLIDITY.replace("Returns the sum.", "Returns `a` plus `b`."))
        self.write("scripts/run.sh", SHELL.replace("# Greets the world.", "# Prints hello world."))
        self.commit("comments")
        status, out = self.check(self.base)
        self.assertEqual(status, 0, out)
        self.assertIn("comment-only  contracts/src/Adder.sol", out)
        self.write("scripts/run.sh", SHELL.replace("echo hello", "echo hallo"))
        self.commit("code")
        status, out = self.check(self.base)
        self.assertEqual(status, 1, out)
        self.assertIn("CHANGED       scripts/run.sh", out)

    def test_a_file_a_test_reads_an_added_file_a_new_mode_or_an_unread_kind_is_not_proven(self):
        self.write("crates/a/src/lib.rs", RUST.replace("// Adding cannot overflow here.", "// A new comment."))
        self.write("crates/a/src/new.rs", "fn f() {}\n")
        self.write("notes.md", "Other notes.\n")
        os.chmod(self.root / "contracts/src/Adder.sol", 0o755)
        self.commit("mixed")
        status, out = self.check(self.base)
        self.assertEqual(status, 1, out)
        for path, reason in [("crates/a/src/lib.rs", "reads it as text"), ("crates/a/src/new.rs", "added"),
                             ("notes.md", "does not read"), ("contracts/src/Adder.sol", "mode")]:
            self.assertIn(f"CHANGED       {path}", out)
            self.assertIn(reason, out.split(f"CHANGED       {path}")[1].splitlines()[0])

    def test_a_file_that_a_rust_source_names_is_not_proven(self):
        self.write("config/a.toml", "# A value.\na = 1\n")
        self.write("crates/a/src/names.rs", 'const PATH: &str = "/../../config/a.toml";\n')
        self.commit("named")
        base = self.git("rev-parse", "HEAD").strip()
        self.write("config/a.toml", "# The value that a test reads.\na = 1\n")
        self.commit("comment")
        status, out = self.check(base)
        self.assertEqual(status, 1, out)
        self.assertIn("names it as a path", out)

    def test_a_module_that_a_path_attribute_names_is_still_proven(self):
        self.write("crates/a/src/lib.rs", '#[path = "parts/b.rs"]\nmod b;\n')
        self.write("crates/a/src/parts/b.rs", "// A part.\nfn f() {}\n")
        self.commit("module")
        base = self.git("rev-parse", "HEAD").strip()
        self.write("crates/a/src/parts/b.rs", "// The part that holds `f`.\nfn f() {}\n")
        self.commit("comment")
        status, out = self.check(base)
        self.assertEqual(status, 0, out)

    def test_a_file_that_a_rust_source_names_from_its_crate_is_not_proven(self):
        self.write("crates/a/Cargo.toml", "[package]\nname = \"a\"\n")
        self.write("crates/a/tests/fixtures/b.toml", "# A value.\nb = 1\n")
        self.write("crates/a/tests/reads.rs", 'const PATH: &str = "/tests/fixtures/b.toml";\n')
        self.commit("named")
        base = self.git("rev-parse", "HEAD").strip()
        self.write("crates/a/tests/fixtures/b.toml", "# The value that a test reads.\nb = 1\n")
        self.commit("comment")
        status, out = self.check(base)
        self.assertEqual(status, 1, out)
        self.assertIn("names it as a path", out)

    def test_a_file_that_a_job_compares_as_text_is_not_proven(self):
        self.write("contracts/src/sp1/generated/Air.sol", SOLIDITY)
        self.commit("generated")
        base = self.git("rev-parse", "HEAD").strip()
        self.write("contracts/src/sp1/generated/Air.sol", SOLIDITY.replace("@notice Returns the sum.", "@notice Sums."))
        self.commit("comment")
        status, out = self.check(base)
        self.assertEqual(status, 1, out)
        self.assertIn("byte for byte", out)

    def test_a_release_marker_must_stay_though_its_text_may_change(self):
        self.write("config/release.toml", 'vault = "0x11" # REPLACE: the vault\n')
        self.commit("marker")
        base = self.git("rev-parse", "HEAD").strip()
        self.write("config/release.toml", 'vault = "0x11" # REPLACE: the vault on Arbitrum One\n')
        self.commit("reworded")
        self.assertEqual(self.check(base)[0], 0)
        for changed, text in [("dropped", 'vault = "0x11" # the vault\n'),
                              ("moved", '# REPLACE: the vault\nvault = "0x11"\n')]:
            with self.subTest(changed=changed):
                self.write("config/release.toml", text)
                self.commit(changed)
                status, out = self.check(base)
                self.assertEqual(status, 1)
                self.assertIn("marker", out)

    def test_the_ci_form_writes_the_proven_paths_and_exits_zero(self):
        self.write("contracts/src/Adder.sol", SOLIDITY.replace("Returns the sum.", "Returns `a` plus `b`."))
        self.write("scripts/run.sh", SHELL.replace("echo hello", "echo hallo"))
        self.commit("both")
        head = self.git("rev-parse", "HEAD").strip()
        (self.root / "changed").write_text("contracts/src/Adder.sol\nscripts/run.sh\nnotes.md\n")
        status, out = self.check("--base", self.base, "--head", head, "--list", "changed", "--prove", "proven")
        self.assertEqual(status, 0, out)
        self.assertEqual((self.root / "proven").read_text(), "contracts/src/Adder.sol\n")
        status, _ = self.check("--base", "missing", "--head", head, "--list", "changed", "--prove", "proven")
        self.assertEqual((status, (self.root / "proven").read_text()), (0, ""))


if __name__ == "__main__":
    unittest.main()
