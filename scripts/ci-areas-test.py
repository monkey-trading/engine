#!/usr/bin/env python3
"""Unit tests of `scripts/ci-areas.py`, which `ci.yaml`'s `changes` job runs before it classifies a change.

    python3 -I scripts/ci-areas-test.py

The tests build small workspaces and tables of their own, then check the repository's table against the workspace
`cargo metadata` reads and the files git tracks. Each crate has a lane. A crate's lane includes the areas of the jobs
that lint and test the crate. The repository's tests also check these rules, among others:

- A change to any tracked file that a crate reads from outside its directory runs the crate's lane.
- A change to any file under `crates/` that a file in `contracts/` reads runs the contracts job.
- Every test name that a scenario script or a CI step passes to `cargo test` resolves to a file.
- A change to the file of a test that a scenario script or a CI step runs by name runs that job.

Needs Python 3.11 or later, cargo and git.
"""

import importlib.util
import os
import re
import subprocess
import sys
import textwrap
import unittest
from pathlib import Path

# Loading the script by its path would otherwise leave its bytecode beside it.
sys.dont_write_bytecode = True
SCRIPT = Path(__file__).resolve().parent / "ci-areas.py"
spec = importlib.util.spec_from_file_location("ci_areas", SCRIPT)
ci_areas = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ci_areas)

# A graph shaped like the repository's, with `app` on top:
#   base     nothing
#   wire     nothing
#   verify   wire
#   browser  verify, wire
#   app      base, verify (dev, with its `fixtures` feature), wire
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
# A string naming a path below one of the repository's top directories outside the crates.
LITERAL = re.compile(r'"((?:config|ops|scripts|contracts|research|docs|image)/[A-Za-z0-9_./-]+)"')
# A string naming a path up from the current directory, which a test reads from its crate's directory.
RELATIVE = re.compile(r'"((?:\.\./)+[A-Za-z0-9_./-]+)"')
# Forge's build output, which the Anvil scenarios build, and the root, below which a test names each file it reads by
# a string the scan checks.
UNCHECKED = {"contracts/out", "."}
# A file below `crates/` that a contract's test reads, named from the contracts' directory.
CONTRACT_READ = re.compile(r'"/?\.\./(crates/[A-Za-z0-9_./-]+)"')
# A test's module path, and a bare test name a CI step passes to `cargo test` after `--`.
TEST_NAME = re.compile(r"\b([a-z_][a-z0-9_]*(?:::[a-z_][a-z0-9_]*)+)\b")


# A path from the crate's root or up from the current module, `crate::` or one `super::` a level, to an item, a group
# of items in braces, or every item of a module.
MODULE_PATH = re.compile(r"\b(crate::|(?:super::)+)((?:[a-z_][a-z0-9_]*::)*)(\{[^{}]*\}|\*|[A-Za-z_][A-Za-z0-9_]*)")
# A scenario script another runs or sources.
SCRIPT_NAME = re.compile(r"scripts/(dev-[a-z0-9-]+\.(?:sh|py))")
# A metric name a script greps, after the registry's prefix, and the suffixes the registry adds to a name.
METRIC = re.compile(r"(?<![\w])engine_([a-z][a-z0-9_]*)")
METRIC_SUFFIXES = ("_total", "_bucket", "_sum", "_count", "_seconds")
# An API route the node declares, with its handlers, and a request a script makes.
ROUTE = re.compile(r'\.route\(\s*"(/v1/[^"]*)"\s*,\s*(.*?)\)\s*$', re.M)
REQUEST = re.compile(r"/v1/[A-Za-z0-9_/{}.$()-]*")
# The crate a `cargo` line names.
PACKAGE = re.compile(r"(?:-p|--package)[ =](engine-[a-z-]+)")
# Module paths a script names that are no test: an item a scenario test reads, named in a message.
NOT_TESTS = {"engine_core::inputs::InputRecord"}
# A test binary that compiles only under a feature.
FEATURE_GATED = re.compile(r"^#!\[cfg\(feature", re.M)
# The flag that makes `cargo test` run ignored tests.
IGNORED = re.compile(r"--(?:include-)?ignored\b")
# The turn length and the times the short-turns build derives from it.
TURN_LENGTH = re.compile(r"\b(TURN_MS|TURN_SECS|DRAW_LEAD(?:_MS)?|SET_NOTICE(?:_MS)?|BOUNDARY_OFFSET(?:_MS)?|"
                         r"TURN_HANDOVER_GRACE_MS)\b|turns::boundary")
