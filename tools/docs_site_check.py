#!/usr/bin/env python3
"""Checks the documentation site's generated pages (0109 §1–4; 24 §16) without building it, so
`docs/check.sh` can run it where MkDocs is not installed; CI also builds the site strictly.
It also checks that every relative link in a page the site builds names a file that exists,
which is what the strict build most often refuses.

  python3 tools/docs_site_check.py      exit 1 on any problem
"""
import json
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import docs_site as site  # noqa: E402

problems = []

# 0109 §1: the navigation names every chapter and every ADR, from the files that exist.
nav = site.on_config({})["nav"]
flat = json.dumps(nav)
for _, f, _ in site.chapters():
    if f"architecture/{f}" not in flat or f"built/{f}" not in flat:
        problems.append(f"the navigation lacks chapter {f} or its As built page")
for f in site.decisions():
    if f"decisions/{f}" not in flat:
        problems.append(f"the navigation lacks {f}")

# 0109 §2: what the site generates is never committed.
for uri in ["index.md", "reference/rest.md", "built/index.md"] + [f"built/{f}" for _, f, _ in site.chapters()]:
    if os.path.exists(os.path.join(site.DOCS, uri)):
        problems.append(f"docs/{uri} is committed, but the site generates it")

# 0109 §3: an As built page per chapter, with every numbered heading of the chapter.
for n, f, title in site.chapters():
    page = site.built_chapter(n, f, title)
    for num, level, heading in site.chapter_sections(f):
        if f"{'#' * level} {num}. {heading}" not in page:
            problems.append(f"built/{f} lacks §{num}")

# 0109 §4: the REST reference has an entry for every operation of the contract.
ref = site.rest()
with open(os.path.join(site.DOCS, "api", "triplespace-v0.openapi.json"), encoding="utf-8") as fh:
    contract = json.load(fh)
for path, item in contract["paths"].items():
    for method in ("get", "post", "put", "patch", "delete"):
        if method in item and f"## `{method.upper()} {path}`" not in ref:
            problems.append(f"the REST reference lacks {method.upper()} {path}")

# 24 §16: a relative link in a page the site builds names a file that exists. The strict
# build refuses one that does not; this finds it where MkDocs is not installed.
LINK = re.compile(r"(?<!!)\[[^\]]*\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)")
LEFT_OUT = ("samples", "audits", "__pycache__")   # mkdocs.yml, exclude_docs
links = 0
for root, dirs, names in os.walk(site.DOCS):
    rel = os.path.relpath(root, site.DOCS)
    dirs[:] = [d for d in dirs if not (rel == "." and d in LEFT_OUT)]
    for name in sorted(names):
        if not name.endswith(".md") or (rel == "decisions" and name == "TEMPLATE.md"):
            continue
        fenced = False
        with open(os.path.join(root, name), encoding="utf-8") as fh:
            for number, line in enumerate(fh, 1):
                if line.lstrip().startswith("```"):
                    fenced = not fenced
                    continue
                if fenced:
                    continue
                for m in LINK.finditer(re.sub(r"`[^`]*`", "", line)):
                    target = m.group(1).split("#")[0]
                    if not target or target.startswith("/") or re.match(r"[a-z][a-z0-9+.-]*:", target):
                        continue
                    links += 1
                    if not os.path.exists(os.path.normpath(os.path.join(root, target))):
                        where = os.path.normpath(os.path.join("docs", rel, name))
                        problems.append(f"{where}:{number} links to {target}, which does not exist")

for p in problems:
    print("   -", p)
if problems:
    sys.exit(1)
print(f"ok: the site's navigation, {len(site.chapters())} As built pages and the REST reference are generated, none committed; {links} relative links name files that exist")
