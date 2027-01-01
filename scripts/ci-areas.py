#!/usr/bin/env python3
"""Sorts a change's files into the areas `ci.yaml`'s jobs run on, by `.github/ci-areas.toml` and the crate graph.

    python3 -I scripts/ci-areas.py classify <files> [<base lock> <head lock>] [--comment-only <proven>]
    python3 -I scripts/ci-areas.py all
    python3 -I scripts/ci-areas.py lanes

`classify` reads the changed paths from the file <files>, one path on each line. It prints `<area>=true` or
`<area>=false` for every output of the `changes` job. Those outputs include four package and feature lists:

- `clippy_packages` and `test_rest_packages` list the members that those two jobs build.
- `clippy_features` and `test_rest_features` list the features that other members' dependencies turn on in those
  members.

A member is built without the members that depend on it. It keeps the features that a build of the whole workspace
gives it, so a target that requires one of them, such as an example, is still built and linted.

When `Cargo.lock` is among the paths, the two lockfiles are its text before and after the change. An empty base counts
every package as changed. When no lockfiles are given, such a change runs every job. `all` prints the same outputs for
a run of every job. `lanes` prints, as JSON, the paths that run each member's lane.

`--comment-only` names a file that lists, one path per line, the changed paths that `scripts/check-comment-only.py`
proved to change only comments. Each such path runs the short set of areas that the table's `[comment-only]` section
gives its kind of file, in place of its usual areas. A Rust file in a member also has its member linted, because
clippy checks the lists inside doc comments. Such a path runs none of the member's tests or scenarios.

Three kinds of path are not cut down to the short set:

- A path that a member's `build-inputs` or `test-inputs` lists adds that member's lane to the short set, because a test
  may read the file as text and assert on its comments.
- A path outside every member that no rule matches keeps every job. Such paths include a workflow, the table and the
  classifier. A path whose rule sets `@all` also keeps every job.
- A Rust file outside every member keeps its usual areas.

The workspace's members, and the dependencies between them, come from `cargo metadata`. The script counts every kind
of dependency and every target, so a new dependency between members widens a lane with no edit to the table.

A lockfile change runs the lane of each member that reaches a package whose entry changed. The search for the package
does not pass through another member. The change also runs the lanes of the members above those members. A lockfile
that changed and reaches no member is linted whole, because `--locked` rejects it in every job.

The script exits 2 on a table that it cannot use. That fails the `changes` job, and so it fails the run.
"""

import fnmatch
import json
import subprocess
import sys
import tomllib
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TABLE = ROOT / ".github" / "ci-areas.toml"
LOCKFILE = "Cargo.lock"
# The directories of a member that no other member compiles.
TEST_DIRS = ("tests/", "examples/", "benches/")
RULE_KEYS = {"paths", "areas", "source", "all-lanes"}
MEMBER_KEYS = {"scenarios", "build-inputs", "test-inputs"}
TABLE_KEYS = {
    "areas", "member-area", "markdown-area", "default-scenarios", "derived", "lane-areas", "test-rest", "groups",
    "members", "rules", "comment-only",
}


class Unusable(Exception):
    """Raised for a table that names something that does not exist or has a key that the script does not read.

    It is also raised for a lockfile whose dependencies do not resolve.
    """


@dataclass
class Workspace:
    """The workspace's members.

    `dirs` maps each member to its directory, relative to the root. `deps` maps each member to the members that it
    depends on. `features` maps each member to the features that other members' dependencies turn on in it.
    """

    dirs: dict[str, str]
    deps: dict[str, set[str]]
    features: dict[str, set[str]] = field(default_factory=dict)

    @classmethod
    def from_metadata(cls, metadata):
        root = Path(metadata["workspace_root"])
        members = set(metadata["workspace_members"])
        packages = [package for package in metadata["packages"] if package["id"] in members]
        dirs = {package["name"]: Path(package["manifest_path"]).parent.relative_to(root).as_posix()
                for package in packages}
        by_dir = {path: name for name, path in dirs.items()}
        deps = {name: set() for name in dirs}
        features = {name: set() for name in dirs}
        for package in packages:
            for dependency in package["dependencies"]:
                if "path" not in dependency:
                    continue
                path = Path(dependency["path"])
                target = by_dir.get(path.relative_to(root).as_posix()) if path.is_relative_to(root) else None
                if target is not None and target != package["name"]:
                    deps[package["name"]].add(target)
                    features[target] |= set(dependency.get("features", []))
        return cls(dirs, deps, features)

    @classmethod
    def read(cls):
        metadata = subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--no-deps"],
            cwd=ROOT, check=True, capture_output=True, text=True,
        ).stdout
        return cls.from_metadata(json.loads(metadata))

    def closure(self, member):
        """Returns `member` and every member that it depends on, directly or through other members."""
        seen, stack = set(), [member]
        while stack:
            name = stack.pop()
            if name not in seen:
                seen.add(name)
                stack.extend(self.deps[name])
        return seen

    def member_of(self, path):
        """Returns the member whose directory contains `path`, or `None`."""
        return next((name for name, directory in self.dirs.items() if path.startswith(directory + "/")), None)