# A committed reference log, which `reference-logs-frozen` keeps unchanged.
REFERENCE_LOG = re.compile(r"^crates/[^/]+/tests/reference/")
# A file that compiles under `cfg(test)` alone, by the repository's names for test-only modules.
TEST_ONLY = re.compile(r"(^|/)(tests?|test_support|scenario)(/|\.rs$)|_tests?(/|\.rs$)|_scenario(/|\.rs$)|bench\.rs$")


# A shell variable a script sets to one word, which its later lines read.
ASSIGNMENT = re.compile(r"^\s*(?:local\s+|readonly\s+|export\s+)?([A-Za-z_]\w*)=([A-Za-z0-9_:./@+-]+)\s*$")


def script_lines(text):
    """A shell script's lines, continuations joined and comments dropped, with each `$name` or `${name}` of a variable
    an earlier line sets to one word replaced by that word."""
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
    """The commands a shell line runs, split at `&&`, `||`, `;`, `|` and a lone `&`, but not a redirection's."""
    return re.split(r"&&|\|\||;|\||(?<![<>&])&(?![&>])", line)


def flag_values(command, flag):
    """Each value `command` gives `flag`, as `--flag value` or `--flag=value`, its quotes dropped."""
    return [value.strip("\"'") for value in re.findall(rf"{flag}(?:=|\s+)(\S+)", command)]


def module_paths(text, module):
    """The module paths, as segments, that `crate::` and `super::` paths in `text` lead to from `module`; an item in a
    group counts as a path of its own, and `*` as its module."""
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
    """(inline modules, name) for every function with a test attribute in Rust source, by its braces outside strings,
    characters and comments."""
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
    """The modules of the integration tests' shared harness, `common`, that `text` names by a path, a `use` or in a
    group, with the module the harness's root, `root`, re-exports each item it names from."""
    names = set(re.findall(r"\bcommon::(\w+)", text))
    for group in re.findall(r"\bcommon::\{([^}]*)\}", text):
        names |= {item.strip().split("::")[0] for item in group.split(",") if item.strip()}
    modules = {name for name in names if re.fullmatch(r"[a-z_]\w*", name)}
    for name in names - modules:
        modules |= set(re.findall(rf"pub(?:\([^)]*\))? use (?:self::)?(\w+)::(?:\{{[^}}]*\b{name}\b|{name}\b)", root))
    return modules


def step_filters(line):
    """The test names a CI step's `cargo test` line passes: each word but a flag and a flag's value that is a module
    path or a snake-case name."""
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
    """The module path of a source file below `src/`."""
    inside = path.split("/src/", 1)[1][:-len(".rs")].split("/")
    if inside[-1] == "mod":
        inside = inside[:-1]
    return [] if inside in (["lib"], ["main"]) else inside


def names_metric(name, literal):
    """Whether the metric a script greps as `engine_<name>` is one a registry names by the string `literal`: the same
    name, the name less a suffix the registry adds to it, or, for a name that ends in `_`, a name it begins."""
    stems = {name, *(name[:-len(suffix)] for suffix in METRIC_SUFFIXES if name.endswith(suffix))}
    return literal in stems or (name.endswith("_") and literal.startswith(name))


