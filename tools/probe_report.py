#!/usr/bin/env python3
"""What the running code used from the catalogues, against the catalogues (0107 §1–3; 0108 §1–2;
0105 §2; 24 §11).

  python3 tools/probe_report.py PROBE_FILE...            report; exit 0
  python3 tools/probe_report.py --strict PROBE_FILE...   exit 1 on anything unlisted, or an empty probe
  python3 tools/probe_report.py --ratchet tools/probe_baseline.txt PROBE_FILE...
                                                         also exit 1 when the entries not observed
                                                         differ from the baseline's
  python3 tools/probe_report.py --write-baseline tools/probe_baseline.txt PROBE_FILE...
                                                         write the entries not observed as the baseline

A probe file is what `triplespace --probe FILE` and `triplespace-server --probe FILE` write
(`TRIPLESPACE_PROBE`): one `{kind} {name}` line per name a process used, several processes
appending to one file. Each kind is compared with the registry files that list it:

  permission   docs/registry/permissions.toml (the catalogue, 09 §2.2) and the [permissions]
               lists of docs/registry/groups.toml (the names the code embeds)
  setting      docs/registry/settings.toml (23 §1), keyed by `key`
  log-event    docs/registry/log-events.toml (16 §2.3), `type/action`; a `type/*` entry covers
               every action of the type
  tenancy      the [switches] of docs/registry/tenancy.toml (08 §5.1), and the ceilings of the
               `bound = "ceiling"` settings of settings.toml (23 §3.1), 0108 §2
  module       docs/registry/action-api.toml (18 §2.3), `action=edit`, `list=blocks`; a bare
               name (`wbeditentity`) is an `action=` module, 0108 §1
  route        docs/registry/routes.toml (18 §3.2), `GET /account`; a bare path covers every
               method, and path parameters compare as `{}` whatever their names, 0108 §1.
               The REST routes, and the routes outside rest.php that the file lists and the
               server reports: the dump routes and `/.well-known/tlog/` (0108 A1)

and for each the report names:

  unlisted       used, but missing from a file that lists the kind: the code does something the
                 documentation does not say, or misspells it
  not observed   listed, but not used in these runs: not built, or not exercised by them
  used           listed and used

A run observes only the paths its tests take, so "not observed" is not "not built". With
--strict, anything unlisted, or a probe with no lines at all, fails the run. When
GITHUB_STEP_SUMMARY is set the report is also appended there, for the CI run's summary page.

The ratchet (0107 A2) holds the not-observed set to a committed baseline, `{kind} {name}` lines
as a probe file's. It is for the union of every job's probe file, since one job's runs see only
part of the catalogues. A listed entry that is neither observed nor in the baseline fails: a new
catalogue entry is exercised through a running server by the client checks, the permission
battery or the end-to-end suite, or it is added to the baseline with the reason after it
(`{kind} {name}  # reason`; tools/known_list.py fails one added without, 0107 A3). A baseline
entry that is observed, or that the catalogues no longer list, fails too, so the baseline only
shrinks unless a change says otherwise; --write-baseline rewrites it, reasons kept.
"""
import os
import re
import sys

try:
    import tomllib
except ModuleNotFoundError:   # Python < 3.11: put docs/tomli-*.whl on PYTHONPATH, as docs/check.sh does
    import tomli as tomllib

import known_list

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
REG = os.path.join(ROOT, "docs", "registry")


def load(name):
    with open(os.path.join(REG, name), "rb") as fh:
        return tomllib.load(fh)