@dataclass
class Rule:
    paths: list[str]
    areas: list[str]
    source: bool = True
    all_lanes: bool = False

    def names(self, path):
        return any(fnmatch.fnmatchcase(path, pattern) for pattern in self.paths)


@dataclass
class Table:
    areas: list[str]
    member_area: str
    markdown_area: str
    default_scenarios: list[str]
    derived: dict[str, list[str]]
    lane_areas: dict[str, str]
    test_rest_exclude: set[str]
    groups: dict[str, list[str]]
    members: dict[str, dict]
    rules: list[Rule]
    comment_only: dict[str, list[str]] = field(default_factory=dict)

    @classmethod
    def load(cls, text, workspace):
        raw = tomllib.loads(text)
        unknown = raw.keys() - TABLE_KEYS
        if unknown:
            raise Unusable(f"unknown keys {sorted(unknown)}")
        rules = []
        for index, rule in enumerate(raw.get("rules", [])):
            if rule.keys() - RULE_KEYS or not {"paths", "areas"} <= rule.keys() or not rule["paths"]:
                raise Unusable(f"rule {index} must have paths and areas and no key but {sorted(RULE_KEYS)}")
            rules.append(Rule(rule["paths"], rule["areas"], rule.get("source", True), rule.get("all-lanes", False)))
        table = cls(
            areas=raw["areas"],
            member_area=raw["member-area"],
            markdown_area=raw["markdown-area"],
            default_scenarios=raw["default-scenarios"],
            derived=raw.get("derived", {}),
            lane_areas=raw.get("lane-areas", {}),
            test_rest_exclude=set(raw.get("test-rest", {}).get("exclude", [])),
            groups=raw.get("groups", {}),
            members=raw.get("members", {}),
            rules=rules,
            comment_only=raw.get("comment-only", {}),
        )
        table.check(workspace)
        return table

    def check(self, workspace):
        """Raises `Unusable` when the table names an area, group or member that does not exist.

        It also raises `Unusable` for the other faults that the checks below describe.
        """
        outputs = self.outputs()
        if len(outputs) != len(set(outputs)):
            raise Unusable("an area is named twice among the areas, derived areas and lane areas")
        for area in (self.member_area, self.markdown_area):
            if area not in self.areas:
                raise Unusable(f"unknown area {area}")
        named = set(self.lane_areas.values()) | self.test_rest_exclude | self.members.keys()
        if named - workspace.dirs.keys():
            raise Unusable(f"not workspace members: {sorted(named - workspace.dirs.keys())}")
        for name, member in self.members.items():
            if member.keys() - MEMBER_KEYS:
                raise Unusable(f"member {name} has keys but {sorted(MEMBER_KEYS)}")
        for suffix, areas in self.comment_only.items():
            if not suffix.startswith(".") or "@member" in areas or "@all" in areas:
                raise Unusable(f"comment-only kind {suffix} must be a suffix whose areas name no member or every job")
        lists = [self.default_scenarios, *self.groups.values(), *self.derived.values(),
                 *(rule.areas for rule in self.rules),
                 *(member.get("scenarios", []) for member in self.members.values()),
                 *self.comment_only.values()]
        for areas in lists:
            self.expand(areas, None, allow_member=True)

    def outputs(self):
        """Returns the names of the `changes` job's outputs, in the order in which the script prints them."""
        rust = ["clippy", "clippy_packages", "clippy_features",
                "test_rest", "test_rest_packages", "test_rest_features"]
        return [*self.areas, *self.derived, *self.lane_areas, *rust]

    def expand(self, areas, member, allow_member=False, seen=()):
        """Returns the areas that the list `areas` names, with groups expanded.

        Returns `None` for a run of every job.
        """
        result = set()
        for area in areas:
            if area == "@all":
                return None
            if area == "@member":
                if allow_member:
                    continue
                if member is None:
                    return None
                scenarios = self.scenarios(member)
                if scenarios is None:
                    return None
                result |= scenarios
            elif area.startswith("@"):
                group = area[1:]
                if group not in self.groups or group in seen:
                    raise Unusable(f"unknown or cyclic group {area}")
                expanded = self.expand(self.groups[group], member, allow_member, (*seen, group))
                if expanded is None:
                    return None
                result |= expanded
            elif area in self.areas:
                result.add(area)
            else:
                raise Unusable(f"unknown area {area}")
        return result

    def scenarios(self, member):
        """Returns the areas that a change to `member`'s code runs, in addition to the member's lane."""
        return self.expand(self.members.get(member, {}).get("scenarios", self.default_scenarios), None)

    def rule_for(self, path):
        return next((rule for rule in self.rules if rule.names(path)), None)


