#!/usr/bin/env python3
"""Checks every crate the workspace would publish, as CI's *Publishable crates* job (0115 §7).

A publishable crate is a workspace crate whose manifest does not say `publish = false`
(22 §3.6). For all of them together it runs `cargo publish --workspace --dry-run`, which packages
each one, in dependency order, and builds it from its package, so a path-only dependency, a file
outside the crate's directory (a registry file that is not a symlink, 0115 §2) or a package that
does not build fails here rather than at James's publication. The dry run lets workspace crates
satisfy each other's requirements from their paths, so before it each requirement one publishable
crate has on another that crates.io already has must be met by a published version: a requirement
raised past what is published (`^0.1.1` when crates.io has 0.1.0) passes the dry run and fails the
real publication. Then each crate that requires another publishable crate is packaged and
checked against the oldest published version each such requirement allows, with every feature
on: a crate that uses what a sibling added after that version passes the dry run, which builds
it against the sibling's path, and would be published promising a version it does not build
with (0115 A9). Then, for each crate crates.io already has, it runs `cargo semver-checks` against the latest published version, so a breaking
change needs the version raised as 22 §3.5 says; a crate with no published version is listed and
skipped, since there is nothing to break yet.

Needs `cargo` and, once any crate is published, `cargo-semver-checks`. Reads crates.io's sparse
index (https://index.crates.io/) to learn what is published. Standard library only.

    tools/publish_check.py                 # both checks
    tools/publish_check.py --list          # print the publishable crates and what crates.io has
    tools/publish_check.py --no-semver     # everything but cargo semver-checks
    tools/publish_check.py --oldest CRATE  # only the build against the oldest versions, for one crate
"""

import argparse
import json
import os
import shutil
import subprocess
import sys
import tarfile
import urllib.error
import urllib.request

INDEX = "https://index.crates.io"


def metadata():
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--no-deps"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return json.loads(out)


def publishable_packages(meta):
    """The workspace packages whose manifests allow publishing."""
    members = set(meta["workspace_members"])
    # `publish = false` is `[]` in cargo's metadata; no `publish` key is `null`.
    return [p for p in meta["packages"] if p["id"] in members and p.get("publish") != []]


def publishable():
    """The workspace crates whose manifests allow publishing, by name."""
    return sorted(p["name"] for p in publishable_packages(metadata()))


def parse_version(v):
    return tuple(int(x) for x in v.split("-")[0].split("+")[0].split("."))


def caret_matches(req, version):
    """Whether `version` meets a caret requirement (`^0.1.1`, or `0.1.1`, which is the same),
    by Cargo's rule: at least the requirement, and the same leftmost non-zero part."""
    req = req.strip().lstrip("^")
    r = parse_version(req)
    r = r + (0,) * (3 - len(r))
    v = parse_version(version)
    if v < r:
        return False
    for i, part in enumerate(r):
        if part != 0 or i == len(r) - 1:
            return v[: i + 1] == r[: i + 1]
    return True


def unmet_requirements(meta, versions):
    """Requirements of publishable crates on publishable crates crates.io has, that no
    published version meets: `(crate, dependency, requirement, published)`."""
    out = []
    names = {p["name"] for p in publishable_packages(meta)}
    for p in publishable_packages(meta):
        for d in p["dependencies"]:
            name, req = d["name"], d.get("req", "*")
            if d.get("kind") == "dev" or name not in names or not versions.get(name):
                continue
            if not req.lstrip("^").strip() or req.strip() == "*":
                continue
            if any(c in req for c in "<>=~,*"):
                continue  # Only caret requirements are written in this workspace.
            if not any(caret_matches(req, v) for v in versions[name]):
                out.append((p["name"], name, req, versions[name]))
    return out


def index_path(name):
    """The crate's file in the sparse index (the Cargo book's *Index format*)."""
    n = name.lower()
    if len(n) <= 2:
        return f"{len(n)}/{n}"
    if len(n) == 3:
        return f"3/{n[0]}/{n}"
    return f"{n[:2]}/{n[2:4]}/{n}"


def published_versions(name):
    """The versions crates.io has of a crate, not yanked; empty when it has none."""
    try:
        with urllib.request.urlopen(f"{INDEX}/{index_path(name)}", timeout=30) as r:
            lines = r.read().decode().splitlines()
    except urllib.error.HTTPError as e:
        # Cargo's index protocol: these three mean the crate is not there. Anything else (a
        # proxy's 403, say) is not an answer, and reading it as "not published" would skip
        # every check that compares with what is published.
        if e.code in (404, 410, 451):
            return []
        sys.exit(f"publish_check: {INDEX}/{index_path(name)} answered {e.code}; "
                 "what crates.io has published cannot be read")
    return [
        v["vers"]
        for v in (json.loads(line) for line in lines if line.strip())
        if not v.get("yanked")
    ]


def run(cmd, cwd=None, env=None):
    print("$", " ".join(cmd), flush=True)
    return subprocess.run(cmd, cwd=cwd, env=env).returncode


