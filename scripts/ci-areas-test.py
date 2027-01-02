#!/usr/bin/env python3
"""Unit tests of `scripts/ci-areas.py`, which `ci.yaml`'s `changes` job runs before it classifies a change.

    python3 -I scripts/ci-areas-test.py

Some tests build small workspaces and tables of their own. Other tests check the repository's own table against the
workspace that `cargo metadata` reads and against the files that git tracks. The script needs Python 3.11 or later,
cargo and git.
"""

import importlib.util
import os
import re
import subprocess
import sys
import textwrap
import unittest
from pathlib import Path

# Loading `ci-areas.py` by its path would otherwise write its bytecode beside it.
sys.dont_write_bytecode = True
SCRIPT = Path(__file__).resolve().parent / "ci-areas.py"
spec = importlib.util.spec_from_file_location("ci_areas", SCRIPT)
ci_areas = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ci_areas)

# A crate graph shaped like the repository's, with `app` at the top. Each line names a crate and the crates that it
# depends on:
#   base     nothing
#   wire     nothing
#   verify   wire
#   browser  verify, wire
#   app      base, wire, and verify as a dev-dependency with its `fixtures` feature
METADATA = {
    "workspace_root": "/w",
    "workspace_members": ["base-id", "wire-id", "verify-id", "browser-id", "app-id"],
    "packages": [
        {"id": "base-id", "name": "base", "manifest_path": "/w/crates/base/Cargo.toml", "dependencies": [
            {"name": "base", "kind": "dev", "path": "/w/crates/base"},
            {"name": "serde", "kind": None},
        ]},
        {"id": "wire-id", "name": "wire", "manifest_path": "/w/crates/wire/Cargo.toml", "dependencies": []},
        {"id": "verify-id", "name": "verify", "manifest_path": "/w/crates/verify/Cargo.toml", "dependencies": [
            {"name": "wire", "kind": None, "path": "/w/crates/wire"},
        ]},
        {"id": "browser-id", "name": "browser", "manifest_path": "/w/crates/verify-browser/Cargo.toml",
         "dependencies": [
             {"name": "verify", "kind": None, "path": "/w/crates/verify"},
             {"name": "wire", "kind": None, "path": "/w/crates/wire"},
         ]},
        {"id": "app-id", "name": "app", "manifest_path": "/w/crates/app/Cargo.toml", "dependencies": [
            {"name": "base", "kind": None, "path": "/w/crates/base"},
            {"name": "verify", "kind": "dev", "path": "/w/crates/verify", "features": ["fixtures"]},
            {"name": "wire", "kind": None, "path": "/w/crates/wire"},
            {"name": "outside", "kind": None, "path": "/elsewhere/outside"},
        ]},
        {"id": "registry-id", "name": "serde", "manifest_path": "/r/serde/Cargo.toml", "dependencies": []},
    ],
}

TABLE = textwrap.dedent("""
    areas = ["prose", "sources", "deny", "replay", "chain", "image", "browser_check", "feeds", "ui"]
    member-area = "sources"
    markdown-area = "prose"
    default-scenarios = ["image", "@every"]

    [derived]
    built = ["@prebuilt"]

    [lane-areas]
    base_lane = "base"
    app_lane = "app"

    [test-rest]
    exclude = ["base"]

    [groups]
    prebuilt = ["ui"]
    every = ["@prebuilt", "replay", "chain", "feeds", "browser_check"]

    [members.base]
    scenarios = ["replay"]
    test-inputs = ["research/vectors/*"]

    [members.app]
    scenarios = ["image", "@every"]
    build-inputs = ["config/keys.toml"]
    test-inputs = ["config/*.toml", "crates/base/tests/common/*"]

    [members.verify]
    scenarios = ["browser_check", "ui"]

    [members.browser]
    scenarios = ["browser_check"]

    [[rules]]
    paths = ["crates/*/*/README.md"]
    areas = ["@all"]

    [[rules]]
    paths = ["docs/*", "crates/*/README.md"]
    areas = ["prose"]
    source = false

    [[rules]]
    paths = ["research/vectors/*"]
    areas = []

    [[rules]]
    paths = ["crates/base/tests/common/*"]
    areas = ["replay", "feeds"]

    [[rules]]
    paths = ["crates/*/tests/*", "crates/*/examples/*", "crates/*/benches/*", "crates/*/src/*/tests.rs"]
    areas = []

    [[rules]]
    paths = ["crates/base/src/chain*"]
    areas = ["@member", "chain"]

    [[rules]]
    paths = ["crates/app/src/feeds/*"]
    areas = ["feeds"]

    [[rules]]
    paths = ["crates/*/Cargo.toml"]
    areas = ["@member", "deny"]

    [[rules]]
    paths = ["Cargo.toml"]
    areas = ["image", "@every", "deny"]
    all-lanes = true

    [[rules]]
    paths = ["Cargo.lock"]
    areas = ["deny"]

    [[rules]]
    paths = ["config/keys.toml", "config/dev.toml"]
    areas = ["ui"]
""")

# A lockfile in which `rsa` reaches only `verify`, `serde` reaches `base` and `app`, and `tokio` only `app`.
LOCK = textwrap.dedent("""
    version = 4

    [[package]]
    name = "app"
    version = "0.1.0"
    dependencies = ["base", "tokio", "verify", "wire"]

    [[package]]
    name = "base"
    version = "0.1.0"
    dependencies = ["serde"]

    [[package]]
    name = "browser"
    version = "0.1.0"
    dependencies = ["verify", "wire"]

    [[package]]
    name = "rsa"
    version = "0.9.8"
    source = "registry+https://github.com/rust-lang/crates.io-index"
    checksum = "aaaa"

    [[package]]
    name = "serde"
    version = "1.0.200"
    source = "registry+https://github.com/rust-lang/crates.io-index"
    checksum = "bbbb"

    [[package]]
    name = "tokio"
    version = "1.40.0"
    source = "registry+https://github.com/rust-lang/crates.io-index"
    checksum = "cccc"

    [[package]]
    name = "verify"
    version = "0.1.0"
    dependencies = ["rsa", "wire"]

    [[package]]
    name = "wire"
    version = "0.1.0"
""")


INCLUDE = re.compile(r'(?:include_str|include_bytes)!\(\s*"([^"]+)"\s*\)|#\[path\s*=\s*"([^"]+)"\]')
PATH_ATTRIBUTE = re.compile(r'#\[path\s*=\s*"([^"]+)"\]')
MANIFEST = re.compile(r'CARGO_MANIFEST_DIR"\)\s*(?:,\s*"|\)\s*\.join\(\s*")(/?[^"{}]+)"')
# Matches a string that names a path below one of the repository's top directories, other than `crates`.
LITERAL = re.compile(r'"((?:config|ops|scripts|contracts|research|docs|image)/[A-Za-z0-9_./-]+)"')
# Matches a string that names a path upward from the current directory. A test runs in its crate's directory and
# reads such a path from there.
RELATIVE = re.compile(r'"((?:\.\./)+[A-Za-z0-9_./-]+)"')
# Targets that the scan of the files a crate reads skips. `contracts/out` is Forge's build output, which the Anvil
# scenarios build. `.` is the repository root, below which a test names each file that it reads by a string that the
# scan checks.
UNCHECKED = {"contracts/out", "."}
# Matches a file below `crates/` that a contract's test reads. The test names the file from the contracts' directory.
CONTRACT_READ = re.compile(r'"/?\.\./(crates/[A-Za-z0-9_./-]+)"')
# Matches a test's module path. A bare test name that a CI step passes to `cargo test` after `--` is matched
# elsewhere.
TEST_NAME = re.compile(r"\b([a-z_][a-z0-9_]*(?:::[a-z_][a-z0-9_]*)+)\b")


# Matches a path that starts at the crate's root with `crate::`, or goes up from the current module with one `super::`
# for each level. The path ends at an item, at a group of items in braces, or at every item of a module.
MODULE_PATH = re.compile(r"\b(crate::|(?:super::)+)((?:[a-z_][a-z0-9_]*::)*)(\{[^{}]*\}|\*|[A-Za-z_][A-Za-z0-9_]*)")
# Matches the name of a scenario script that another script runs or sources.
SCRIPT_NAME = re.compile(r"scripts/(dev-[a-z0-9-]+\.(?:sh|py))")
# Matches a metric name that a script greps, after the registry's prefix. The suffixes are those that the registry adds
# to a name.
METRIC = re.compile(r"(?<![\w])engine_([a-z][a-z0-9_]*)")
METRIC_SUFFIXES = ("_total", "_bucket", "_sum", "_count", "_seconds")
# `ROUTE` matches an API route that the node declares, with its handlers. `REQUEST` matches a request that a script
# makes.
ROUTE = re.compile(r'\.route\(\s*"(/v1/[^"]*)"\s*,\s*(.*?)\)\s*$', re.M)
REQUEST = re.compile(r"/v1/[A-Za-z0-9_/{}.$()-]*")
# Matches the crate that a `cargo` line names.
PACKAGE = re.compile(r"(?:-p|--package)[ =](engine-[a-z-]+)")
# Module paths that a script names and that are not tests. Here the path is an item that a scenario test reads, and the
# script names it in a message.
NOT_TESTS = {"engine_core::inputs::InputRecord"}
# Matches a test binary that compiles only when a feature is enabled.
FEATURE_GATED = re.compile(r"^#!\[cfg\(feature", re.M)
# Matches the flag that makes `cargo test` run ignored tests.
IGNORED = re.compile(r"--(?:include-)?ignored\b")
# Matches the turn length, and the times that the short-turns build derives from it.
TURN_LENGTH = re.compile(r"\b(TURN_MS|TURN_SECS|DRAW_LEAD(?:_MS)?|SET_NOTICE(?:_MS)?|BOUNDARY_OFFSET(?:_MS)?|"
                         r"TURN_HANDOVER_GRACE_MS)\b|turns::boundary")
