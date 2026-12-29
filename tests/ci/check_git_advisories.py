#!/usr/bin/env python3
import os
import re
import sys
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parent
LIST = HERE / "git_advisories.toml"
FRONT = re.compile(r"^```toml\n(.*?)^```", re.S | re.M)
VERSION = re.compile(r"(\d+)(?:\.(\d+))?(?:\.(\d+))?(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?")
COMPARATOR = re.compile(r"(>=|<=|>|<|=|\^)?\s*(\S+)")


class CheckError(Exception):
    pass


def parse_version(text, partial=False):
    m = VERSION.fullmatch(text)
    if not m or (m[3] is None and not partial):
        raise CheckError(f"cannot read the version {text!r}")
    pre = [(0, int(p), "") if p.isdigit() else (1, 0, p) for p in m[4].split(".")] if m[4] else []
    return (int(m[1]), int(m[2] or 0), int(m[3] or 0)), not pre, pre


def caret_end(version):
    (major, minor, patch), _, _ = version
    if major:
        end = (major + 1, 0, 0)
    elif minor:
        end = (0, minor + 1, 0)
    else:
        end = (0, 0, patch + 1)
    return end, True, []


def matches(version, requirement):
    result = True
    pre_allowed = version[1]
    for part in requirement.split(","):
        m = COMPARATOR.fullmatch(part.strip())
        if not m:
            raise CheckError(f"cannot read the requirement {requirement!r}")
        op = m[1] or "^"
        bound = parse_version(m[2], partial=op in (">=", "<"))
        pre_allowed |= not bound[1] and bound[0] == version[0]
        result &= {
            ">=": version >= bound,
            "<=": version <= bound,
            ">": version > bound,
            "<": version < bound,
            "=": version == bound,
            "^": bound <= version < caret_end(bound),
        }[op]
    return result and pre_allowed


def databases():
    home = Path(os.environ.get("CARGO_HOME") or Path.home() / ".cargo")
    found = sorted(p.parent for p in home.glob("advisory-dbs/*/crates") if any(p.glob("*/*.md")))
    if not found:
        raise CheckError(f"no advisory database in {home / 'advisory-dbs'}; "
                         "run 'cargo deny check advisories' once to download it")
    return found


def advisories(database, name):
    for path in sorted((database / "crates" / name).glob("*.md")):
        m = FRONT.search(path.read_text(encoding="utf-8"))
        if not m:
            raise CheckError(f"cannot read the advisory {path}")
        data = tomllib.loads(m[1])
        if "withdrawn" not in data["advisory"]:
            yield data


def is_affected(version, data):
    versions = data["versions"]
    safe = versions.get("patched", []) + versions.get("unaffected", [])
    return not any(matches(version, requirement) for requirement in safe)


def git_packages(lock):
    packages = tomllib.loads(Path(lock).read_text(encoding="utf-8")).get("package", [])
    found = [(f"{p['name']} {p['version']}", p["source"].rpartition("#")[2])
             for p in packages if p.get("source", "").startswith("git+")]
    if not found:
        raise CheckError(f"no git packages in {lock}; the check itself is broken")
    return found


def check(lock):
    packages = git_packages(lock)
    listed = tomllib.loads(LIST.read_text(encoding="utf-8"))
    originals = {f["package"]: f["original"] for f in listed["fork"]}
    reasons = {e["id"]: e["reason"] for e in listed["exception"]}
    found = databases()

    bad = 0
    for fork in listed["fork"]:
        commits = {commit for package, commit in packages if package == fork["package"]}
        if commits != {fork["commit"]}:
            bad += 1
            print(f"FAIL {fork['package']} is a fork at {fork['commit']} in {LIST.name}, but {lock} has it at "
                  f"{' and '.join(sorted(commits)) or 'no commit'}; look up its original again and correct the entry")

    known = 0
    used = set()
    for package, _ in packages:
        original = originals.get(package, package)
        name, version = original.split(" ")
        version = parse_version(version)
        affecting = {}
        known += any((db / "crates" / name).is_dir() for db in found)
        for db in found:
            for data in advisories(db, name):
                if is_affected(version, data):
                    affecting[data["advisory"]["id"]] = data["advisory"].get("informational", "vulnerability")
        for id, kind in sorted(affecting.items()):
            where = package if original == package else f"{package} (based on {original})"
            if id in reasons:
                used.add(id)
                print(f"allowed {id} ({kind}) in {where}: {reasons[id]}")
            else:
                bad += 1
                print(f"FAIL {id} ({kind}) in {where}: https://rustsec.org/advisories/{id}.html")

    for id in sorted(reasons.keys() - used):
        print(f"note: the exception for {id} matches nothing any more")
    print(f"{len(packages)} git packages checked, {known} known to the database, {bad} problems")
    return 1 if bad else 0


def main():
    try:
        return check(sys.argv[1] if len(sys.argv) > 1 else HERE.parent.parent / "Cargo.lock")
    except CheckError as e:
        print(f"FAIL {e}")
        return 2


if __name__ == "__main__":
    sys.exit(main())