def oldest_allowed(meta, versions):
    """For each publishable crate, the oldest published version each of its requirements on a
    publishable crate allows: `{crate: {dependency: version}}`. A crate with no such
    requirement, or with one no published version meets (which `unmet_requirements` reports),
    is left out."""
    out = {}
    names = {p["name"] for p in publishable_packages(meta)}
    for p in publishable_packages(meta):
        pins = {}
        for d in p["dependencies"]:
            name, req = d["name"], d.get("req", "*")
            if d.get("kind") == "dev" or name not in names or not versions.get(name):
                continue
            if any(c in req for c in "<>=~,*") or not req.lstrip("^").strip():
                continue
            ok = sorted((parse_version(v), v) for v in versions[name] if caret_matches(req, v))
            if not ok:
                pins = None
                break
            pins[name] = ok[0][1]
        if pins:
            out[p["name"]] = pins
    return out


def check_against_oldest(meta, crate, pins):
    """Packages `crate` and checks the package, outside the workspace, with each sibling in
    `pins` at that version from crates.io. Returns whether it builds."""
    package = next(p for p in meta["packages"] if p["name"] == crate)
    target = meta["target_directory"]
    if run(["cargo", "package", "--package", crate, "--no-verify", "--allow-dirty", "--locked"]) != 0:
        return False
    stem = f"{crate}-{package['version']}"
    work = os.path.join(target, "oldest")
    shutil.rmtree(os.path.join(work, stem), ignore_errors=True)
    os.makedirs(work, exist_ok=True)
    with tarfile.open(os.path.join(target, "package", f"{stem}.crate")) as tar:
        tar.extractall(work, filter="data")
    src = os.path.join(work, stem)
    # The package's own lockfile names the newest versions; this build wants the oldest.
    lock = os.path.join(src, "Cargo.lock")
    if os.path.exists(lock):
        os.remove(lock)
    # The package sits under the workspace's target directory: an empty [workspace] makes it
    # its own root, as it is when built from crates.io.
    with open(os.path.join(src, "Cargo.toml"), "a", encoding="utf-8") as fh:
        fh.write("\n[workspace]\n")
    # One target directory for all of them, apart from the workspace's.
    env = dict(os.environ, CARGO_TARGET_DIR=os.path.join(work, "target"))
    if run(["cargo", "generate-lockfile"], cwd=src, env=env) != 0:
        return False
    for dep, version in sorted(pins.items()):
        if run(["cargo", "update", "--package", dep, "--precise", version], cwd=src, env=env) != 0:
            return False
    return run(["cargo", "check", "--all-features", "--locked"], cwd=src, env=env) == 0


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--list", action="store_true", help="list the crates and stop")
    ap.add_argument("--no-semver", action="store_true", help="skip cargo semver-checks")
    ap.add_argument("--oldest", metavar="CRATE", help="only build CRATE against the oldest versions")
    args = ap.parse_args()

    crates = publishable()
    if not crates:
        print("no publishable crates")
        return 0
    versions = {c: published_versions(c) for c in crates}
    for c in crates:
        have = ", ".join(versions[c]) if versions[c] else "not published"
        print(f"{c}: {have}")
    if args.list:
        return 0

    failed = []
    meta = metadata()
    oldest = oldest_allowed(meta, versions)
    if args.oldest:
        if args.oldest not in oldest:
            print(f"{args.oldest}: no requirement on a published sibling to check")
            return 0
        return 0 if check_against_oldest(meta, args.oldest, oldest[args.oldest]) else 1
    for crate, dep, req, have in unmet_requirements(meta, versions):
        print(
            f"{crate} requires {dep} {req}, which crates.io does not have "
            f"(it has {', '.join(have)}): lower the requirement in the workspace's "
            "[workspace.dependencies] to a published version, or, where the crate needs "
            f"what that version adds or it is a breaking one, this waits on James publishing {dep}",
            file=sys.stderr,
        )
        failed.append(f"{crate} → {dep} {req}")
    if run(["cargo", "publish", "--workspace", "--dry-run", "--locked"]) != 0:
        failed.append("cargo publish --dry-run")
    for crate, pins in sorted(oldest.items()):
        with_ = ", ".join(f"{d} {v}" for d, v in sorted(pins.items()))
        print(f"{crate}: checking against the oldest versions it allows ({with_})", flush=True)
        if not check_against_oldest(meta, crate, pins):
            print(
                f"{crate} does not build with {with_}: it uses what a later version added, so "
                "raise that requirement in the workspace's [workspace.dependencies] to the "
                "version that added it (which must be published first)",
                file=sys.stderr,
            )
            failed.append(f"{crate} with the oldest versions it allows")

    if not args.no_semver:
        for c in crates:
            if not versions[c]:
                print(f"{c}: no published version, semver-checks skipped")
                continue
            if run(["cargo", "semver-checks", "--package", c]) != 0:
                failed.append(f"semver-checks {c}")

    if failed:
        print("FAILED: " + "; ".join(failed), file=sys.stderr)
        return 1
    print("ok: " + ", ".join(crates))
    return 0


if __name__ == "__main__":
    sys.exit(main())