def catalogues():
    """{kind: [(file label, set of names)]}: every file that lists each kind."""
    perms = {n for r in load("permissions.toml").get("permission", []) for n in r.get("names", [])}
    groups = {n for v in load("groups.toml").get("permissions", {}).values() if isinstance(v, list) for n in v}
    settings = {r["key"] for r in load("settings.toml").get("setting", []) if "key" in r}
    events = {n for r in load("log-events.toml").get("event", []) for n in r.get("events", [])}
    settings_rows = load("settings.toml").get("setting", [])
    # A switch, or the ceiling of a `bound = "ceiling"` setting, which is a tenancy record
    # keyed by the setting (or by its `ceiling` field) (23 §1.4, §3.1).
    switches = set(load("tenancy.toml").get("switches", {})) | {
        r.get("ceiling") or r["key"] for r in settings_rows if r.get("bound") == "ceiling" and "key" in r}
    modules = {m if "=" in m else f"action={m}"
               for r in load("action-api.toml").get("module", []) for m in r.get("modules", [])}
    routes = {norm_route(x) for r in load("routes.toml").get("route", []) for x in r.get("routes", [])}
    return {
        "permission": [("`permissions.toml`", perms), ("`groups.toml` [permissions]", groups)],
        "setting": [("`settings.toml`", settings)],
        "log-event": [("`log-events.toml`", events)],
        "tenancy": [("`tenancy.toml` [switches], or a ceiling in `settings.toml`", switches)],
        "module": [("`action-api.toml`", modules)],
        "route": [("`routes.toml`", routes)],
    }


def norm_route(r):
    """A route with every path parameter written `{}`, as catalogues.py compares them: the
    catalogue writes a parameter as its ADR does (`{page ID}`), the router as the code does."""
    m = re.match(r"^(?:(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\s+)?(.+)$", r.strip())
    method, path = (m.group(1), m.group(2)) if m else (None, r.strip())
    path = re.sub(r"\{[^}]*\}", "{}", path.split("?")[0].rstrip("/") or "/")
    return f"{method} {path}" if method else path


def listed(kind, name, names):
    if name in names:
        return True
    if kind == "log-event" and "/" in name:
        return f"{name.split('/', 1)[0]}/*" in names
    if kind == "route" and " " in name:
        return name.split(" ", 1)[1] in names   # normalized: no space inside a path
    return False


def used(kind, entry, seen):
    """Whether a listed entry was used: a bare route path by any method."""
    if entry in seen:
        return True
    return kind == "route" and " " not in entry and any(s.split(" ", 1)[-1] == entry for s in seen)


def observed(paths):
    out = {}
    for p in paths:
        try:
            with open(p, encoding="utf-8") as fh:
                for line in fh:
                    kind, _, name = line.strip().partition(" ")
                    if kind == "route":
                        name = norm_route(name)
                    if name:
                        out.setdefault(kind, set()).add(name)
        except FileNotFoundError:
            print(f"probe_report: no probe file {p}", file=sys.stderr)
    return out


TITLES = {"permission": "Permissions checked", "setting": "Settings read", "log-event": "Log events written",
          "tenancy": "Tenancy switches read", "module": "Action API modules served", "route": "Routes served"}


def quiet_entries(seen, cats):
    """`(kind, name)` for every listed entry these runs did not use, a `type/*` entry apart."""
    out = set()
    for kind, files in cats.items():
        got = seen.get(kind, set())
        for n in set().union(*(names for _, names in files)):
            if not n.endswith("/*") and not used(kind, n, got):
                out.add((kind, n))
    return out


def read_baseline(path):
    """`(kind, name)` for every entry of the baseline."""
    return {tuple(e.split(" ", 1)) for e in known_list.read(path)}


BASELINE_HEAD = """\
# Catalogue entries that no run through a real server exercises yet (0107 A2; 24 §11): the
# client checks, the permission battery and the end-to-end suite together. `{kind} {name}`, as
# a probe file's lines. tools/probe_report.py --ratchet fails when a listed entry is neither
# observed nor here, and when an entry here is observed or no longer listed. An entry here is
# not necessarily unbuilt or untested: the Rust tests run in process and write no probe.
# A new entry says why after two spaces and a `#`, or CI fails (0107 A3; tools/known_list.py).
# Rewritten by: tools/probe_report.py --write-baseline tools/probe_baseline.txt PROBE_FILE...
"""


def write_baseline(path, quiet):
    known_list.write(path, BASELINE_HEAD, {f"{kind} {name}" for kind, name in quiet})


