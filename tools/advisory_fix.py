#!/usr/bin/env python3
"""Proposes fixes for the RustSec advisories cargo-deny reports (22 §3.4; 0033 A39).

    tools/advisory_fix.py                  report what it finds and what it would propose; changes nothing
    tools/advisory_fix.py --publish        also push one branch and pull request per fixable crate,
                                           and keep one issue listing the rest (needs git and gh)

Run by .github/workflows/advisories.yml daily, and by hand the same. For each Cargo workspace
(the root, and the fuzz targets' own in fuzz/), it runs `cargo deny check` with the repository's
deny.toml and collects the errors from the advisories check: vulnerabilities, unsound and
unmaintained crates, yanked versions. A crate's errors have a simple fix when a lockfile-only
update clears them:

  1. `cargo update -p NAME@VERSION` for each affected version, which takes the newest release the
     manifests already allow (a SemVer-compatible one);
  2. failing that, the same for each package in Cargo.lock that depends on the affected version,
     in case a newer release of the dependent requires a fixed one.

The fix is accepted only if, afterwards, no error names the crate and `cargo deny check` reports
no error it did not report before (a new licence, a banned crate, another advisory). Anything
else, a fix that needs a manifest change, a major release or no release at all, is listed for a
person. Each fix is computed alone against the default branch, so each pull request changes
Cargo.lock for one crate and nothing else; once one merges, the others conflict on Cargo.lock
and the next run recomputes them from the new default branch.

--publish, for each fixable crate: commits the lockfile on `advisories/<workspace>-<crate>` from
origin/<base>, pushes it with --force-with-lease if it differs from what the branch holds, and
opens or updates its pull request. A pull request on an `advisories/` branch whose crate no
longer needs a fix is closed and its branch deleted. The crates without a simple fix are kept in
one issue, opened when there is one, edited as the list changes, closed when it empties.
--dispatch-ci also starts ci.yml on each pushed branch, for runs whose token cannot start
workflows by pushing (the default GITHUB_TOKEN). Needs cargo-deny, and Python 3.11 for tomllib.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile
import tomllib
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BRANCH_PREFIX = "advisories/"
ISSUE_TITLE = "Rust advisories without a simple fix"
# The workspaces checked: name (used in branch names) and directory. The fuzz workspace is not
# part of the product's graph and has no licence policy of its own, so only its advisories count.
WORKSPACES = [("cargo", ".", "advisories bans licenses sources"), ("fuzz", "fuzz", "advisories")]
ADVISORY_CODES = {"vulnerability", "unmaintained", "unsound", "notice", "yanked"}


def log(msg: str) -> None:
    print(msg, file=sys.stderr, flush=True)


def run(cmd: list[str], *, cwd: Path = ROOT, check: bool = True, capture: bool = True) -> subprocess.CompletedProcess:
    proc = subprocess.run(cmd, cwd=cwd, text=True, capture_output=capture)
    if check and proc.returncode != 0:
        raise SystemExit(f"advisory_fix: {' '.join(cmd)} failed ({proc.returncode}):\n{proc.stderr}")
    return proc


# --- cargo-deny ---------------------------------------------------------------------------


@dataclass(frozen=True)
class Finding:
    code: str  # cargo-deny's diagnostic code: vulnerability, yanked, rejected, banned, ...
    ident: str  # the advisory ID, or the diagnostic's message for other checks
    crate: str  # name of the crate it is about, "" if none
    version: str
    title: str = field(default="", compare=False)
    url: str = field(default="", compare=False)


def deny(ws_dir: str, checks: str) -> set[Finding]:
    """The errors `cargo deny check` reports for one workspace."""
    cmd = ["cargo", "deny", "--manifest-path", str(ROOT / ws_dir / "Cargo.toml"), "--config", str(ROOT / "deny.toml"),
           "--format", "json", "--color", "never", "check", *checks.split()]
    proc = run(cmd, check=False)
    findings: set[Finding] = set()
    parsed = 0
    for line in proc.stderr.splitlines():
        try:
            obj = json.loads(line)
        except ValueError:
            continue
        parsed += 1
        if obj.get("type") != "diagnostic":
            continue
        f = obj.get("fields", {})
        if f.get("severity") != "error":
            continue
        code = f.get("code") or ""
        adv = f.get("advisory") or {}
        crate = version = ""
        for g in f.get("graphs") or []:
            k = g.get("Krate") or {}
            if k.get("name"):
                crate, version = k["name"], k.get("version", "")
                break
        if adv:
            crate = crate or adv.get("package", "")
            ident = adv.get("id", "")
            url = adv.get("url") or f"https://rustsec.org/advisories/{ident}.html"
            findings.add(Finding(code, ident, crate, version, adv.get("title", ""), url))
        elif code == "yanked":
            findings.add(Finding(code, "yanked", crate, version, "Version yanked from crates.io",
                                 f"https://crates.io/crates/{crate}/versions"))
        else:
            findings.add(Finding(code, f.get("message", ""), crate, version))
    if proc.returncode != 0 and not findings:
        raise SystemExit(f"advisory_fix: cargo deny failed without a diagnostic ({parsed} JSON lines):\n{proc.stderr[-4000:]}")
    return findings


# --- Cargo.lock ---------------------------------------------------------------------------


def lock_packages(text: str) -> list[dict]:
    return tomllib.loads(text).get("package", [])


def lock_versions(text: str) -> dict[str, set[str]]:
    out: dict[str, set[str]] = {}
    for p in lock_packages(text):
        out.setdefault(p["name"], set()).add(p["version"])
    return out


def dependents(text: str, name: str, version: str) -> list[str]:
    """Package specs (NAME@VERSION) in the lockfile that depend on name@version."""
    pkgs = lock_packages(text)
    unique = sum(1 for p in pkgs if p["name"] == name) == 1
    out = []
    for p in pkgs:
        for d in p.get("dependencies", []):
            parts = d.split()
            if parts[0] == name and (len(parts) > 1 and parts[1] == version or len(parts) == 1 and unique):
                out.append(f"{p['name']}@{p['version']}")
    return out


def lock_changes(before: str, after: str) -> list[str]:
    a, b = lock_versions(before), lock_versions(after)
    out = []
    for name in sorted(set(a) | set(b)):
        old, new = a.get(name, set()), b.get(name, set())
        if old == new:
            continue
        gone, came = sorted(old - new), sorted(new - old)
        if gone and came and len(gone) == len(came):
            out += [f"{name} {o} → {n}" for o, n in zip(gone, came)]
        else:
            out += [f"{name} {o} removed" for o in gone] + [f"{name} {n} added" for n in came]
    return out


# --- finding a fix -------------------------------------------------------------------------


@dataclass
class Group:
    workspace: str
    ws_dir: str
    crate: str
    findings: list[Finding]
    lock: str = ""  # the fixed Cargo.lock, if a simple fix was found
    changes: list[str] = field(default_factory=list)
    reason: str = ""  # why there is no simple fix
    after: set[Finding] = field(default_factory=set)  # what cargo-deny reports once fixed
    also: list[str] = field(default_factory=list)  # other crates the same fix clears

    @property
    def why(self) -> str:
        ids = sorted({f.ident for f in self.findings if f.code != "yanked"})
        if any(f.code == "yanked" for f in self.findings):
            ids.append("yanked versions")
        return ", ".join(ids)

    @property
    def names(self) -> str:
        return ", ".join([self.crate, *self.also])

    @property
    def branch(self) -> str:
        return f"{BRANCH_PREFIX}{self.workspace}-{self.crate}"

    @property
    def lock_path(self) -> str:
        return str(Path(self.ws_dir) / "Cargo.lock")


def try_fix(g: Group, checks: str, baseline: set[Finding]) -> None:
    manifest = str(ROOT / g.ws_dir / "Cargo.toml")
    lock_file = ROOT / g.ws_dir / "Cargo.lock"
    original = lock_file.read_text()
    versions = sorted({f.version for f in g.findings if f.version})
    try:
        attempts = [[f"{g.crate}@{v}" for v in versions]]
        attempts.append(sorted({d for v in versions for d in dependents(original, g.crate, v)}))
        why = "no release the manifests allow clears it"
        for i, specs in enumerate(attempts):
            if not specs:
                continue
            for spec in specs:
                proc = run(["cargo", "update", "--manifest-path", manifest, "-p", spec], check=False)
                if proc.returncode != 0:
                    log(f"  cargo update -p {spec}: {proc.stderr.strip().splitlines()[-1:]}")
            after = deny(g.ws_dir, checks)
            if any(f.crate == g.crate and f.code in ADVISORY_CODES for f in after):
                continue  # try the dependents, on top of the first attempt
            new = after - baseline
            if new:
                why = "the update clears it but cargo-deny then reports " + "; ".join(
                    f"{f.code} {f.ident} ({f.crate} {f.version})".strip() for f in sorted(new, key=str)[:5])
                break
            fixed = lock_file.read_text()
            if fixed == original:
                continue
            g.lock, g.changes, g.after = fixed, lock_changes(original, fixed), after
            log(f"  fixed by updating {', '.join(specs)}" + (" (dependents)" if i else ""))
            return
        g.reason = why
    finally:
        lock_file.write_text(original)


def analyse() -> list[Group]:
    groups: list[Group] = []
    for ws, ws_dir, checks in WORKSPACES:
        if not (ROOT / ws_dir / "Cargo.lock").exists():
            continue
        log(f"{ws}: cargo deny check {checks}")
        baseline = deny(ws_dir, checks)
        by_crate: dict[str, list[Finding]] = {}
        for f in baseline:
            if f.code in ADVISORY_CODES and f.crate:
                by_crate.setdefault(f.crate, []).append(f)
        others = [f for f in baseline if f.code not in ADVISORY_CODES]
        if others:
            log(f"{ws}: {len(others)} error(s) outside the advisories check, left alone")
        pending = sorted(by_crate)
        while pending:
            crate = pending.pop(0)
            g = Group(ws, ws_dir, crate, sorted(by_crate[crate], key=lambda f: (f.ident, f.version)))
            log(f"{ws}: {crate}: {', '.join(sorted({f.ident for f in g.findings}))}")
            try_fix(g, checks, baseline)
            if g.lock:
                # One pull request for every crate the same update clears (serde and its yanked
                # serde_core and serde_derive, say), rather than one each with the same change.
                cleared = {f.crate for f in g.after if f.code in ADVISORY_CODES}
                for other in [c for c in pending if c not in cleared]:
                    pending.remove(other)
                    g.also.append(other)
                    g.findings += sorted(by_crate[other], key=lambda f: (f.ident, f.version))
                    log(f"  which also clears {other}")
            groups.append(g)
    return groups


# --- publishing ----------------------------------------------------------------------------


def findings_table(g: Group) -> str:
    rows = ["| Advisory | Kind | Version | Title |", "|---|---|---|---|"]
    for f in g.findings:
        ident = f"[{f.ident}]({f.url})" if f.url else f.ident
        rows.append(f"| {ident} | {f.code} | {f.version} | {f.title.replace('|', '/')} |")
    return "\n".join(rows)


def pr_body(g: Group) -> str:
    ws = "the workspace" if g.ws_dir == "." else f"the `{g.ws_dir}/` workspace"
    return "\n".join([
        f"cargo-deny reports {', '.join(f'`{c}`' for c in [g.crate, *g.also])} in {ws}:",
        "",
        findings_table(g),
        "",
        f"Updating `{g.lock_path}` within the version ranges the manifests already allow clears it, "
        "and `cargo deny check` reports nothing new afterwards. Changes:",
        "",
        *[f"- {c}" for c in g.changes],
        "",
        "Proposed by `.github/workflows/advisories.yml` (`tools/advisory_fix.py`; 22 §3.4). "
        "CI on this pull request is the verdict on the update. The branch is recomputed from `main` "
        "on each run and this pull request is closed if the advisory no longer applies.",
    ])


def issue_body(groups: list[Group]) -> str:
    out = ["cargo-deny reports these crates, and no lockfile-only update clears them: each needs a "
           "manifest change, a major release, a replacement, or an `ignore` entry in `deny.toml` "
           "with its reason. Kept up to date by `.github/workflows/advisories.yml` "
           "(`tools/advisory_fix.py`); closed when the list is empty.", ""]
    for g in groups:
        ws = "" if g.ws_dir == "." else f" (`{g.ws_dir}/` workspace)"
        out += [f"### `{g.crate}`{ws}", "", findings_table(g), "", f"Why not simple: {g.reason}.", ""]
    return "\n".join(out)


def gh_json(args: list[str]):
    return json.loads(run(["gh", *args]).stdout or "null")


def publish(groups: list[Group], base: str, dispatch_ci: bool) -> None:
    fixable = [g for g in groups if g.lock]
    run(["git", "fetch", "--no-tags", "-q", "origin", base])
    remote = set(run(["git", "ls-remote", "--heads", "origin", f"{BRANCH_PREFIX}*"]).stdout.split())
    open_prs = gh_json(["pr", "list", "--state", "open", "--limit", "200", "--json", "number,headRefName"])
    prs = {p["headRefName"]: p["number"] for p in open_prs if p["headRefName"].startswith(BRANCH_PREFIX)}
    start = run(["git", "rev-parse", "--abbrev-ref", "HEAD"]).stdout.strip()

    for g in fixable:
        ref = f"refs/heads/{g.branch}"
        lease = ""
        if ref in remote:
            run(["git", "fetch", "--no-tags", "-q", "origin", f"+{ref}:refs/remotes/origin/{g.branch}"])
            lease = run(["git", "rev-parse", f"origin/{g.branch}"]).stdout.strip()
            current_lock = run(["git", "show", f"origin/{g.branch}:{g.lock_path}"], check=False).stdout
            merge_base_ok = run(["git", "merge-base", "--is-ancestor", f"origin/{base}", lease], check=False).returncode == 0
            if current_lock == g.lock and merge_base_ok:
                log(f"{g.branch}: up to date")
                pushed = False
            else:
                pushed = True
        else:
            pushed = True
        if pushed:
            run(["git", "checkout", "-q", "-B", g.branch, f"origin/{base}"])
            (ROOT / g.lock_path).write_text(g.lock)
            run(["git", "add", g.lock_path])
            msg = f"Update {g.names} for {g.why}\n\n" + "\n".join(g.changes)
            run(["git", "commit", "-q", "-m", msg])
            run(["git", "push", "-q", f"--force-with-lease={ref}:{lease}", "origin", f"HEAD:{ref}"])
            log(f"{g.branch}: pushed")
        with tempfile.NamedTemporaryFile("w", suffix=".md", delete=False) as fh:
            fh.write(pr_body(g))
        if g.branch in prs:
            run(["gh", "pr", "edit", str(prs[g.branch]), "--body-file", fh.name])
        else:
            title = f"Update {g.names} for {g.why}"
            if g.ws_dir != ".":
                title += f" ({g.ws_dir})"
            run(["gh", "pr", "create", "--base", base, "--head", g.branch, "--title", title, "--body-file", fh.name])
            log(f"{g.branch}: pull request opened")
        os.unlink(fh.name)
        if pushed and dispatch_ci:
            run(["gh", "workflow", "run", "ci.yml", "--ref", g.branch], check=False)
    run(["git", "checkout", "-q", start], check=False)

    wanted = {g.branch for g in fixable}
    for branch, number in prs.items():
        if branch not in wanted:
            run(["gh", "pr", "close", str(number), "--delete-branch", "--comment",
                 "The advisory no longer needs this update on the default branch "
                 "(fixed there, or no longer simple: see the advisories issue)."])
            log(f"{branch}: closed")

    rest = [g for g in groups if not g.lock]
    issues = gh_json(["issue", "list", "--state", "open", "--limit", "100", "--search",
                      f'in:title "{ISSUE_TITLE}"', "--json", "number,title"])
    issue = next((i["number"] for i in issues if i["title"] == ISSUE_TITLE), None)
    if rest:
        with tempfile.NamedTemporaryFile("w", suffix=".md", delete=False) as fh:
            fh.write(issue_body(rest))
        if issue:
            run(["gh", "issue", "edit", str(issue), "--body-file", fh.name])
        else:
            run(["gh", "issue", "create", "--title", ISSUE_TITLE, "--body-file", fh.name])
        os.unlink(fh.name)
    elif issue:
        run(["gh", "issue", "close", str(issue), "--comment", "cargo-deny reports no advisory without a simple fix."])


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0], formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--publish", action="store_true", help="push branches, open pull requests and keep the issue")
    ap.add_argument("--base", default="main", help="the branch fixes start from and pull requests target")
    ap.add_argument("--dispatch-ci", action="store_true", help="start ci.yml on each pushed branch")
    ap.add_argument("--summary", help="append a Markdown summary to this file (e.g. $GITHUB_STEP_SUMMARY)")
    args = ap.parse_args()

    if run(["git", "status", "--porcelain", "--", "Cargo.lock", "fuzz/Cargo.lock"]).stdout.strip():
        raise SystemExit("advisory_fix: a Cargo.lock has uncommitted changes; commit or stash them first")
    groups = analyse()
    lines = ["## Rust advisories", ""]
    if not groups:
        lines.append("cargo-deny reports no advisory.")
    for g in groups:
        verdict = f"simple fix on `{g.branch}`: " + "; ".join(g.changes) if g.lock else f"no simple fix: {g.reason}"
        lines.append(f"- `{g.names}` ({g.workspace}; {g.why}): {verdict}")
    text = "\n".join(lines)
    print(text)
    if args.summary:
        with open(args.summary, "a") as fh:
            fh.write(text + "\n")
    if args.publish:
        publish(groups, args.base, args.dispatch_ci)
    return 0


if __name__ == "__main__":
    sys.exit(main())
