#!/usr/bin/env python3
"""Check every component of a public release, using the current aw inspector."""

import json
import re
import subprocess
import sys


def git(*args):
    return subprocess.run(["git", *args], check=True, text=True, stdout=subprocess.PIPE).stdout


def release_inventory(tag):
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag):
        raise ValueError(f"not a stable release tag: {tag!r}")
    git("fetch", "--quiet", "--depth=1", "origin", f"refs/tags/{tag}")
    source = git("rev-parse", "FETCH_HEAD^{commit}").strip()
    tree = git("rev-parse", f"{source}^{{tree}}").strip()
    table = git("show", f"{source}:crates/aw-data/src/published.rs")
    version = re.findall(r'^pub\(crate\) const VERSION: &str = "([^"]+)";$', table, re.M)
    if version != [tag[1:]]:
        raise ValueError("release tag and published table version differ")
    names = git("ls-tree", "--name-only", f"{source}:guest/components").splitlines()
    if not names or any(not re.fullmatch(r"aw-[a-z0-9]+(?:-[a-z0-9]+)*", name) for name in names):
        raise ValueError("empty or invalid release component inventory")
    rows = re.findall(r'^    \("([a-z0-9-]+)", (Some\("[0-9a-f]{64}"\)|None),', table, re.M)
    pins = {name: pin[6:-2] for name, pin in rows if pin != "None"}
    if len(rows) != len(pins) or sorted(pins) != sorted(name[3:] for name in names):
        raise ValueError("release inventory and pinned component digests differ")
    print(f"Release {tag}, source {source}, tree {tree}, {len(pins)} components", flush=True)
    return version[0], pins


def check_components(aw, version, pins):
    series = ".".join(version.split(".")[:2])
    for name, expected in sorted(pins.items()):
        for tag in (version, series):
            reference = f"aw:{name}@{tag}"
            result = subprocess.run(
                [aw, "inspect", reference, "--json"], check=True, text=True, stdout=subprocess.PIPE
            )
            actual = json.loads(result.stdout)["sha256"]
            if actual != expected:
                raise ValueError(f"{reference}: expected sha256 {expected}, got {actual}")
            print(f"{reference} sha256:{actual}", flush=True)


def main():
    if len(sys.argv) != 3:
        raise ValueError("usage: check-published-components.py vX.Y.Z path/to/aw")
    version, pins = release_inventory(sys.argv[1])
    check_components(sys.argv[2], version, pins)


if __name__ == "__main__":
    main()
