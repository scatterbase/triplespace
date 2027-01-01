#!/usr/bin/env python3
"""The lists of what the tests are known not to reach, and the rule that one grows only with a
reason (0107 A3; 0056 A36; 22 §4.2, §4.9).

  python3 tools/known_list.py [--base REV]   exit 1 when a list has an entry REV's has not and
                                             the entry gives no reason

The lists are tools/probe_baseline.txt (catalogue entries no run exercises, held by
probe_report.py --ratchet) and tools/probe_silent.txt (leak probes the permission battery's
audit cannot show able to fail, held by `AUDIT=1 tools/acl_check.sh`). Each line is an entry,
and a reason may follow it after two spaces and a `#`:

  route GET /widget  # no client reads it until the widget page is built (0140 §3)

An entry that was there before the rule gives none. REV is where the change began: by default
the merge base with origin/main, and in CI the first parent of the commit it runs on, which is
the branch a pull request goes into. A list REV does not have is a new one, and is let through.
"""
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LISTS = ("tools/probe_baseline.txt", "tools/probe_silent.txt")


def parse(text):
    """{entry: its reason, or ""}, comment lines and blank ones left out."""
    out = {}
    for line in text.splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            entry, _, reason = re.sub(r"\s{2,}#", "  #", line, count=1).partition("  #")
            out[entry.strip()] = reason.strip()
    return out


def read(path):
    """A list's entries and reasons; none where there is no such file."""
    try:
        with open(path, encoding="utf-8") as fh:
            return parse(fh.read())
    except FileNotFoundError:
        return {}


def write(path, head, entries):
    """Writes `entries` under `head`, each with the reason the file already gave for it."""
    reasons = read(path)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(head)
        for e in sorted(entries):
            fh.write(f"{e}  # {reasons[e]}\n" if reasons.get(e) else f"{e}\n")


def git(*args):
    return subprocess.run(["git", "-C", ROOT, *args], capture_output=True, text=True, check=False)


def main(argv):
    if argv and (argv[0] != "--base" or len(argv) != 2):
        sys.exit("usage: known_list.py [--base REV]")
    base = argv[1] if argv else git("merge-base", "origin/main", "HEAD").stdout.strip()
    # Without the commit every list would look new, and be let through.
    if not base or git("rev-parse", "--verify", "--quiet", f"{base}^{{commit}}").returncode != 0:
        sys.exit(f"known_list.py: no commit {base or 'to compare with; name one with --base'}")
    bare = 0
    for path in LISTS:
        before = git("show", f"{base}:{path}")
        if before.returncode != 0:
            print(f"{path}: new since {base[:12]}")
            continue
        old, new = parse(before.stdout), read(os.path.join(ROOT, path))
        added = sorted(e for e in new if e not in old)
        print(f"{path}: {len(new)} entries, {len(added)} added and {len(old.keys() - new.keys())} "
              f"removed since {base[:12]}")
        for e in added:
            if not new[e]:
                bare += 1
                print(f"known_list: {path}: `{e}` is added with no reason", file=sys.stderr)
    if bare:
        sys.exit("known_list: reach each with a test, or say after it why not: `entry  # reason`")


if __name__ == "__main__":
    main(sys.argv[1:])
