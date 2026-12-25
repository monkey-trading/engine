#!/usr/bin/env python3
"""Unit tests of `scripts/ci-areas.py`, which `ci.yaml`'s `changes` job runs before it classifies a change.

    python3 -I scripts/ci-areas-test.py

The tests build small workspaces and tables of their own, then check the repository's table against the workspace
`cargo metadata` reads and the files git tracks. Needs Python 3.11 or later, cargo and git.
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
#   app      base, verify (dev), wire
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
            {"name": "verify", "kind": "dev", "path": "/w/crates/verify"},
            {"name": "wire", "kind": None, "path": "/w/crates/wire"},
            {"name": "outside", "kind": None, "path": "/elsewhere/outside"},
        ]},
        {"id": "registry-id", "name": "serde", "manifest_path": "/r/serde/Cargo.toml", "dependencies": []},
    ],
}

TABLE = textwrap.dedent("""
    areas = ["prose", "sources", "deny", "replay", "chain", "image", "browser_check", "feeds", "ui"]
    member-area = "sources"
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


def workspace():
    return ci_areas.Workspace.from_metadata(METADATA)


def table(text=TABLE):
    return ci_areas.Table.load(text, workspace())


def run(*paths, base_lock=None, head_lock=None, text=TABLE):
    """The outputs the `changes` job would print for a change to `paths`."""
    loaded = table(text)
    selection = ci_areas.select(list(paths), loaded, workspace(), base_lock, head_lock)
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

    def test_a_rule_narrows_a_change_to_one_part_of_a_member(self):
        self.assertEqual(true(run("crates/app/src/feeds/venue.rs")),
                         {"sources", "app_lane", "clippy", "test_rest", "feeds"})

    def test_a_change_to_a_members_code_runs_the_lanes_above_it(self):
        result = run("crates/wire/src/lib.rs")
        self.assertEqual(result["clippy_packages"], "app browser verify wire")
        self.assertEqual(result["test_rest_packages"], "app browser verify wire")
        self.assertFalse(result["base_lane"])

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
        head = head.replace('dependencies = ["rsa", "wire"]', 'dependencies = ["rsa", "wire"]')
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


class RepositoryTest(unittest.TestCase):
    """The repository's own table, against the workspace and the tracked files."""

    @classmethod
    def setUpClass(cls):
        cls.workspace = ci_areas.Workspace.read()
        cls.table = ci_areas.Table.load(ci_areas.TABLE.read_text(), cls.workspace)
        root = ci_areas.ROOT
        cls.tracked = subprocess.run(["git", "ls-files"], cwd=root, check=True, capture_output=True,
                                     text=True).stdout.splitlines()

    def test_every_rule_pattern_names_a_tracked_file(self):
        # Patterns for files a member may add, which none has yet.
        expected_absent = {"crates/*/benches/*", "crates/*/*/README.md"}
        for rule in self.table.rules:
            for pattern in rule.paths:
                if pattern in expected_absent:
                    continue
                with self.subTest(pattern=pattern):
                    self.assertTrue(any(ci_areas.fnmatch.fnmatchcase(path, pattern) for path in self.tracked))

    def test_every_member_input_names_a_tracked_file(self):
        for name, member in self.table.members.items():
            for pattern in member.get("build-inputs", []) + member.get("test-inputs", []):
                with self.subTest(member=name, pattern=pattern):
                    self.assertTrue(any(ci_areas.fnmatch.fnmatchcase(path, pattern) for path in self.tracked))

    def test_every_file_a_member_includes_from_outside_its_directory_runs_its_lane(self):
        # `include_str!`, `include_bytes!`, `#[path]` and paths joined to `CARGO_MANIFEST_DIR`, wherever they lead:
        # into the code of a member it depends on, or else to a file its inputs name.
        include = re.compile(r'(?:include_str|include_bytes)!\(\s*"([^"]+)"\s*\)|#\[path\s*=\s*"([^"]+)"\]')
        manifest = re.compile(r'CARGO_MANIFEST_DIR"\)\s*(?:,\s*"|\)\s*\.join\(\s*")(/?[^"{}]+)"')
        # Forge's build output, which the Anvil scenarios build, and the root, below which a test names each file.
        unchecked = {"contracts/out", "."}
        for path in self.tracked:
            member = self.workspace.member_of(path)
            if member is None or not path.endswith(".rs"):
                continue
            text = (ci_areas.ROOT / path).read_text()
            targets = [os.path.join(os.path.dirname(path), first or second) for first, second in include.findall(text)]
            directory = self.workspace.dirs[member]
            targets += [os.path.join(directory, found.lstrip("/")) for found in manifest.findall(text)]
            spec = self.table.members.get(member, {})
            inputs = spec.get("test-inputs", []) + spec.get("build-inputs", [])
            for target in map(os.path.normpath, targets):
                owner = self.workspace.member_of(target)
                if owner == member or target in unchecked:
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

    def test_the_classifier_and_the_workflow_run_every_job(self):
        for path in [".github/workflows/ci.yaml", ".github/ci-areas.toml", "scripts/ci-areas.py",
                     "scripts/ci-areas-test.py"]:
            with self.subTest(path=path):
                self.assertTrue(ci_areas.select([path], self.table, self.workspace).every_job)

    def test_every_area_runs_for_some_change(self):
        reached = set()
        for areas in [rule.areas for rule in self.table.rules] + [[f"@member"]]:
            for member in self.workspace.dirs:
                reached |= self.table.expand(areas, member) or set()
        reached.add(self.table.member_area)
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

    def test_an_engine_core_change_runs_the_node_and_the_scenarios_on_deterministic_time_alone(self):
        result = ci_areas.outputs(ci_areas.select(["crates/core/src/spread_tier.rs"], self.table, self.workspace),
                                  self.table, self.workspace)
        self.assertTrue(result["engine_core"] and result["engine_node"])
        self.assertEqual(result["clippy_packages"], "engine-core engine-node")
        scenarios = {name for name in self.table.expand(["@scenarios", "image"], None) if result[name]}
        self.assertEqual(scenarios, {"scenario_tests", "recovery_scale"})


if __name__ == "__main__":
    unittest.main()