@dataclass
class Selection:
    """What a change runs. It is either every job, or a set of areas and the members whose lanes run."""

    every_job: bool = False
    areas: set[str] = field(default_factory=set)
    lanes: set[str] = field(default_factory=set)
    lint_all: bool = False
    # The members that clippy lints although their lanes do not run. They are the members of Rust files that are proven
    # to change only comments.
    lint: set[str] = field(default_factory=set)


def lock_packages(text):
    """Returns a dictionary of the packages in a lockfile, keyed by (name, version, source).

    Each value is a pair of the package and the set of keys of the packages that it depends on.
    """
    packages = tomllib.loads(text).get("package", []) if text.strip() else []
    by_name = {}
    for package in packages:
        by_name.setdefault(package["name"], []).append(package)

    def key(package):
        return package["name"], package["version"], package.get("source")

    def resolve(reference):
        # A dependency is written "name", "name version" or "name version (source)". It includes only as much as it must
        # to identify one package.
        name, _, rest = reference.partition(" ")
        version, _, source = rest.partition(" ")
        found = [package for package in by_name.get(name, [])
                 if (not version or package["version"] == version)
                 and (not source or f"({package.get('source')})" == source)]
        if len(found) != 1:
            raise Unusable(f"the lockfile's dependency {reference!r} names {len(found)} packages")
        return key(found[0])

    return {key(package): (package, {resolve(dep) for dep in package.get("dependencies", [])})
            for package in packages}


def lock_members(base_text, head_text, members):
    """Returns the members that reach a package whose lockfile entry changed.

    A member reaches a package only through packages that are not members.
    """
    base, head = lock_packages(base_text), lock_packages(head_text)
    reached = set()
    for side, other in ((base, head), (head, base)):
        changed = [key for key, (entry, _) in side.items() if key not in other or other[key][0] != entry]
        dependents = {}
        for key, (_, deps) in side.items():
            for dep in deps:
                dependents.setdefault(dep, set()).add(key)
        seen, stack = set(), changed
        while stack:
            key = stack.pop()
            if key in seen:
                continue
            seen.add(key)
            name, _, source = key
            if source is None and name in members:
                reached.add(name)
            else:
                stack.extend(dependents.get(key, ()))
    return reached


def short_areas(path, member, table):
    """Returns the areas that a path proven to change only comments runs. Returns None when the path keeps its usual
    areas. That is the case for a kind of file that the table's `[comment-only]` section does not list, and for a Rust
    file outside every member."""
    suffix = Path(path).suffix
    if suffix not in table.comment_only or (suffix == ".rs" and member is None):
        return None
    return table.expand(table.comment_only[suffix], None)


def select(paths, table, workspace, base_lock=None, head_lock=None, comment_only=frozenset()):
    """Returns the areas and lanes that a change to `paths` runs. Each path in `comment_only` runs its short form."""
    selection = Selection()
    code, own = set(), set()
    for path in paths:
        member = workspace.member_of(path)
        rule = table.rule_for(path)
        if rule is None and member is None:
            return Selection(every_job=True)
        areas = table.expand(rule.areas if rule else ["@member"], member)
        if areas is None:
            return Selection(every_job=True)
        short = short_areas(path, member, table) if path in comment_only else None
        # A member's tests may read an input as text and assert on its comments. A proven input therefore still runs
        # that member's lane.
        for name, spec in table.members.items():
            if any(fnmatch.fnmatchcase(path, pattern) for pattern in spec.get("build-inputs", [])):
                code.add(name)
            if any(fnmatch.fnmatchcase(path, pattern) for pattern in spec.get("test-inputs", [])):
                own.add(name)
        if short is not None:
            selection.areas |= short
            if path.endswith(".rs"):
                selection.lint.add(member)
                selection.areas.add(table.member_area)
            continue
        selection.areas |= areas
        if path.endswith(".md"):
            selection.areas.add(table.markdown_area)
        if rule and rule.all_lanes:
            code |= workspace.dirs.keys()
        if member is not None and (rule is None or rule.source):
            inside = path[len(workspace.dirs[member]) + 1:]
            (own if inside.startswith(TEST_DIRS) else code).add(member)
            selection.areas.add(table.member_area)
        if path == LOCKFILE:
            if base_lock is None or head_lock is None:
                return Selection(every_job=True)
            reached = lock_members(base_lock, head_lock, workspace.dirs.keys())
            for name in reached:
                scenarios = table.scenarios(name)
                if scenarios is None:
                    return Selection(every_job=True)
                code.add(name)
                selection.areas |= scenarios
            selection.lint_all |= not reached and base_lock != head_lock
    above = {name for name in workspace.dirs if workspace.closure(name) & code}
    selection.lanes = own | above
    return selection