# Matches a committed reference log. The `reference-logs-frozen` job keeps these files unchanged.
REFERENCE_LOG = re.compile(r"^crates/[^/]+/tests/reference/")
# Matches a file that compiles only under `cfg(test)`, judging by the repository's names for test-only modules.
TEST_ONLY = re.compile(r"(^|/)(tests?|test_support|scenario)(/|\.rs$)|_tests?(/|\.rs$)|_scenario(/|\.rs$)|bench\.rs$")


# Matches a line that sets a shell variable to one word. Later lines of the script read that variable.
ASSIGNMENT = re.compile(r"^\s*(?:local\s+|readonly\s+|export\s+)?([A-Za-z_]\w*)=([A-Za-z0-9_:./@+-]+)\s*$")


def script_lines(text):
    """Returns the lines of a shell script, with continuation lines joined and comment lines dropped.

    Each `$name` or `${name}` that names a variable set to one word on an earlier line is replaced by that word.
    """
    values, lines = {}, []
    for line in text.replace("\\\n", " ").splitlines():
        if line.lstrip().startswith("#"):
            continue
        line = re.sub(r"\$\{(\w+)\}|\$(\w+)", lambda found: values.get(found[1] or found[2], found[0]), line)
        if found := ASSIGNMENT.match(line):
            values[found[1]] = found[2]
        lines.append(line)
    return lines


def commands_of(line):
    """Returns the commands that a shell line runs.

    The line is split at `&&`, `||`, `;`, `|` and a lone `&`. An `&` that belongs to a redirection does not split it.
    """
    return re.split(r"&&|\|\||;|\||(?<![<>&])&(?![&>])", line)


def flag_values(command, flag):
    """Returns each value that `command` gives to `flag`, as `--flag value` or `--flag=value`, without quotes."""
    return [value.strip("\"'") for value in re.findall(rf"{flag}(?:=|\s+)(\S+)", command)]


def module_paths(text, module):
    """Returns the module paths, as lists of segments, that the `crate::` and `super::` paths in `text` lead to.

    The paths are resolved from `module`. Each item in a group counts as a path of its own. A `*` counts as the
    module that it imports from.
    """
    found = []
    for root, middle, last in MODULE_PATH.findall(text):
        base = [] if root == "crate::" else module[:len(module) - root.count("super::")]
        prefix = [*base, *(segment for segment in middle.split("::") if segment)]
        if last == "*":
            found.append(prefix)
        elif last.startswith("{"):
            found.append(prefix)
            for item in last[1:-1].split(","):
                head = re.match(r"\s*([A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*)", item)
                if head:
                    found.append(prefix + [part for part in head[1].split("::") if part != "self"])
        else:
            found.append([*prefix, last])
    return [segments for segments in found if segments]


def rust_tests(text):
    """Returns a set of (inline modules, name) pairs, one for each function with a test attribute in Rust source.

    The function finds the inline modules by counting braces. It ignores braces in strings, characters and comments.
    """
    tests, stack, depth, attribute = set(), [], 0, False
    tokens = re.finditer(r'//[^\n]*|/\*.*?\*/|r(#*)".*?"\1|b?"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])\'|'
                         r'#\[(?:\w+::)*test\b[^\]]*\]|#\[[^\]]*\]|\bmod\s+(\w+)\s*\{|\bfn\s+(\w+)|[{};]',
                         text, re.S)
    for token in tokens:
        word = token[0]
        if word.startswith(("//", "/*", '"', 'r"', "r#", 'b"', "'")):
            continue
        if word.startswith("#["):
            attribute = attribute or bool(re.match(r"#\[(?:\w+::)*test\b", word))
        elif token[2]:
            stack.append((token[2], depth))
            depth += 1
            attribute = False
        elif token[3]:
            if attribute:
                tests.add((tuple(name for name, _ in stack), token[3]))
            attribute = False
        elif word == "{":
            depth += 1
            attribute = False
        elif word == "}":
            depth -= 1
            attribute = False
            if stack and stack[-1][1] == depth:
                stack.pop()
        elif word == ";":
            attribute = False
    return tests


def harness_modules(text, root):
    """Returns the modules of the integration tests' shared harness, `common`, that `text` names.

    The text may name a module by a path, by a `use` or in a group. When the text names an item that the harness's
    root, `root`, re-exports, the result also contains the module that the item comes from.
    """
    names = set(re.findall(r"\bcommon::(\w+)", text))
    for group in re.findall(r"\bcommon::\{([^}]*)\}", text):
        names |= {item.strip().split("::")[0] for item in group.split(",") if item.strip()}
    modules = {name for name in names if re.fullmatch(r"[a-z_]\w*", name)}
    for name in names - modules:
        modules |= set(re.findall(rf"pub(?:\([^)]*\))? use (?:self::)?(\w+)::(?:\{{[^}}]*\b{name}\b|{name}\b)", root))
    return modules


def step_filters(line):
    """Returns the test names that a CI step's `cargo test` line passes.

    A test name is a word that contains an underscore or `::` and that is a module path or a snake-case name. Flags and
    the values of flags are not names.
    """
    words, names, skip = line.split(), [], False
    for word in words[words.index("test") + 1:] if "test" in words else []:
        if skip:
            skip = False
        elif word in ("-p", "--package", "--features", "--test", "--example", "--manifest-path", "--target"):
            skip = True
        elif re.fullmatch(r"[a-z][a-z0-9_]*(?:::[a-z_][a-z0-9_]*)*", word) and ("_" in word or "::" in word):
            names.append(word)
    return names


def module_of(path):
    """Returns the module path, as a list of segments, of a source file below `src/`."""
    inside = path.split("/src/", 1)[1][:-len(".rs")].split("/")
    if inside[-1] == "mod":
        inside = inside[:-1]
    return [] if inside in (["lib"], ["main"]) else inside


def names_metric(name, literal):
    """Returns whether the registry string `literal` names the metric that a script greps as `engine_<name>`.

    The string matches when it is the same name, or the name without a suffix that the registry adds. When the name
    ends in `_`, the string also matches when it begins with the name.
    """
    stems = {name, *(name[:-len(suffix)] for suffix in METRIC_SUFFIXES if name.endswith(suffix))}
    return literal in stems or (name.endswith("_") and literal.startswith(name))


