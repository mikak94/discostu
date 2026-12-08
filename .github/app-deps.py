"""Prints every package the app is built from, as Cargo.lock pins them.

    python3 .github/app-deps.py Cargo.lock

One line per package (name, version, source, checksum), sorted, so two
commits' outputs differ only if the app's dependencies did. Cargo.lock is
shared by the whole workspace; this follows only what `discostu` reaches,
so a change to the broker's dependencies alone leaves it the same. It lists
dependencies for every platform, a little more than a Windows build uses,
which errs towards publishing.
"""

import sys
import tomllib

ROOT = "discostu"

with open(sys.argv[1], "rb") as f:
    packages = tomllib.load(f)["package"]

by_name = {}
for p in packages:
    by_name.setdefault(p["name"], []).append(p)


def resolve(dep):
    # "name", "name version" or "name version (source)"; the version is
    # only given when more than one of that name is locked.
    name, *rest = dep.split(" ")
    candidates = by_name[name]
    if rest:
        candidates = [p for p in candidates if p["version"] == rest[0]]
    if len(candidates) != 1:
        sys.exit(f"can't tell which {dep!r} is meant")
    return candidates[0]


seen = {}
stack = [resolve(ROOT)]
while stack:
    p = stack.pop()
    key = (p["name"], p["version"], p.get("source", ""))
    if key in seen:
        continue
    seen[key] = p.get("checksum", "")
    stack.extend(resolve(d) for d in p.get("dependencies", []))

for (name, version, source), checksum in sorted(seen.items()):
    print(name, version, source, checksum)