def ratchet(quiet, baseline):
    """The report's ratchet section and its problems."""
    new, gone = sorted(quiet - baseline), sorted(baseline - quiet)
    lines = ["### The ratchet", "",
             f"{len(quiet & baseline)} entries not observed, as the baseline says; "
             f"{len(new)} not observed and not in it; {len(gone)} in it and observed or no longer listed.", ""]
    if new:
        lines += ["**Listed, exercised by no run, and not in the baseline.** Exercise each through a running "
                  "server (`tools/client_compat.sh`, `tools/acl_check.py`, `ui/e2e`), or add it to "
                  "`tools/probe_baseline.txt` with the reason after it (`entry  # reason`):", "",
                  ", ".join(f"`{k} {n}`" for k, n in new), ""]
    if gone:
        lines += ["**In the baseline, but observed now or no longer listed.** Remove each from "
                  "`tools/probe_baseline.txt`:", "",
                  ", ".join(f"`{k} {n}`" for k, n in gone), ""]
    return lines, [f"unexercised: {k} {n}" for k, n in new] + [f"stale baseline: {k} {n}" for k, n in gone]


def report(seen, cats):
    lines = ["## What the code used from the catalogues (0107; 24 §11)", ""]
    problems = []
    if not seen:
        lines += ["**Nothing was observed.** The probe was not on, or the runs used nothing.", ""]
        problems.append("empty probe")
    for kind, files in cats.items():
        got = seen.get(kind, set())
        unlisted = sorted(n for n in got if not all(listed(kind, n, names) for _, names in files))
        union = set().union(*(names for _, names in files))
        quiet = sorted(n for n in union if not n.endswith("/*") and not used(kind, n, got))
        lines.append(f"### {TITLES[kind]}")
        lines.append("")
        lines.append(f"{len(got) - len(unlisted)} listed used, {len(unlisted)} unlisted, "
                     f"{len(quiet)} listed but not observed.")
        lines.append("")
        if unlisted:
            lines += ["| Unlisted | Missing from |", "|---|---|"]
            for n in unlisted:
                missing = [label for label, names in files if not listed(kind, n, names)]
                lines.append(f"| `{n}` | {', '.join(missing)} |")
            lines.append("")
            problems += [f"{kind} {n}" for n in unlisted]
        if quiet:
            lines += ["<details><summary>Not observed: not built, or not exercised by these runs</summary>", "",
                      ", ".join(f"`{n}`" for n in quiet), "", "</details>", ""]
    others = sorted(set(seen) - set(cats))
    if others:
        lines += [f"Lines of an unknown kind were ignored: {', '.join(others)}.", ""]
    return "\n".join(lines), problems


def main(argv):
    strict = "--strict" in argv
    opts = {}
    rest = [a for a in argv if a != "--strict"]
    paths = []
    while rest:
        a = rest.pop(0)
        if a in ("--ratchet", "--write-baseline"):
            if not rest:
                sys.exit(f"probe_report.py: {a} needs a file")
            opts[a] = rest.pop(0)
        elif a.startswith("--"):
            sys.exit(f"probe_report.py: unknown option {a}")
        else:
            paths.append(a)
    if not paths:
        sys.exit("usage: probe_report.py [--strict] [--ratchet BASELINE | --write-baseline BASELINE] PROBE_FILE...")
    seen, cats = observed(paths), catalogues()
    text, problems = report(seen, cats)
    failed = strict and bool(problems)
    if "--write-baseline" in opts:
        if not seen:
            sys.exit("probe_report.py: nothing was observed, so no baseline is written")
        write_baseline(opts["--write-baseline"], quiet_entries(seen, cats))
    if "--ratchet" in opts:
        lines, more = ratchet(quiet_entries(seen, cats), read_baseline(opts["--ratchet"]))
        text += "\n" + "\n".join(lines)
        # An empty probe would make every entry look unexercised: the first problem says enough.
        if more and seen:
            failed = True
            for m in more:
                print(f"probe_report: {m}", file=sys.stderr)
    print(text)
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as fh:
            fh.write(text + "\n")
    if failed:
        sys.exit(1)


if __name__ == "__main__":
    main(sys.argv[1:])