class Tree:
    """The tracked Rust files, read as modules.

    The class finds the file that a module path names and the files that compile only under `cfg(test)`. It also finds
    the files that a file reaches through `crate::` and `super::` paths.
    """

    def __init__(self, tracked, read):
        self.tracked = set(tracked)
        self.read = read
        self.texts, self.test_only = {}, {}

    def text(self, path):
        if path not in self.texts:
            self.texts[path] = self.read(path)
        return self.texts[path]

    def root(self, crate):
        """Returns the root module file of the crate whose source directory is `crate`, or `None`."""
        return next((f"{crate}/{name}" for name in ("lib.rs", "main.rs") if f"{crate}/{name}" in self.tracked), None)

    def module_depth(self, crate, segments, root=None):
        """Returns a (depth, file) pair for the deepest tracked module file that the path's leading segments name.

        The search starts at the root module of `crate`, or at `root`, which is a test binary's file. The depth is the
        number of segments that name the file. Each module is at the place that its parent's `#[path]` attribute gives,
        or else beside its parent.
        """
        file = root or self.root(crate)
        directory, found = os.path.dirname(root) if root else crate, (0, None)
        for depth, segment in enumerate(segments, 1):
            moved = file and re.search(rf'#\[path\s*=\s*"([^"]+)"\]\s*(?:#\[[^\]]*\]\s*)*'
                                       rf"(?:pub(?:\([^)]*\))?\s+)?mod {segment};", self.text(file))
            candidates = ([os.path.normpath(os.path.join(os.path.dirname(file), moved[1]))] if moved
                          else [f"{directory}/{segment}.rs", f"{directory}/{segment}/mod.rs"])
            file = next((candidate for candidate in candidates if candidate in self.tracked), None)
            if file is None:
                break
            found = (depth, file)
            directory = os.path.dirname(file) if file.endswith("/mod.rs") else file[:-len(".rs")]
        return found

    def module_file(self, crate, segments):
        """Returns the deepest tracked module file that the path's leading segments name in `crate`."""
        return self.module_depth(crate, segments)[1]

    def is_test_only(self, path):
        """Returns whether `path` compiles only under `cfg(test)`.

        That is so when the file has one of the repository's names for test-only modules. It is also so when the file's
        own module, or a module above it, is declared under `#[cfg(test)]`.
        """
        if TEST_ONLY.search(path):
            return True
        if "/src/" not in path:
            return False
        if path not in self.test_only:
            crate, module = path.split("/src/")[0] + "/src", module_of(path)
            self.test_only[path] = False
            for depth in range(len(module), 0, -1):
                above = module[:depth - 1]
                named, parent = self.module_depth(crate, above) if above else (0, self.root(crate))
                if parent is None or parent == path or named < len(above):
                    continue
                declared = rf"#\[cfg\(test\)\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod {module[depth - 1]};"
                if re.search(declared, self.text(parent)):
                    self.test_only[path] = True
                    break
        return self.test_only[path]

    def called(self, path):
        """Returns the tracked module files that the `crate::` and `super::` paths in `path` name.

        The result is empty for the file of an integration test, because its `crate` is the test itself.
        """
        if "/src/" not in path:
            return []
        crate = path.split("/src/")[0] + "/src"
        called = set()
        for segments in module_paths(self.text(path), module_of(path)):
            depth, resolved = self.module_depth(crate, segments)
            if resolved is None:
                continue
            called.add(resolved)
            # An item that a module re-exports from a child module is the child's code.
            if depth < len(segments):
                item = re.escape(segments[depth])
                for child in re.findall(rf"pub(?:\([^)]*\))? use (?:self::)?(\w+)::(?:\{{[^}}]*\b{item}\b|{item}\b)",
                                        self.text(resolved)):
                    _, file = self.module_depth(crate, [*segments[:depth], child])
                    if file is not None:
                        called.add(file)
        return sorted(called)

    def reach_test_only(self, file):
        """Returns the paths of `file`, the test-only modules beside it, and the test-only files that those reach.

        The result also contains the files of the integration tests' shared harness that a file may run when it takes
        the harness through `#[path]`.
        """
        beside = file[:-len("mod.rs")] if file.endswith("/mod.rs") else file[:-len(".rs")] + "/"
        seen, stack = set(), [file]
        if "/src/" in file:
            stack += [other for other in sorted(self.tracked) if other.startswith(beside) and other.endswith(".rs")
                      and self.is_test_only(other)]
        while stack:
            path = stack.pop()
            if path in seen:
                continue
            seen.add(path)
            for called in self.called(path):
                if self.is_test_only(called):
                    stack.append(called)
                harness = re.match(r"(.+/tests/common)/", called)
                if harness and f"{harness[1]}/mod.rs" in self.tracked:
                    stack += self.harness_reach(harness[1], self.text(path))
        return sorted(seen)

    def children(self, path):
        """Returns the module files that the module file `path` declares, and the files that those declare in turn.

        A module declared in a `mod.rs` file is beside it. A module declared in any other module file is in the
        directory that has the file's name. Modules that compile only under `cfg(test)` are left out.
        """
        directory = path[:-len("mod.rs")] if path.endswith("/mod.rs") else path[:-len(".rs")] + "/"
        found = set()
        declared = r"^\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod (\w+);"
        for name in re.findall(declared, self.text(path), re.M):
            for child in (f"{directory}{name}.rs", f"{directory}{name}/mod.rs"):
                if child in self.tracked and not self.is_test_only(child):
                    found |= {child} | self.children(child)
        return found

    def harness_reach(self, common, own):
        """Returns the harness files that a test may run. `own` is the text of a test binary, or of a module that takes
        the harness through `#[path]`.

        The files are the root, the modules that `own` names or takes through the root's re-exports, and any module that
        implements a type that the root declares. They also include every sibling that those files name by a path. The
        function repeats this step until it adds no more files.
        """
        root = f"{common}/mod.rs"
        root_text = self.text(root)
        siblings = set(re.findall(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod (\w+);", root_text, re.M))
        types = set(re.findall(r"\b(?:struct|enum|trait)\s+(\w+)", root_text))
        files = [path for path in sorted(self.tracked) if path.startswith(f"{common}/")]
        texts = {path: self.text(path) for path in files}

        def module_files(module):
            return [path for path in files if path.startswith((f"{common}/{module}.rs", f"{common}/{module}/"))]

        reached = {root}
        reached |= {path for module in harness_modules(own, root_text) for path in module_files(module)}
        reached |= {path for module in re.findall(r"pub use (\w+)::\*", root_text) for path in module_files(module)}
        reached |= {path for path, text in texts.items()
                    if any(re.search(rf"\bimpl(?:<[^>]*>)?\s+{name}\b", text) for name in types)}
        while True:
            named = {module for path in reached for module in re.findall(r"\b(\w+)::", texts[path])
                     if module in siblings}
            grown = reached | {path for module in named for path in module_files(module)}
            if grown == reached:
                return sorted(reached)
            reached = grown


def workspace():
    return ci_areas.Workspace.from_metadata(METADATA)


def table(text=TABLE):
    return ci_areas.Table.load(text, workspace())


def run(*paths, base_lock=None, head_lock=None, text=TABLE, comment_only=frozenset()):
    """Returns the outputs that the `changes` job would print for a change to `paths`. The paths in `comment_only`
    count as proven to change only comments."""
    loaded = table(text)
    selection = ci_areas.select(list(paths), loaded, workspace(), base_lock, head_lock, frozenset(comment_only))
    return ci_areas.outputs(selection, loaded, workspace())


def true(result):
    return {name for name, value in result.items() if value is True}


class WorkspaceTest(unittest.TestCase):
    def test_reads_the_members_directories_and_every_kind_of_path_dependency_between_them(self):
        found = workspace()
        self.assertEqual(found.dirs, {"base": "crates/base", "wire": "crates/wire", "verify": "crates/verify",
                                      "browser": "crates/verify-browser", "app": "crates/app"})
        # A dev-dependency counts, a member's dependency on itself and a path outside the workspace do not.
        self.assertEqual(found.deps, {"base": set(), "wire": set(), "verify": {"wire"}, "browser": {"verify", "wire"},
                                      "app": {"base", "verify", "wire"}})
        self.assertEqual(found.features["verify"], {"fixtures"})

    def test_a_closure_holds_every_member_reached(self):
        self.assertEqual(workspace().closure("browser"), {"browser", "verify", "wire"})

    def test_a_path_belongs_to_the_member_whose_directory_holds_it_and_not_one_named_like_it(self):
        self.assertEqual(workspace().member_of("crates/verify-browser/src/lib.rs"), "browser")
        self.assertEqual(workspace().member_of("crates/verify/src/lib.rs"), "verify")
        self.assertIsNone(workspace().member_of("crates/verifyx/src/lib.rs"))


class SelectionTest(unittest.TestCase):
    def test_a_docs_change_runs_its_rule_alone(self):
        result = run("docs/guide.md", "crates/app/README.md")
        self.assertEqual(true(result), {"prose"})
        self.assertEqual((result["clippy_packages"], result["test_rest_packages"]), ("", ""))

    def test_a_change_to_the_top_member_runs_its_lane_alone(self):
        result = run("crates/app/src/sequencer.rs")
        self.assertEqual(true(result), {"sources", "app_lane", "clippy", "test_rest", "image", "ui", "built", "replay",
                                        "chain", "feeds", "browser_check"})
        self.assertFalse(result["base_lane"])
        self.assertEqual((result["clippy_packages"], result["test_rest_packages"]), ("app", "app"))

    def test_a_markdown_page_runs_the_prose_check_beside_its_rule(self):
        self.assertEqual(true(run("research/vectors/notes.md")), {"prose", "base_lane", "clippy"})

    def test_a_rule_narrows_a_change_to_one_part_of_a_member(self):
        self.assertEqual(true(run("crates/app/src/feeds/venue.rs")),
                         {"sources", "app_lane", "clippy", "test_rest", "feeds"})

    def test_a_change_to_a_members_code_runs_the_lanes_above_it(self):
        result = run("crates/wire/src/lib.rs")
        self.assertEqual(result["clippy_packages"], "app browser verify wire")
        self.assertEqual(result["test_rest_packages"], "app browser verify wire")
        self.assertFalse(result["base_lane"])

    def test_a_member_built_alone_keeps_the_features_other_members_turn_on_in_it(self):
        alone = run("crates/verify/examples/fixtures.rs")
        self.assertEqual((alone["clippy_packages"], alone["clippy_features"]), ("verify", "verify/fixtures"))
        self.assertEqual((alone["test_rest_packages"], alone["test_rest_features"]), ("verify", "verify/fixtures"))
        self.assertEqual(run("crates/wire/src/lib.rs")["clippy_features"], "verify/fixtures")
        self.assertEqual(run("crates/app/src/main.rs")["clippy_features"], "")

    def test_a_member_with_no_scenarios_runs_every_scenario_and_the_image(self):
        self.assertTrue({"image", "ui", "replay", "chain", "feeds", "browser_check"} <= true(run("crates/wire/x.rs")))

    def test_a_change_to_a_members_tests_runs_its_own_lane_alone(self):
        result = run("crates/base/tests/pricing.rs", "crates/base/examples/sign.rs", "crates/base/benches/fill.rs")
        self.assertEqual(true(result), {"sources", "base_lane", "clippy"})
        self.assertEqual((result["clippy_packages"], result["test_rest_packages"]), ("base", ""))

    def test_a_test_module_in_a_members_source_runs_the_lanes_above_it_too(self):
        result = run("crates/base/src/levels/tests.rs")
        self.assertEqual(true(result), {"sources", "base_lane", "app_lane", "clippy", "test_rest"})
        self.assertEqual(result["clippy_packages"], "app base")

    def test_a_member_runs_its_own_scenarios_and_a_rule_adds_to_them(self):
        self.assertEqual(true(run("crates/base/src/pricing.rs")) - {"sources", "clippy", "test_rest"},
                         {"base_lane", "app_lane", "replay"})
        self.assertEqual(true(run("crates/base/src/chain/proofs.rs")) - {"sources", "clippy", "test_rest"},
                         {"base_lane", "app_lane", "replay", "chain"})

    def test_a_test_input_runs_its_members_lane_alone_and_a_build_input_the_lanes_above_too(self):
        self.assertEqual(true(run("research/vectors/sofr.csv")), {"base_lane", "clippy"})
        self.assertEqual(run("crates/base/tests/common/book.rs")["clippy_packages"], "app base")
        self.assertEqual(true(run("config/dev.toml")), {"ui", "built", "app_lane", "clippy", "test_rest"})
        keys = run("config/keys.toml", text=TABLE.replace('build-inputs = ["config/keys.toml"]',
                                                          'build-inputs = ["config/keys.toml"]\n[members.wire]\n'
                                                          'build-inputs = ["config/keys.toml"]'))
        self.assertEqual(keys["clippy_packages"], "app browser verify wire")

    def test_a_path_no_rule_or_member_names_runs_every_job(self):
        result = run("docs/guide.md", ".github/workflows/ci.yaml")
        self.assertEqual(true(result), {"prose", "sources", "deny", "replay", "chain", "image", "browser_check",
                                        "feeds", "ui", "built", "base_lane", "app_lane", "clippy", "test_rest"})
        self.assertEqual(result["clippy_packages"], "app base browser verify wire")
        self.assertEqual(result["test_rest_packages"], "app browser verify wire")

    def test_a_rule_naming_every_job_runs_every_job(self):
        self.assertEqual(true(run("crates/app/tests/README.md")), true(run(".github/workflows/ci.yaml")))

    def test_member_in_a_path_outside_every_member_runs_every_job(self):
        self.assertEqual(true(run("crates/gone/Cargo.toml")), true(run(".github/workflows/ci.yaml")))

    def test_the_workspace_manifest_runs_every_lane(self):
        result = run("Cargo.toml")
        self.assertEqual(result["clippy_packages"], "app base browser verify wire")
        self.assertNotIn("prose", true(result))
        self.assertNotIn("sources", true(result))


class LockfileTest(unittest.TestCase):
    def changed(self, old, new):
        return LOCK.replace(old, new)

    def test_a_package_one_member_reaches_runs_that_members_lane_and_those_above(self):
        head = self.changed('name = "rsa"\nversion = "0.9.8"', 'name = "rsa"\nversion = "0.9.9"')
        result = run("Cargo.lock", base_lock=LOCK, head_lock=head)
        self.assertEqual(result["clippy_packages"], "app browser verify")
        self.assertEqual(true(result), {"deny", "browser_check", "ui", "built", "app_lane", "clippy", "test_rest"})

    def test_a_package_two_members_reach_runs_both(self):
        head = self.changed('checksum = "bbbb"', 'checksum = "dddd"')
        self.assertEqual(run("Cargo.lock", base_lock=LOCK, head_lock=head)["clippy_packages"], "app base")

    def test_a_package_added_to_one_member_runs_that_member(self):
        head = self.changed('dependencies = ["serde"]', 'dependencies = ["serde", "tokio"]')
        self.assertEqual(run("Cargo.lock", base_lock=LOCK, head_lock=head)["clippy_packages"], "app base")

    def test_a_package_removed_from_the_lockfile_runs_the_members_that_reached_it(self):
        head = LOCK.replace('dependencies = ["base", "tokio", "verify", "wire"]',
                            'dependencies = ["base", "verify", "wire"]')
        head = head.replace(LOCK[LOCK.index('[[package]]\nname = "tokio"'):LOCK.index('[[package]]\nname = "verify"')],
                            "")
        self.assertEqual(run("Cargo.lock", base_lock=LOCK, head_lock=head)["clippy_packages"], "app")

    def test_no_base_counts_every_package_as_changed(self):
        result = run("Cargo.lock", base_lock="", head_lock=LOCK)
        self.assertEqual(result["clippy_packages"], "app base browser verify wire")

    def test_an_entry_no_member_reaches_is_linted_whole_and_tested_nowhere(self):
        head = LOCK + '\n[[package]]\nname = "stray"\nversion = "1.0.0"\n' \
                      'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
        result = run("Cargo.lock", base_lock=LOCK, head_lock=head)
        self.assertEqual(true(result), {"deny", "clippy"})
        self.assertEqual(result["clippy_packages"], "app base browser verify wire")
        self.assertEqual(result["test_rest_packages"], "")

    def test_a_lockfile_change_with_no_lockfiles_given_runs_every_job(self):
        self.assertEqual(true(run("Cargo.lock")), true(run(".github/workflows/ci.yaml")))

    def test_an_unchanged_lockfile_runs_no_lane(self):
        self.assertEqual(true(run("Cargo.lock", base_lock=LOCK, head_lock=LOCK)), {"deny"})

    def test_a_dependency_named_with_its_version_resolves_to_that_version(self):
        lock = LOCK + '\n[[package]]\nname = "serde"\nversion = "2.0.0"\n' \
                      'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
        lock = lock.replace('dependencies = ["serde"]', 'dependencies = ["serde 2.0.0"]')
        packages = ci_areas.lock_packages(lock)
        self.assertEqual(packages[("base", "0.1.0", None)][1],
                         {("serde", "2.0.0", "registry+https://github.com/rust-lang/crates.io-index")})
        with self.assertRaises(ci_areas.Unusable):
            ci_areas.lock_packages(lock.replace('"serde 2.0.0"', '"serde"'))


COMMENT_ONLY = TABLE + textwrap.dedent("""
    [comment-only]
    ".rs" = ["prose"]
    ".sol" = ["chain"]
    ".sh" = []
    """)


class CommentOnlyTest(unittest.TestCase):
    """Tests the short areas that a path runs when `scripts/check-comment-only.py` proves it changes only comments."""

    def short(self, *paths, proven=None, text=COMMENT_ONLY):
        return run(*paths, text=text, comment_only=set(paths) if proven is None else proven)

    def test_a_proven_rust_file_lints_its_member_and_runs_no_lane_or_scenario(self):
        result = self.short("crates/app/src/sequencer.rs")
        self.assertEqual(true(result), {"sources", "prose", "clippy"})
        self.assertEqual((result["clippy_packages"], result["test_rest_packages"]), ("app", ""))

    def test_a_proven_rust_file_in_a_member_others_depend_on_lints_that_member_alone(self):
        result = self.short("crates/wire/src/lib.rs")
        self.assertEqual((result["clippy_packages"], result["test_rest_packages"]), ("wire", ""))
        self.assertFalse(result["base_lane"] or result["app_lane"])

    def test_an_unproven_path_beside_a_proven_one_keeps_its_usual_areas(self):
        both = self.short("crates/app/src/feeds/venue.rs", "crates/base/src/chain.rs",
                          proven={"crates/base/src/chain.rs"})
        alone = run("crates/app/src/feeds/venue.rs")
        self.assertEqual(true(both), true(alone) | {"prose"})
        self.assertEqual(both["clippy_packages"], "app base")

    def test_a_proven_solidity_or_shell_file_runs_its_kinds_areas(self):
        self.assertEqual(true(self.short("contracts/src/Vault.sol", text=COMMENT_ONLY.replace(
            '[[rules]]\npaths = ["Cargo.lock"]', '[[rules]]\npaths = ["contracts/*"]\nareas = ["image"]\n\n'
            '[[rules]]\npaths = ["Cargo.lock"]'))), {"chain"})
        self.assertEqual(true(self.short("docs/build.sh")), set())

    def test_a_proven_input_keeps_the_lane_of_each_member_that_reads_it(self):
        for path, lanes in [("config/dev.toml", {"app_lane"}), ("config/keys.toml", {"app_lane"}),
                            ("research/vectors/run.sh", {"base_lane"})]:
            with self.subTest(path=path):
                result = self.short(path)
                self.assertEqual({name for name in ("base_lane", "app_lane") if result[name]}, lanes)
                self.assertNotIn("replay", true(result))

    def test_a_path_whose_rule_runs_every_job_keeps_every_job(self):
        text = COMMENT_ONLY.replace("[[rules]]", '[[rules]]\npaths = ["crates/app/src/special.rs"]\nareas = ["@all"]\n'
                                    '\n[[rules]]', 1)
        self.assertEqual(true(self.short("crates/app/src/special.rs", text=text)),
                         true(run(".github/workflows/ci.yaml")))

    def test_a_rust_file_outside_every_member_or_an_unlisted_kind_keeps_its_usual_areas(self):
        for path in ["research/vectors/gen.rs", "research/vectors/run.py"]:
            with self.subTest(path=path):
                self.assertEqual(self.short(path), run(path))

    def test_no_proven_path_changes_nothing(self):
        self.assertEqual(self.short("crates/app/src/sequencer.rs", proven=set()), run("crates/app/src/sequencer.rs"))

    def test_the_table_refuses_a_kind_that_is_no_suffix_or_names_a_member_or_every_job(self):
        for section in ['"rs" = []', '".rs" = ["@member"]', '".rs" = ["@all"]', '".rs" = ["unknown"]']:
            with self.subTest(section=section), self.assertRaises(ci_areas.Unusable):
                table(TABLE + f"\n[comment-only]\n{section}\n")


class TableTest(unittest.TestCase):
    def refused(self, text):
        with self.assertRaises(ci_areas.Unusable):
            table(text)

    def test_refuses_an_unknown_area_group_member_or_key(self):
        self.refused(TABLE.replace('areas = ["feeds"]', 'areas = ["fedes"]'))
        self.refused(TABLE.replace('areas = ["@member", "chain"]', 'areas = ["@member", "@chains"]'))
        self.refused(TABLE.replace("[members.browser]", "[members.browsr]"))
        self.refused(TABLE.replace('base_lane = "base"', 'base_lane = "bse"'))
        self.refused(TABLE.replace("all-lanes = true", "all-lanes = true\nlanes = true"))
        self.refused(TABLE.replace('member-area = "sources"', 'member-area = "source"'))
        self.refused(TABLE.replace("[test-rest]", "[test_rest]"))

    def test_refuses_an_output_named_twice(self):
        self.refused(TABLE.replace('built = ["@prebuilt"]', 'prose = ["@prebuilt"]'))


class GuardHelperTest(unittest.TestCase):
    """Tests the parsers that the repository's guards use to read source files and CI steps."""

    def test_reads_every_shape_of_module_path(self):
        text = ("use crate::liveness::caller::{Caller, Endpoint};\nuse super::super::fetch;\nuse super::*;\n"
                "use crate::{api::tests, stats};\nlet x = crate::metrics::latency::record(1);\n")
        self.assertEqual(module_paths(text, ["verify", "tests", "relay"]),
                         [["liveness", "caller"], ["liveness", "caller", "Caller"], ["liveness", "caller", "Endpoint"],
                          ["verify", "fetch"], ["verify", "tests"], ["api", "tests"], ["stats"],
                          ["metrics", "latency", "record"]])

    def test_finds_each_test_function_in_its_inline_modules(self):
        source = textwrap.dedent("""
            fn helper() { let s = "}"; let raw = r#"{ "a": { } }"#; let c = '{'; }
            #[test]
            fn top() {}
            mod tests {
                // a } in a comment
                #[tokio::test]
                async fn inner() {}
                fn not_a_test() {}
                mod deeper { #[test] fn deepest() { if true { } } }
            }
            #[test]
            fn after() {}
        """)
        self.assertEqual(rust_tests(source), {((), "top"), (("tests",), "inner"), (("tests", "deeper"), "deepest"),
                                              ((), "after")})
        # A `cfg(test)` attribute does not mark a test. An attribute before a module does not mark anything inside the
        # module.
        self.assertEqual(rust_tests("#[cfg(test)]\nmod tests {\n    fn helper() {}\n    #[test]\n    fn t() {}\n}\n"),
                         {(("tests",), "t")})

    def test_takes_a_steps_filters_and_not_its_flags_values(self):
        line = ("cargo test -p engine-core --features short-turns --test mass_events_benchmark --locked -- --ignored "
                "--test-threads=1 mass_ levels::tests::the_level_path")
        self.assertEqual(step_filters(line), ["mass_", "levels::tests::the_level_path"])

    def test_reads_a_scripts_variables_into_its_later_lines(self):
        text = ('echo "$crash"\ncrash=a_3000_case\n# test=commented::out\nrun "mass::$crash" \\\n  --exact\n'
                "echo ${crash} $unset\n")
        # A variable is replaced by its value only on the lines after the line that sets it.
        self.assertEqual(script_lines(text), [
            'echo "$crash"', "crash=a_3000_case", 'run "mass::a_3000_case"    --exact', "echo a_3000_case $unset"])

    def test_reads_each_commands_own_flags(self):
        line = ('cargo build -p engine-node --example sign && cargo test --package=engine-core --test "steps" 2>&1 || '
                "echo --tests & cargo run --example=fixtures | tee out")
        commands = commands_of(line)
        self.assertEqual([PACKAGE.search(command)[1] if PACKAGE.search(command) else None for command in commands],
                         ["engine-node", "engine-core", None, None, None])
        self.assertEqual([flag_values(command, "--example") for command in commands],
                         [["sign"], [], [], ["fixtures"], []])
        self.assertEqual([flag_values(command, "--test") for command in commands], [[], ["steps"], [], [], []])

    def test_matches_a_metric_by_its_name_a_suffix_the_registry_adds_or_a_prefix(self):
        self.assertTrue(names_metric("orders", "orders"))
        self.assertTrue(names_metric("orders_total", "orders"))
        self.assertTrue(names_metric("fill_seconds_bucket", "fill_seconds"))
        self.assertTrue(names_metric("alert_", "alert_pages"))
        self.assertFalse(names_metric("alert", "alert_pages"))
        self.assertFalse(names_metric("orders", "orders_total"))


class TreeTest(unittest.TestCase):
    """Tests the module tree that the repository's guards traverse, using files that the test defines."""

    FILES = {
        "crates/app/src/lib.rs": textwrap.dedent("""
            mod code;
            #[cfg(test)]
            #[path = "../../base/tests/common/mod.rs"]
            mod common;
            #[cfg(test)]
            #[allow(dead_code)]
            pub(crate) mod load;
        """),
        "crates/app/src/code.rs": "mod other;\n#[cfg(test)] mod helper;\n",
        "crates/app/src/code/other.rs": "",
        "crates/app/src/code/helper.rs": "",
        "crates/app/src/load/mod.rs": "mod node;\n",
        "crates/app/src/load/node.rs": "use crate::common::book::build;\nuse crate::code::helper;\n",
        "crates/app/src/api/mod.rs": "mod stream;\n",
        "crates/app/src/api/stream/mod.rs": "mod signed;\n#[cfg(test)]\nmod fake;\n",
        "crates/app/src/api/stream/signed.rs": "pub(crate) mod chain;\n#[cfg(test)]\nmod vectors;\n",
        "crates/app/src/api/stream/signed/chain.rs": "",
        "crates/app/src/api/stream/signed/vectors.rs": "",
        "crates/app/src/api/stream/fake.rs": "",
        "crates/base/tests/common/mod.rs": "pub mod book;\npub mod other;\n",
        "crates/base/tests/common/book/mod.rs": "",
        "crates/base/tests/common/other.rs": "",
        "crates/app/tests/steps.rs": '#[path = "steps/mass.rs"]\nmod mass;\n',
        "crates/app/tests/steps/mass.rs": "",
    }

    def setUp(self):
        self.tree = Tree(self.FILES, self.FILES.__getitem__)

    def test_a_module_below_one_declared_under_cfg_test_is_test_only(self):
        test_only = {path for path in self.FILES if self.tree.is_test_only(path)}
        self.assertEqual(test_only, {
            "crates/app/src/code/helper.rs", "crates/app/src/load/mod.rs", "crates/app/src/load/node.rs",
            "crates/app/src/api/stream/signed/vectors.rs", "crates/app/src/api/stream/fake.rs",
            "crates/base/tests/common/mod.rs", "crates/base/tests/common/book/mod.rs",
            "crates/base/tests/common/other.rs", "crates/app/tests/steps.rs", "crates/app/tests/steps/mass.rs"})

    def test_a_module_is_where_its_parents_path_attribute_puts_it(self):
        self.assertEqual(self.tree.module_depth("crates/app/src", ["common", "book", "build"]),
                         (2, "crates/base/tests/common/book/mod.rs"))
        self.assertEqual(self.tree.module_depth("crates/app/src", ["code", "other", "Item"]),
                         (2, "crates/app/src/code/other.rs"))
        # The search starts from a test binary's file.
        self.assertEqual(self.tree.module_depth("crates/app/tests", ["mass", "case"], root="crates/app/tests/steps.rs"),
                         (1, "crates/app/tests/steps/mass.rs"))

    def test_a_modules_children_are_below_a_mod_rs_or_a_file_named_as_it(self):
        self.assertEqual(self.tree.children("crates/app/src/api/stream/mod.rs"),
                         {"crates/app/src/api/stream/signed.rs", "crates/app/src/api/stream/signed/chain.rs"})
        self.assertEqual(self.tree.children("crates/app/src/api/stream/signed.rs"),
                         {"crates/app/src/api/stream/signed/chain.rs"})

    def test_a_test_only_reach_follows_the_modules_below_and_the_harness_a_path_attribute_takes(self):
        self.assertEqual(self.tree.reach_test_only("crates/app/src/load/mod.rs"), [
            "crates/app/src/code/helper.rs", "crates/app/src/load/mod.rs", "crates/app/src/load/node.rs",
            "crates/base/tests/common/book/mod.rs", "crates/base/tests/common/mod.rs"])


class RepositoryTest(unittest.TestCase):
    """Tests the repository's own table against the workspace and the tracked files."""

    @classmethod
    def setUpClass(cls):
        cls.workspace = ci_areas.Workspace.read()
        cls.table = ci_areas.Table.load(ci_areas.TABLE.read_text(), cls.workspace)
        root = ci_areas.ROOT
        cls.tracked = subprocess.run(["git", "ls-files"], cwd=root, check=True, capture_output=True,
                                     text=True).stdout.splitlines()
        cls.tree = Tree(cls.tracked, lambda path: (root / path).read_text())

    def test_every_rule_pattern_is_the_first_to_name_a_tracked_file(self):
        # A pattern that an earlier rule shadows matches no file first. The patterns below are fallbacks for files
        # that a crate or a scenario may add later. No tracked file reaches them at present. They cover a crate's
        # benchmarks and nested READMEs, the test-only modules that earlier rules match in each crate, and a scenario
        # script that no rule names.
        fallbacks = {"crates/*/benches/*", "crates/*/*/README.md", "crates/*/src/*/scenario/*",
                     "crates/*/src/*_scenario.rs", "crates/*/src/*_scenario/*", "scripts/dev-*"}
        first = {path: self.table.rule_for(path) for path in self.tracked}
        for rule in self.table.rules:
            for pattern in rule.paths:
                if pattern in fallbacks:
                    continue
                with self.subTest(pattern=pattern):
                    self.assertTrue(any(first[path] is rule and ci_areas.fnmatch.fnmatchcase(path, pattern)
                                        for path in self.tracked))

    def test_every_member_input_names_a_tracked_file(self):
        for name, member in self.table.members.items():
            for pattern in member.get("build-inputs", []) + member.get("test-inputs", []):
                with self.subTest(member=name, pattern=pattern):
                    self.assertTrue(any(ci_areas.fnmatch.fnmatchcase(path, pattern) for path in self.tracked))

    def compiled(self, member):
        """Returns the tracked Rust files that `member` compiles.

        These are the member's own files, and the files of each module that it takes from another member's directory
        through `#[path]`. Every file beside such a module is also included.
        """
        directory = self.workspace.dirs[member]
        files = {path for path in self.tracked if path.startswith(directory + "/") and path.endswith(".rs")}
        for path in sorted(files):
            for target in PATH_ATTRIBUTE.findall((ci_areas.ROOT / path).read_text()):
                module = os.path.dirname(os.path.normpath(os.path.join(os.path.dirname(path), target)))
                if not module.startswith(directory + "/"):
                    files |= {file for file in self.tracked if file.startswith(module + "/") and file.endswith(".rs")}
        return files

    def test_every_file_a_member_reads_from_outside_its_directory_runs_its_lane(self):
        # This test checks each file that a member's compiled files name outside the member's directory. These are
        # the paths in `include_str!`, `include_bytes!` and `#[path]`. They also include the paths joined to
        # `CARGO_MANIFEST_DIR`, and every string that names a tracked file or directory, as a test that reads from the
        # root names it. Each file must lead into the code of a member that this member depends on, or must match the
        # member's inputs.
        for member in self.workspace.dirs:
            directory = self.workspace.dirs[member]
            spec = self.table.members.get(member, {})
            inputs = spec.get("test-inputs", []) + spec.get("build-inputs", [])
            for path in sorted(self.compiled(member)):
                text = (ci_areas.ROOT / path).read_text()
                here = os.path.dirname(path)
                targets = [os.path.join(here, first or second) for first, second in INCLUDE.findall(text)]
                targets += [os.path.join(directory, found.lstrip("/")) for found in MANIFEST.findall(text)]
                targets += [literal for literal in LITERAL.findall(text) if self.names_tracked(literal)]
                # Tests run in their crate's directory, so a relative path starts from that directory.
                relative = [os.path.normpath(os.path.join(directory, found)) for found in RELATIVE.findall(text)]
                targets += [found for found in relative if self.names_tracked(found)]
                for target in map(os.path.normpath, targets):
                    owner = self.workspace.member_of(target)
                    if owner == member or target in UNCHECKED:
                        continue
                    if owner in self.workspace.closure(member):
                        inside = target[len(self.workspace.dirs[owner]) + 1:]
                        if not inside.startswith(ci_areas.TEST_DIRS):
                            continue
                    files = [file for file in self.tracked if file == target or file.startswith(target + "/")]
                    with self.subTest(member=member, path=path, target=target):
                        self.assertTrue(files)
                        self.assertTrue(all(any(ci_areas.fnmatch.fnmatchcase(file, pattern) for pattern in inputs)
                                            for file in files))

    def names_tracked(self, literal):
        return any(file == literal or file.startswith(literal.rstrip("/") + "/") for file in self.tracked)

    def test_every_crate_file_the_contracts_read_runs_the_contracts_job(self):
        for path in self.tracked:
            if not path.startswith("contracts/"):
                continue
            for target in CONTRACT_READ.findall((ci_areas.ROOT / path).read_text(errors="replace")):
                if target not in self.tracked:
                    continue
                with self.subTest(path=path, target=target):
                    self.assertIn("contracts", ci_areas.select([target], self.table, self.workspace).areas)

    def test_every_file_with_short_turns_code_runs_the_short_turns_build(self):
        # Two kinds of file must run the short-turns build. One kind names the feature. The other is code that reads the
        # turn length that the feature shortens. The short-turns tests and scenario run both kinds. A test elsewhere
        # that reads the turn length runs only in the default build.
        for path in self.tracked:
            if not path.endswith(".rs"):
                continue
            text = (ci_areas.ROOT / path).read_text()
            member = self.workspace.member_of(path)
            inside = path[len(self.workspace.dirs[member]) + 1:] if member else ""
            code = member is not None and not inside.startswith(ci_areas.TEST_DIRS) and not TEST_ONLY.search(path)
            if 'feature = "short-turns"' in text or (code and TURN_LENGTH.search(text)):
                with self.subTest(path=path):
                    selection = ci_areas.select([path], self.table, self.workspace)
                    self.assertTrue(selection.every_job or "short_turns" in selection.areas)

    def named_tests(self):
        """Returns a list of (source, areas, name, file, filter, ignored, exact, start) tuples.

        There is one tuple for each test that a scenario script or a CI step names, and for each file that the name
        resolves to. A name that resolves to no file gets one tuple whose file is `None`.

        - `areas` are the areas of the script's rule, or the area of the job that contains the CI step.
        - `filter` says that `cargo test` takes the name as a filter. In a script that runs `cargo test`, any module
          path is a filter. On a CI step's line, a bare name is a filter too.
        - `ignored` says that the source runs ignored tests.
        - `exact` says that the name must be a whole test's name. That holds on a `cargo test` line with `--exact`, and
          elsewhere in a script whose `cargo test` lines take a variable together with `--exact`.
        - `start` applies to a module path on a `cargo test` line that names an integration test binary. Such a path
          resolves in that binary, and `start` is the number of its segments that name the file. It is `None` for a name
          in a crate's library.
        """
        named = []
        for script in self.tracked:
            if script.startswith("scripts/dev-") and script.endswith(".sh"):
                rule = self.table.rule_for(script)
                areas = self.table.expand(rule.areas, None) if rule else None
                lines = script_lines((ci_areas.ROOT / script).read_text())
                commands = [line for line in lines if "cargo test" in line]
                ignored = any(IGNORED.search(line) for line in commands)
                variables_exact = any("$" in line and "--exact" in line for line in commands)
                for line in lines:
                    exact = "--exact" in line if "cargo test" in line else variables_exact
                    names = set(TEST_NAME.findall(line)) | (set(step_filters(line)) if "cargo test" in line else set())
                    for name in names:
                        named.append((script, areas, name, bool(commands), ignored, exact, self.binary_of(line)))
        job, area = None, None
        for line in (ci_areas.ROOT / ".github/workflows/ci.yaml").read_text().replace("\\\n", " ").splitlines():
            if found := re.fullmatch(r"  ([a-z0-9-]+):", line):
                job, area = found[1], None
            elif found := re.search(r"needs\.changes\.outputs\.(\w+) == 'true'", line):
                area = area or found[1]
            elif "cargo test" in line and area is not None:
                # A job on a lane follows the crate graph, so it runs for every file of its crate.
                areas = {area} if area in self.table.areas else set()
                for name in step_filters(line):
                    named.append((f"ci.yaml {job}", areas, name, True, bool(IGNORED.search(line)), "--exact" in line,
                                  self.binary_of(line)))
        found = {}
        for source, areas, name, is_filter, ignored, exact, binary in named:
            if areas is None or name in NOT_TESTS:
                continue
            key = (source, name)
            if key in found:
                _, _, _, was_filter, was_ignored, was_exact, was_binary = found[key]
                is_filter, ignored, exact = is_filter or was_filter, ignored or was_ignored, exact or was_exact
                binary = binary or was_binary
            found[key] = (source, areas, name, is_filter, ignored, exact, binary)
        return [(source, areas, name, file, is_filter, ignored, exact, start)
                for source, areas, name, is_filter, ignored, exact, binary in (found[key] for key in sorted(found))
                for file, start in (self.resolve_test(name, binary) or [(None, None)])]

    def binary_of(self, line):
        """Returns the root file of the integration test binary that a `cargo test` command on `line` names.

        The command names the binary with `--test`. The function returns `None` when the line names no such binary.
        """
        for command in commands_of(line):
            crate, binaries = PACKAGE.search(command), flag_values(command, "--test")
            if "cargo test" in command and crate and binaries and crate[1] in self.workspace.dirs:
                tests = f"{self.workspace.dirs[crate[1]]}/tests"
                return next((root for root in (f"{tests}/{binaries[0]}.rs", f"{tests}/{binaries[0]}/main.rs")
                             if root in self.tree.tracked), None)
        return None

    def resolve_test(self, name, binary):
        """Returns a (file, start) pair for each file that a test name resolves to.

        A module path on a line that names a test binary resolves in that binary's modules. The file there must define a
        function that the path's last segment names or begins. Any other name resolves in a crate's library, with a
        `start` of `None`.
        """
        if binary is None or "::" not in name:
            return [(file, None) for file in self.defining_files(name)]
        segments = name.split("::")
        start, file = self.tree.module_depth(os.path.dirname(binary), segments[:-1], root=binary)
        file = file or binary
        if re.search(rf"\bfn {segments[-1]}\w*\s*[(<]", self.tree.text(file)):
            return [(file, start)]
        return []

    def test_every_test_a_job_names_resolves_to_a_file(self):
        for source, _, name, file, is_filter, _, exact, start in self.named_tests():
            if is_filter:
                with self.subTest(source=source, name=name):
                    self.assertIsNotNone(file)
                    if exact:
                        self.assertTrue(self.names_a_test(name, file, start))

    def names_a_test(self, name, file, start=None):
        """Returns whether `name` is the whole path of a test that `file` defines.

        The modules of the path below the file must be inline modules of the file. They must surround a function that
        has a test attribute and the name that the path ends with. `start` is the number of segments that name the file
        in a test binary.
        """
        segments = name.split("::")
        text = (ci_areas.ROOT / file).read_text()
        if start is None and "/src/" in file:
            below = module_of(file)
            directory = file.split("/src/")[0] + "/src"
            if segments[:len(below)] != below or self.tree.module_file(directory, below) != file:
                return False
            start = len(below)
        return (tuple(segments[start or 0:-1]), segments[-1]) in rust_tests(text)

    def assert_runs(self, path, areas, **context):
        with self.subTest(**context, path=path):
            selection = ci_areas.select([path], self.table, self.workspace)
            self.assertTrue(selection.every_job or areas <= selection.areas, sorted(areas - selection.areas))

    def test_every_test_a_job_runs_by_name_runs_that_job_when_its_file_changes(self):
        for source, areas, name, file, _, _, _, _ in self.named_tests():
            if file is not None:
                self.assert_runs(file, areas, source=source, name=name)

    def test_every_test_only_file_and_input_an_ignored_named_test_reaches_runs_its_job(self):
        # An ignored test runs only in the job that names it. A change to a file that the test reaches must therefore
        # run that job too. One kind of file is a test-only helper that the test reaches through `crate::` and `super::`
        # paths and the modules beside it. The other kind is a file that the test reads from outside the crates or from
        # a crate's test directories. A helper that is code belongs to the module families. A committed reference log
        # never changes, as the `reference-logs-frozen` job checks.
        for source, areas, name, start in self.ignored_tests():
            for helper in self.tree.reach_test_only(start):
                self.assert_runs(helper, areas, source=source, name=name)
                for read in self.reads(helper):
                    member = self.workspace.member_of(read)
                    inside = read[len(self.workspace.dirs[member]) + 1:] if member else ""
                    if member is None or (inside.startswith(ci_areas.TEST_DIRS) and not REFERENCE_LOG.search(read)):
                        self.assert_runs(read, areas, source=source, name=name, helper=helper)

    def test_every_module_an_ignored_named_test_calls_from_its_file_runs_its_job(self):
        # This test covers the family code that an ignored test drives directly, through the `crate::` and `super::`
        # paths in the test's own file. Code that the test reaches only through other code is left to the full runs, as
        # the families say.
        for source, areas, name, start in self.ignored_tests():
            for called in self.tree.called(start):
                if not self.tree.is_test_only(called):
                    self.assert_runs(called, areas, source=source, name=name, start=start)

    def ignored_tests(self):
        """Returns a (source, areas, name, file) tuple for each file that holds an ignored test that a job names.

        When the job names a test, the file is the one that defines it. When the job names a module, the files are
        those in the module that hold an ignored test.
        """
        found = []
        for source, areas, name, file, _, ignored, _, _ in self.named_tests():
            if file is None or not ignored:
                continue
            last = name.split("::")[-1]
            text = (ci_areas.ROOT / file).read_text()
            if re.search(rf"#\[ignore[^\]]*\]\s*(?:#\[[^\]]*\]\s*)*(?:async\s+)?fn {last}\w*", text):
                found.append((source, areas, name, file))
            # A filter that names a module also selects every test below the module.
            if file.endswith(f"/{last}.rs") or file.endswith(f"/{last}/mod.rs"):
                module = file[:-len("mod.rs")] if file.endswith("/mod.rs") else file[:-len(".rs")] + "/"
                inside = [path for path in self.tracked if path.startswith(module) and path.endswith(".rs")]
                for path in [file, *inside]:
                    if "#[ignore" in (ci_areas.ROOT / path).read_text() and (source, areas, name, path) not in found:
                        found.append((source, areas, name, path))
        return found

    def reads(self, path):
        """Returns every tracked path that `path` names as a file that it reads."""
        text = (ci_areas.ROOT / path).read_text()
        member = self.workspace.member_of(path)
        directory = self.workspace.dirs[member]
        here = os.path.dirname(path)
        targets = [os.path.join(here, first or second) for first, second in INCLUDE.findall(text)]
        targets += [os.path.join(directory, found.lstrip("/")) for found in MANIFEST.findall(text)]
        targets += LITERAL.findall(text)
        targets += [os.path.join(directory, found) for found in RELATIVE.findall(text)]
        return sorted({os.path.normpath(target) for target in targets} & set(self.tracked))

    def defining_files(self, name):
        """Returns the tracked files that the test name `name` selects, as cargo's filter matches them.

        A module path selects the file of the module that it names. Otherwise it selects the file of the deepest module
        that defines a function that the path's last segment names or begins. A bare name selects every file of the
        node or the engine that defines such a function.
        """
        segments = name.split("::")
        if len(segments) == 1:
            return [path for path in self.tracked if path.startswith(("crates/node/", "crates/core/"))
                    and path.endswith(".rs")
                    and re.search(rf"\bfn {name}\w*\s*[(<]", (ci_areas.ROOT / path).read_text())]
        for directory in ("crates/node/src", "crates/core/src"):
            base = "/".join([directory, *segments])
            for module in (base + ".rs", base + "/mod.rs"):
                if module in self.tracked:
                    return [module]
            for depth in range(len(segments) - 1, 0, -1):
                base = "/".join([directory, *segments[:depth]])
                for module in (base + ".rs", base + "/mod.rs"):
                    if module in self.tracked and re.search(rf"\bfn {segments[-1]}\w*\s*[(<]",
                                                            (ci_areas.ROOT / module).read_text()):
                        return [module]
        return []

    def scenario_scripts(self):
        """Returns a (script, areas, text) tuple for each scenario script.

        The text consists of the non-comment lines of the script and of every scenario script that it runs or sources.
        """
        scripts = {path: (ci_areas.ROOT / path).read_text() for path in self.tracked
                   if path.startswith("scripts/dev-") and path.endswith((".sh", ".py"))}
        found = []
        for script in sorted(scripts):
            rule = self.table.rule_for(script)
            areas = self.table.expand(rule.areas, None) if rule else None
            if areas is None:
                continue
            seen, stack, texts = set(), [script], []
            while stack:
                path = stack.pop()
                if path in seen or path not in scripts:
                    continue
                seen.add(path)
                text = "\n".join(script_lines(scripts[path]))
                texts.append(text)
                stack += [f"scripts/{found}" for found in SCRIPT_NAME.findall(text)]
            found.append((script, areas, "\n".join(texts)))
        return found

    def routes(self):
        """Returns a (pattern, route, handler files) tuple for every `/v1` route that the node declares.

        The handler files are the module of each handler and the modules that it declares below it. A handler named
        without a path is either in the route file itself or in a child module that the route file imports.
        """
        routes = []
        for path in sorted(self.tracked):
            if path.startswith("crates/node/src/api/") and path.endswith(".rs") and not TEST_ONLY.search(path):
                text = (ci_areas.ROOT / path).read_text()
                for route, handler in ROUTE.findall(text):
                    modules = [first for first, _ in re.findall(r"\b(\w+)::(\w+)", handler)
                               if first not in ("axum", "routing")]
                    for name in re.findall(r"\b(?:get|post|put|delete)\((\w+)\)", handler):
                        modules += re.findall(rf"\buse (?:self::)?(\w+)::(?:\{{[^}}]*\b{name}\b|{name}\b)", text)
                    handlers = {file for module in modules for file in (f"crates/node/src/api/{module}.rs",
                                                                        f"crates/node/src/api/{module}/mod.rs")
                                if file in self.tracked}
                    # A handler module's own children are its code too; the router's are other routes'.
                    files = handlers | {child for file in handlers for child in self.tree.children(file)} or {path}
                    routes.append((re.compile("^" + re.sub(r"\{[^}]+\}", "[^/]+", route) + "$"), route, files))
        return routes

    def assert_requests_run(self, text, areas, routes, **context):
        """Asserts that a change to a route's handler files runs `areas`, for each route that `text` requests.

        A variable or a format argument in a request stands for one path segment. A request that ends in `/` also
        matches each route that starts with it.
        """
        for raw in set(REQUEST.findall(text)):
            request = re.sub(r"\$\{[^}]*\}|\$\([^)]*\)|\$\w+|\{[^}]*\}", "X", raw.split("?")[0])
            for pattern, route, files in routes:
                if pattern.match(request) or (request.endswith("/") and route.startswith(request)):
                    for file in sorted(files):
                        self.assert_runs(file, areas, route=route, **context)

    def test_every_route_a_scenario_requests_runs_that_scenario(self):
        # The requests come from a scenario script and the scripts that it runs or sources. They also come from the
        # file of an ignored named test and the test-only helpers that the file reaches.
        routes = self.routes()
        self.assertTrue(routes)
        for script, areas, text in self.scenario_scripts():
            self.assert_requests_run(text, areas, routes, source=script)
        for source, areas, name, start in self.ignored_tests():
            for helper in self.tree.reach_test_only(start):
                self.assert_requests_run((ci_areas.ROOT / helper).read_text(), areas, routes, source=source,
                                         helper=helper)

    def test_every_metric_a_scenario_scrapes_runs_that_scenario(self):
        # A script that scrapes `/metrics` depends on two kinds of file. One kind registers each `engine_` metric that
        # the script greps. The other kind serves the `/metrics` route.
        code = {path: (ci_areas.ROOT / path).read_text() for path in self.tracked
                if path.startswith("crates/node/src/") and path.endswith(".rs") and not self.tree.is_test_only(path)}
        listeners = [path for path, text in code.items() if '.route("/metrics"' in text]
        self.assertTrue(listeners)
        crates = {name.replace("engine-", "").replace("-", "_") for name in self.workspace.dirs}
        for script, areas, text in self.scenario_scripts():
            if "/metrics" not in text:
                continue
            for path in listeners:
                self.assert_runs(path, areas, source=script)
            for name in sorted(set(METRIC.findall(text)) - crates):
                found = [path for path, body in code.items() for literal in re.findall(r'"([a-z0-9_]+)"', body)
                         if names_metric(name, literal)]
                with self.subTest(source=script, metric=f"engine_{name}"):
                    self.assertTrue(found)
                for path in sorted(set(found)):
                    self.assert_runs(path, areas, source=script, metric=f"engine_{name}")

    def test_every_example_a_scenario_runs_runs_that_scenario(self):
        # The examples are those that a script builds with `--example`, and those of the scripts that it runs or
        # sources.
        for script, areas, text in self.scenario_scripts():
            for command in (command for line in text.splitlines() for command in commands_of(line)):
                crates = PACKAGE.findall(command)
                for example in flag_values(command, "--example"):
                    with self.subTest(source=script, command=command):
                        self.assertTrue(len(crates) == 1 and re.fullmatch(r"\w+", example))
                    if not (len(crates) == 1 and re.fullmatch(r"\w+", example)):
                        continue
                    examples = f"{self.workspace.dirs[crates[0]]}/examples"
                    files = [file for file in self.tracked
                             if file == f"{examples}/{example}.rs" or file.startswith(f"{examples}/{example}/")]
                    with self.subTest(source=script, example=example):
                        self.assertTrue(files)
                    for file in files:
                        self.assert_runs(file, areas, source=script)

    def test_every_file_an_integration_test_a_job_alone_runs_reads_runs_that_job(self):
        # A CI step or a scenario script can run what the lanes do not run. That is the ignored tests of an integration
        # test binary, or its tests under a feature. Such a run compiles the binary's file, the modules below it and the
        # shared harness that it declares, and it reads the files that those include.
        commands = [(script, areas, command, line) for script, areas, text in self.scenario_scripts()
                    for line in text.splitlines() for command in commands_of(line) if "cargo test" in command]
        job, area = None, None
        for line in (ci_areas.ROOT / ".github/workflows/ci.yaml").read_text().replace("\\\n", " ").splitlines():
            if found := re.fullmatch(r"  ([a-z0-9-]+):", line):
                job, area = found[1], None
            elif found := re.search(r"needs\.changes\.outputs\.(\w+) == 'true'", line):
                area = area or found[1]
            elif "cargo test" in line and area is not None and area in self.table.areas:
                commands += [(f"ci.yaml {job}", {area}, command, line) for command in commands_of(line)
                             if "cargo test" in command]
        # Each command must name exactly one crate and one binary of its own. Its `--ignored` and `--features` flags may
        # appear anywhere on its line, because a quoted pipe may split the line into commands.
        for source, areas, command, line in commands:
            crates = PACKAGE.findall(command)
            for binary in flag_values(command, "--test"):
                with self.subTest(source=source, command=command):
                    self.assertTrue(len(crates) == 1 and re.fullmatch(r"\w+", binary))
                if not (len(crates) == 1 and re.fullmatch(r"\w+", binary)):
                    continue
                tests = f"{self.workspace.dirs[crates[0]]}/tests"
                files = [path for path in self.tracked
                         if path == f"{tests}/{binary}.rs" or path.startswith(f"{tests}/{binary}/")]
                with self.subTest(source=source, binary=binary):
                    self.assertTrue(files)
                gated = any(FEATURE_GATED.search((ci_areas.ROOT / path).read_text()) for path in files)
                if not (IGNORED.search(line) or "--features" in line or gated):
                    continue
                own = "\n".join((ci_areas.ROOT / path).read_text() for path in files)
                targets = [os.path.normpath(os.path.join(os.path.dirname(path), found)) for path in files
                           for found in PATH_ATTRIBUTE.findall((ci_areas.ROOT / path).read_text())]
                files += [target for target in targets if target in self.tracked]
                harness, reached = [], []
                if re.search(r"^mod common;", own, re.M):
                    # The binary compiles the whole harness, and runs what it reaches of it.
                    harness = [path for path in self.tracked if path.startswith(f"{tests}/common/")]
                    reached = self.tree.harness_reach(f"{tests}/common", own)
                for path in sorted(set(files + harness)):
                    self.assert_runs(path, areas, source=source, binary=binary)
                for path in sorted(set(files + reached)):
                    for read in self.reads(path):
                        self.assert_runs(read, areas, source=source, binary=binary, helper=path)

    def test_the_classifier_and_the_workflow_run_every_job(self):
        for path in [".github/workflows/ci.yaml", ".github/ci-areas.toml", "scripts/ci-areas.py",
                     "scripts/ci-areas-test.py"]:
            with self.subTest(path=path):
                self.assertTrue(ci_areas.select([path], self.table, self.workspace).every_job)

    def test_every_area_runs_for_a_change_to_some_tracked_file(self):
        reached = set()
        for path in self.tracked:
            selection = ci_areas.select([path], self.table, self.workspace)
            if not selection.every_job:
                reached |= selection.areas
        self.assertEqual(set(self.table.areas) - reached, set())

    def test_every_tracked_file_in_a_members_directory_runs_its_lane_but_the_pages(self):
        for path in self.tracked:
            member = self.workspace.member_of(path)
            rule = self.table.rule_for(path)
            if member is None or (rule is not None and not rule.source):
                continue
            with self.subTest(path=path):
                selection = ci_areas.select([path], self.table, self.workspace)
                self.assertTrue(selection.every_job or member in selection.lanes)

    def test_an_engine_node_change_skips_engine_cores_tests(self):
        result = ci_areas.outputs(ci_areas.select(["crates/node/src/sequencer/pipeline.rs"], self.table,
                                                  self.workspace), self.table, self.workspace)
        self.assertTrue(result["engine_node"])
        self.assertFalse(result["engine_core"])
        self.assertEqual(result["test_rest_packages"], "engine-node")

    def test_an_engine_core_change_runs_the_node_the_scenarios_on_deterministic_time_the_image_and_the_guest(self):
        result = ci_areas.outputs(ci_areas.select(["crates/core/src/spread_tier.rs"], self.table, self.workspace),
                                  self.table, self.workspace)
        self.assertTrue(result["engine_core"] and result["engine_node"])
        self.assertEqual(result["clippy_packages"], "engine-core engine-node")
        scenarios = {name for name in self.table.expand(["@scenarios", "image"], None) if result[name]}
        self.assertEqual(scenarios, {"scenario_tests", "recovery_scale", "image", "guest"})


if __name__ == "__main__":
    unittest.main()