class Tree:
    """Tracked Rust files as modules: the file a module path names, the files that compile under `cfg(test)` alone,
    and what a file reaches through `crate::` and `super::` paths."""

    def __init__(self, tracked, read):
        self.tracked = set(tracked)
        self.read = read
        self.texts, self.test_only = {}, {}

    def text(self, path):
        if path not in self.texts:
            self.texts[path] = self.read(path)
        return self.texts[path]

    def root(self, crate):
        """The root module file of the crate whose source directory is `crate`."""
        return next((f"{crate}/{name}" for name in ("lib.rs", "main.rs") if f"{crate}/{name}" in self.tracked), None)

    def module_depth(self, crate, segments, root=None):
        """(depth, file): the deepest tracked module file a path's leading segments name in `crate`, from its root
        module or from `root`, a test binary's file, and how many segments name it. Each module is where its parent's
        `#[path]` puts it, or else beside its parent."""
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
        """The deepest tracked module file a path's leading segments name in `crate`."""
        return self.module_depth(crate, segments)[1]

    def is_test_only(self, path):
        """Whether `path` compiles under `cfg(test)` alone: by the repository's names for test-only modules, or by
        its own module, or a module above it, being declared under `#[cfg(test)]`."""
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
        """The tracked module files that `crate::` and `super::` paths in `path` name; none for an integration test's
        file, whose `crate` is the test itself."""
        if "/src/" not in path:
            return []
        crate = path.split("/src/")[0] + "/src"
        called = set()
        for segments in module_paths(self.text(path), module_of(path)):
            depth, resolved = self.module_depth(crate, segments)
            if resolved is None:
                continue
            called.add(resolved)
            # An item a module re-exports from a child is the child's code.
            if depth < len(segments):
                item = re.escape(segments[depth])
                for child in re.findall(rf"pub(?:\([^)]*\))? use (?:self::)?(\w+)::(?:\{{[^}}]*\b{item}\b|{item}\b)",
                                        self.text(resolved)):
                    _, file = self.module_depth(crate, [*segments[:depth], child])
                    if file is not None:
                        called.add(file)
        return sorted(called)

    def reach_test_only(self, file):
        """`file`, the test-only modules beside it, and the test-only files those reach, as paths, with the files of
        the integration tests' shared harness that one taking it by `#[path]` may run."""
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
        """The modules a module's file declares below it, but those that compile under `cfg(test)` alone, with
        theirs: beside a `mod.rs`, and in the directory named as any other module file."""
        directory = path[:-len("mod.rs")] if path.endswith("/mod.rs") else path[:-len(".rs")] + "/"
        found = set()
        declared = r"^\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod (\w+);"
        for name in re.findall(declared, self.text(path), re.M):
            for child in (f"{directory}{name}.rs", f"{directory}{name}/mod.rs"):
                if child in self.tracked and not self.is_test_only(child):
                    found |= {child} | self.children(child)
        return found

    def harness_reach(self, common, own):
        """The harness files a test binary, or a module that takes the harness by `#[path]`, whose text is `own` may
        run: the root, the modules it names or takes through the root's re-exports, any module that implements a type
        the root declares, and every sibling those name by path, to a fixed point."""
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
    """A path that `scripts/check-comment-only.py` proves changes only comments runs its kind's short areas."""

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
    """The parsers the repository's guards read source and CI steps with."""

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
        # A `cfg(test)` attribute marks no test, and one before a module marks nothing inside it.
        self.assertEqual(rust_tests("#[cfg(test)]\nmod tests {\n    fn helper() {}\n    #[test]\n    fn t() {}\n}\n"),
                         {(("tests",), "t")})

    def test_takes_a_steps_filters_and_not_its_flags_values(self):
        line = ("cargo test -p engine-core --features short-turns --test mass_events_benchmark --locked -- --ignored "
                "--test-threads=1 mass_ levels::tests::the_level_path")
        self.assertEqual(step_filters(line), ["mass_", "levels::tests::the_level_path"])

    def test_reads_a_scripts_variables_into_its_later_lines(self):
        text = ('echo "$crash"\ncrash=a_3000_case\n# test=commented::out\nrun "mass::$crash" \\\n  --exact\n'
                "echo ${crash} $unset\n")
        # A variable reads as its value only after the line that sets it.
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
    """The module tree the repository's guards walk, on files of its own."""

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
        # From a test binary's file.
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
    """The repository's own table, against the workspace and the tracked files."""

    @classmethod
    def setUpClass(cls):
        cls.workspace = ci_areas.Workspace.read()
        cls.table = ci_areas.Table.load(ci_areas.TABLE.read_text(), cls.workspace)
        root = ci_areas.ROOT
        cls.tracked = subprocess.run(["git", "ls-files"], cwd=root, check=True, capture_output=True,
                                     text=True).stdout.splitlines()
        cls.tree = Tree(cls.tracked, lambda path: (root / path).read_text())

    def test_every_rule_pattern_is_the_first_to_name_a_tracked_file(self):
        # A pattern an earlier rule shadows names none. These are the fallbacks for files a crate or a scenario may
        # add, which no tracked file reaches today: a crate's benchmarks and nested READMEs, the test-only modules that
        # earlier rules name in each crate today, and a scenario script no rule names.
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
        """The tracked Rust files `member` compiles: its own, and those of a module it takes from another member's
        directory by `#[path]`, with every file beside it."""
        directory = self.workspace.dirs[member]
        files = {path for path in self.tracked if path.startswith(directory + "/") and path.endswith(".rs")}
        for path in sorted(files):
            for target in PATH_ATTRIBUTE.findall((ci_areas.ROOT / path).read_text()):
                module = os.path.dirname(os.path.normpath(os.path.join(os.path.dirname(path), target)))
                if not module.startswith(directory + "/"):
                    files |= {file for file in self.tracked if file.startswith(module + "/") and file.endswith(".rs")}
        return files

    def test_every_file_a_member_reads_from_outside_its_directory_runs_its_lane(self):
        # What `include_str!`, `include_bytes!` and `#[path]` name, what is joined to `CARGO_MANIFEST_DIR`, and every
        # string that names a tracked file or directory outside the member, as a test that reads from the root names
        # it, in each file the member compiles: each leads into the code of a member it depends on, or to files its
        # inputs name.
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
                # Tests run in their crate's directory, so a relative path leads from there.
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
        # A file that names the feature, and code that reads the turn length the feature shortens, which the
        # short-turns tests and scenario run; a test elsewhere that reads it runs only in the default build.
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
        """(source, areas, name, file, filter, ignored, exact, start) for every test a scenario script or a CI step
        names, one for each file it resolves to or one with None: a script's areas are its rule's, a CI step's the area
        of the job it is in. `filter` says `cargo test` takes the name: in a script that runs `cargo test`, any module
        path; on a CI step's line, a bare name too. `ignored` says the source runs ignored tests, and `exact` that the
        name must be a whole test's: on a `cargo test` line with `--exact`, or elsewhere in a script whose `cargo test`
        lines take a variable with it. A module path on a `cargo test` line that names an integration test binary
        resolves in that binary, and `start` is how many of its segments name the file; None for a name in a crate's
        library."""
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
                # A job on a lane follows the crate graph, which runs it for every file of its crate.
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
        """The root file of the integration test binary a `cargo test` command on `line` names with `--test`, or
        None."""
        for command in commands_of(line):
            crate, binaries = PACKAGE.search(command), flag_values(command, "--test")
            if "cargo test" in command and crate and binaries and crate[1] in self.workspace.dirs:
                tests = f"{self.workspace.dirs[crate[1]]}/tests"
                return next((root for root in (f"{tests}/{binaries[0]}.rs", f"{tests}/{binaries[0]}/main.rs")
                             if root in self.tree.tracked), None)
        return None

    def resolve_test(self, name, binary):
        """(file, start) for each file a test name resolves to: a module path on a line naming a test binary in that
        binary's modules, where it must define a function its last part names or begins, and any other in a crate's
        library, with no start."""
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
        """Whether `name` is the whole path of a test `file` defines: the modules of the path below the file are its
        inline modules, around a function with a test attribute named as the path ends. `start` is how many segments
        name the file in a test binary."""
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
        # An ignored test runs only in the job that names it, so a change to a test-only helper it reaches, through
        # `crate::` and `super::` paths and the modules beside it, or to a file it reads from outside the crates or
        # from a crate's test directories, runs that job too. A helper that is code is the module families' to place,
        # and a reference log never changes once committed, as `reference-logs-frozen` holds.
        for source, areas, name, start in self.ignored_tests():
            for helper in self.tree.reach_test_only(start):
                self.assert_runs(helper, areas, source=source, name=name)
                for read in self.reads(helper):
                    member = self.workspace.member_of(read)
                    inside = read[len(self.workspace.dirs[member]) + 1:] if member else ""
                    if member is None or (inside.startswith(ci_areas.TEST_DIRS) and not REFERENCE_LOG.search(read)):
                        self.assert_runs(read, areas, source=source, name=name, helper=helper)

    def test_every_module_an_ignored_named_test_calls_from_its_file_runs_its_job(self):
        # The family code an ignored test drives directly, through `crate::` and `super::` paths in its own file; code
        # it reaches only through other code is left to the full runs, as the families say.
        for source, areas, name, start in self.ignored_tests():
            for called in self.tree.called(start):
                if not self.tree.is_test_only(called):
                    self.assert_runs(called, areas, source=source, name=name, start=start)

    def ignored_tests(self):
        """(source, areas, name, file) for each file holding an ignored test that a job names: the file that defines
        the named test, or for a module the job names, each file in the module with an ignored test."""
        found = []
        for source, areas, name, file, _, ignored, _, _ in self.named_tests():
            if file is None or not ignored:
                continue
            last = name.split("::")[-1]
            text = (ci_areas.ROOT / file).read_text()
            if re.search(rf"#\[ignore[^\]]*\]\s*(?:#\[[^\]]*\]\s*)*(?:async\s+)?fn {last}\w*", text):
                found.append((source, areas, name, file))
            # A filter naming a module also takes every test below it.
            if file.endswith(f"/{last}.rs") or file.endswith(f"/{last}/mod.rs"):
                module = file[:-len("mod.rs")] if file.endswith("/mod.rs") else file[:-len(".rs")] + "/"
                inside = [path for path in self.tracked if path.startswith(module) and path.endswith(".rs")]
                for path in [file, *inside]:
                    if "#[ignore" in (ci_areas.ROOT / path).read_text() and (source, areas, name, path) not in found:
                        found.append((source, areas, name, path))
        return found

    def reads(self, path):
        """Every tracked path `path` names as a file it reads."""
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
        """The tracked file of the module `name` names, or of the deepest module that defines a function its last part
        names or begins, as cargo's filter matches; for a bare name, every file of the node or the engine that defines
        such a function."""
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
        """(script, areas, text) for each scenario script, its text the non-comment lines of it and of every scenario
        script it runs or sources."""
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
        """(pattern, route, handler files) for every `/v1` route the node declares: the module of each handler with
        the modules it declares below it, a handler named bare being the route file's own or a child's it imports."""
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
        """Each route `text` requests, its variables and format arguments standing for a segment, runs `areas` in
        the files of its handlers."""
        for raw in set(REQUEST.findall(text)):
            request = re.sub(r"\$\{[^}]*\}|\$\([^)]*\)|\$\w+|\{[^}]*\}", "X", raw.split("?")[0])
            for pattern, route, files in routes:
                if pattern.match(request) or (request.endswith("/") and route.startswith(request)):
                    for file in sorted(files):
                        self.assert_runs(file, areas, route=route, **context)

    def test_every_route_a_scenario_requests_runs_that_scenario(self):
        # From a scenario script and the scripts it runs or sources, and from an ignored named test's file and the
        # test-only helpers it reaches.
        routes = self.routes()
        self.assertTrue(routes)
        for script, areas, text in self.scenario_scripts():
            self.assert_requests_run(text, areas, routes, source=script)
        for source, areas, name, start in self.ignored_tests():
            for helper in self.tree.reach_test_only(start):
                self.assert_requests_run((ci_areas.ROOT / helper).read_text(), areas, routes, source=source,
                                         helper=helper)

    def test_every_metric_a_scenario_scrapes_runs_that_scenario(self):
        # A script that scrapes `/metrics` reads each `engine_` name it greps from the file that registers it, and the
        # metrics from the file that serves the route.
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
        # A script's `--example` builds, and those of the scripts it runs or sources.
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
        # A CI step or a scenario script that runs what the lanes do not, an integration test binary's ignored tests
        # or its tests under a feature, compiles its file, the modules below it and the shared harness it declares, and
        # reads what those include.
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
        # A command's own crate, one alone, and binary; its `--ignored` and `--features` anywhere on its line, which a
        # quoted pipe may split.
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