def outputs(selection, table, workspace):
    """Returns the `changes` job's outputs for `selection`, in the order in which the script prints them."""
    members = sorted(workspace.dirs)
    if selection.every_job:
        areas, lanes, lint = set(table.areas), set(members), set(members)
    else:
        areas, lanes = selection.areas, selection.lanes
        lint = set(members) if selection.lint_all else lanes | selection.lint
    result = {area: area in areas for area in table.areas}
    for name, listed in table.derived.items():
        result[name] = bool(table.expand(listed, None) & areas)
    for name, member in table.lane_areas.items():
        result[name] = member in lanes
    clippy = [name for name in members if name in lint]
    test_rest = [name for name in members if name in lanes and name not in table.test_rest_exclude]
    result |= {"clippy": bool(clippy), "clippy_packages": " ".join(clippy),
               "clippy_features": features(clippy, workspace),
               "test_rest": bool(test_rest), "test_rest_packages": " ".join(test_rest),
               "test_rest_features": features(test_rest, workspace)}
    return result


def features(packages, workspace):
    """Returns the features that other members' dependencies turn on in `packages`, as `--features` accepts them."""
    return ",".join(f"{name}/{feature}" for name in packages for feature in sorted(workspace.features[name]))


def lanes(table, workspace):
    """Returns, for each member, the paths that run its lane, in a form for a reader.

    The paths are the member's directory, the code of each member that it depends on, and its inputs together with the
    build inputs of those members. The code of a dependency excludes its tests, examples and benchmarks.
    """
    result = {}
    for name in sorted(workspace.dirs):
        reached = workspace.closure(name)
        inputs = set(table.members.get(name, {}).get("test-inputs", []))
        for dep in reached:
            inputs |= set(table.members.get(dep, {}).get("build-inputs", []))
        inputs |= {path for rule in table.rules if rule.all_lanes for path in rule.paths}
        result[name] = {
            "directory": workspace.dirs[name],
            "code": sorted(workspace.dirs[dep] for dep in reached - {name}),
            "inputs": sorted(inputs),
        }
    return result


def print_outputs(result):
    for name, value in result.items():
        print(f"{name}={str(value).lower() if isinstance(value, bool) else value}")


def main(argv):
    try:
        workspace = Workspace.read()
        table = Table.load(TABLE.read_text(), workspace)
        match argv:
            case ["classify", files, *rest] if len(rest) in (0, 2, 4):
                proven = frozenset()
                if rest[-2:-1] == ["--comment-only"]:
                    proven = frozenset(line for line in Path(rest[-1]).read_text().splitlines() if line)
                    rest = rest[:-2]
                if len(rest) not in (0, 2) or "--comment-only" in rest:
                    print(__doc__.split("\n\n")[1], file=sys.stderr)
                    return 2
                paths = [line for line in Path(files).read_text().splitlines() if line]
                base, head = (Path(lock).read_text() for lock in rest) if rest else (None, None)
                selection = select(paths, table, workspace, base, head, proven)
                print_outputs(outputs(selection, table, workspace))
            case ["all"]:
                print_outputs(outputs(Selection(every_job=True), table, workspace))
            case ["lanes"]:
                print(json.dumps(lanes(table, workspace), indent=2))
            case _:
                print(__doc__.split("\n\n")[1], file=sys.stderr)
                return 2
    except (Unusable, tomllib.TOMLDecodeError, subprocess.CalledProcessError, OSError) as error:
        print(f"ci-areas: {error}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
