#!/usr/bin/env python3
"""Extract proposed facts from FamilySearch Research Wiki pages: the demo's prototype (SCA-639).

Reads a MediaWiki XML export (such as tools/fs_slice.py cuts) and the vocabulary
(tools/fs_demo/vocabulary.toml: template mappings, line settings and value maps in the
shapes of chapter 13 §7.2, §7.4 and §8.5), and writes two CSV files:

  the table   one row per resource per line, in the conventions of chapter 21 §6.6, for
              Special:CreateEntitiesFromFile: `label`, one column per property (item
              values as IDs, times as years, several values `|`-separated with `\\|` and
              `\\\\` escaped), and two plain columns, `page url` and `line`, which the
              reference on every statement reads (`WDP854:{page url}`, `P2:{line}`)
  the report  one row per problem: inverted year ranges, an identifier cited with
              different years on one page, a link's years that differ from its row's
              "Years covered", lines with a year but no resource, one resource's name with
              two values of an identifier property (an alias, or two collections), and the
              strings no value map holds, with a count and an example page

Identifier properties' URL match patterns are read from the instance (`--api`), as
13 §8.3 has them come from the properties themselves.

  extract.py SLICE.xml --vocabulary tools/fs_demo/vocabulary.toml \\
      --api http://127.0.0.1:8090/w/api.php --out table.csv --report report.csv

Rows that repeat an identifier are not merged here: the import merges them through the
identifier, as 21 §6.6 does. What the prototype does not do: re-extraction (no
derivation records), qualifiers, per-fact approval.

The vocabulary is TOML, read with tomllib (Python 3.11+) or tomli; a `.json` file of the
same content is also read, for older Pythons.
"""

from __future__ import annotations

import argparse
import collections
import csv
import html
import json
import re
import sys
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Dict, Iterator, List, Optional, Tuple

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from fs_slice import read as read_export  # noqa: E402

YEAR = r"(1[0-9]{3}|20[0-9]{2})"
YEAR_RANGE = re.compile(YEAR + r"s?\s*(?:-|–|—|to)\s*(?:" + YEAR + r"|present|currently|current)\b", re.I)
ANY_YEAR = re.compile(r"\b" + YEAR + r"\b")
HEADING = re.compile(r"^(=+)\s*(.*?)\s*\1\s*$")
EXT_LINK = re.compile(r"\[(https?://[^\s\]]+)(?:\s+([^\]]*))?\]")
BARE_URL = re.compile(r"(?<![\[=\"'/])(https?://[^\s\]|<>{}]+)")
TEMPLATE = re.compile(r"\{\{([^{}]*)\}\}")
SKIP_SECTIONS = re.compile(r"^(brief )?history$|timeline|populated places|^references$|^sources$", re.I)
MAX_EVIDENCE = 400  # string values are limited to 400 characters


# --- the vocabulary -----------------------------------------------------------------------

def load_vocabulary(path: str) -> dict:
    if path.endswith(".json"):
        return json.loads(Path(path).read_text(encoding="utf-8"))
    try:
        import tomllib  # type: ignore
    except ImportError:
        try:
            import tomli as tomllib  # type: ignore
        except ImportError:
            sys.exit("reading TOML needs Python 3.11 or tomli; or pass the vocabulary as JSON")
    with open(path, "rb") as f:
        return tomllib.load(f)


def norm(text: str) -> str:
    """The value-map lookup key (13 §7.4): case-folded, whitespace collapsed, no trailing full stop."""
    return re.sub(r"\s+", " ", text).strip().rstrip(".").strip().casefold()


class Maps:
    """The value maps, recording every string they did not hold (13 §7.4)."""

    def __init__(self, maps: dict):
        self.maps = {name: {norm(k): v for k, v in m.items()} for name, m in maps.items()}
        self.unmapped: Dict[Tuple[str, str], List] = {}

    def get(self, name: str, text: str, page: str) -> Optional[str]:
        key = norm(text)
        if not key:
            return None
        hit = self.maps.get(name, {}).get(key)
        if hit is None:
            entry = self.unmapped.setdefault((name, key), [0, []])
            entry[0] += 1
            if page not in entry[1] and len(entry[1]) < 3:
                entry[1].append(page)
        return hit

    def peek(self, name: str, text: str) -> Optional[str]:
        return self.maps.get(name, {}).get(norm(text))


# --- wikitext -----------------------------------------------------------------------------

def plain(text: str) -> str:
    """Display text: links to their text, templates and markup removed."""
    text = re.sub(r"<ref[^>]*/>|<ref[^>]*>.*?</ref>", "", text, flags=re.S)
    text = re.sub(r"\[\[(?:[^|\]]*\|)?([^\]]*)\]\]", r"\1", text)
    text = EXT_LINK.sub(lambda m: m.group(2) or "", text)
    text = TEMPLATE.sub("", text)
    text = re.sub(r"<[^>]+>", "", text)
    text = text.replace("'''", "").replace("''", "")
    return re.sub(r"\s+", " ", html.unescape(text)).strip()


def without_urls(text: str) -> str:
    """The text with URLs and template calls removed but link text kept, for reading years."""
    text = re.sub(r"<ref[^>]*/>|<ref[^>]*>.*?</ref>", "", text, flags=re.S)
    text = EXT_LINK.sub(lambda m: " " + (m.group(2) or "") + " ", text)
    text = BARE_URL.sub(" ", text)
    return TEMPLATE.sub(" ", text)


def year_ranges(text: str) -> List[Tuple[int, Optional[int]]]:
    out = []
    for m in YEAR_RANGE.finditer(text):
        start = int(m.group(1))
        end = int(m.group(2)) if m.group(2) else None
        out.append((start, end))
    return out


def split_top(text: str, sep: str) -> List[str]:
    """Split on `sep` outside [[…]], {{…}} and […]."""
    parts, depth, cur, i = [], 0, [], 0
    while i < len(text):
        two = text[i:i + 2]
        if two in ("[[", "{{"):
            depth += 1; cur.append(two); i += 2; continue
        if two in ("]]", "}}"):
            depth = max(0, depth - 1); cur.append(two); i += 2; continue
        if text[i] == "[":
            depth += 1
        elif text[i] == "]":
            depth = max(0, depth - 1)
        if depth == 0 and text.startswith(sep, i):
            parts.append("".join(cur)); cur = []; i += len(sep); continue
        cur.append(text[i]); i += 1
    parts.append("".join(cur))
    return parts


def cell_content(cell: str) -> str:
    """A table cell without its attributes (`scope="row" | content`)."""
    parts = split_top(cell, "|")
    if len(parts) > 1 and re.match(r'^\s*[\w-]+\s*=', parts[0]) and "[" not in parts[0]:
        return "|".join(parts[1:]).strip()
    return cell.strip()


def template_calls(text: str) -> Iterator[Tuple[str, List[str], Dict[str, str]]]:
    for m in TEMPLATE.finditer(text):
        parts = [p.strip() for p in split_top(m.group(1), "|")]
        name = parts[0].replace("_", " ").strip()
        positional, named = [], {}
        for p in parts[1:]:
            k, eq, v = p.partition("=")
            if eq and re.match(r"^[\w ]+$", k.strip()):
                named[k.strip()] = v.strip()
            else:
                positional.append(p)
        yield name, positional, named


def param(positional: List[str], named: Dict[str, str], key: str) -> Optional[str]:
    if key.isdigit():
        i = int(key) - 1
        value = positional[i] if i < len(positional) else named.get(key)
    else:
        value = named.get(key)
    return value if value else None


def fill(pattern: str, positional, named) -> str:
    return re.sub(r"\{(\w+)\}", lambda m: param(positional, named, m.group(1)) or "", pattern)


def same_template(a: str, b: str) -> bool:
    a, b = a.strip(), b.strip()
    return a[:1].upper() + a[1:] == b[:1].upper() + b[1:]


def condition_holds(cond: dict, positional, named) -> bool:
    value = param(positional, named, str(cond["param"]))
    if cond.get("absent"):
        return value is None
    if cond.get("present"):
        return value is not None
    if "equals" in cond:
        return value == cond["equals"]
    if "matches" in cond:
        return value is not None and re.search(cond["matches"], value) is not None
    return True


# --- lines --------------------------------------------------------------------------------

class Line:
    def __init__(self, number: int, text: str, path: List[str], columns: Optional[Dict[str, str]] = None):
        self.number = number        # the first line of the page's text it comes from
        self.text = text            # its wikitext: the evidence
        self.path = path            # its heading path, pseudo-headings included
        self.columns = columns or {}  # for a table row: column name -> cell content


def lines_of(text: str) -> Iterator[Line]:
    """List items and table rows with their heading paths (13 §8.1)."""
    raw = text.split("\n")
    path: List[Tuple[int, str]] = []
    i = 0
    while i < len(raw):
        line = raw[i]
        stripped = line.strip()
        m = HEADING.match(stripped)
        if m:
            level = len(m.group(1))
            path = [p for p in path if p[0] < level] + [(level, plain(m.group(2)))]
            i += 1
            continue
        if re.fullmatch(r"('''?)[^']+\1:?", stripped):
            nxt = next((r.strip() for r in raw[i + 1:] if r.strip()), "")
            if nxt[:1] in ("*", "#", ":") or nxt.startswith("{|"):
                level = (path[-1][0] if path else 1) + 1
                path = [p for p in path if p[0] < level] + [(level, plain(stripped).rstrip(":"))]
                i += 1
                continue
        if stripped[:1] in ("*", "#", ":") and len(stripped) > 1:
            yield Line(i + 1, stripped, [p[1] for p in path])
            i += 1
            continue
        if stripped.startswith("{|"):
            i = yield from table_rows(raw, i, [p[1] for p in path])
            continue
        i += 1


def table_rows(raw: List[str], start: int, path: List[str]):
    """The rows of the table opening at raw[start]; returns the index after it."""
    names: List[str] = []
    seen_data = False
    rows: List[Tuple[int, List[str]]] = []
    cur: Optional[Tuple[int, List[str]]] = None
    depth = 0
    i = start
    while i < len(raw):
        s = raw[i].strip()
        if s.startswith("{|"):
            depth += 1
            if depth > 1:
                cur and cur[1].append(raw[i])
            i += 1
            continue
        if s.startswith("|}"):
            depth -= 1
            if depth == 0:
                i += 1
                break
            cur and cur[1].append(raw[i])
            i += 1
            continue
        if depth == 1 and s.startswith("|-"):
            if cur:
                rows.append(cur)
            cur = (i + 1, [])
        elif depth == 1 and not s.startswith("|+"):
            if cur is None:
                cur = (i + 1, [])
            cur[1].append(raw[i])
        i += 1
    if cur:
        rows.append(cur)
    for number, body in rows:
        if not body or not "".join(body).strip():
            continue
        cells: List[Tuple[bool, str]] = []
        for b in body:
            b = b.strip()
            if b.startswith("!"):
                for c in split_top(b[1:], "!!"):
                    cells.append((True, cell_content(c)))
            elif b.startswith("|"):
                for c in split_top(b[1:], "||"):
                    cells.append((False, cell_content(c)))
            elif cells:
                head, content = cells[-1]
                cells[-1] = (head, content + "\n" + b)
        if not seen_data and cells and all(h for h, _ in cells):
            names = [plain(c) for _, c in cells]
            continue
        seen_data = True
        columns = {names[k]: c for k, (_, c) in enumerate(cells) if k < len(names) and names[k]}
        yield Line(number, "\n".join(b.strip() for b in body), path, columns)
    return i


# --- identifiers from URLs (13 §8.3) ------------------------------------------------------

def fetch_patterns(api: str, properties: List[str]) -> List[Tuple[str, re.Pattern]]:
    url = api + "?" + urllib.parse.urlencode({
        "action": "wbgetentities", "ids": "|".join(properties), "props": "claims", "format": "json"})
    with urllib.request.urlopen(url) as r:
        entities = json.load(r)["entities"]
    out = []
    for order, pid in enumerate(properties):
        for claim in entities.get(pid, {}).get("claims", {}).get("WDP8966", []):
            value = claim["mainsnak"].get("datavalue", {}).get("value")
            if not value:
                continue
            try:
                out.append((order, -len(value), pid, re.compile(value, re.I)))
            except re.error as e:
                print(f"skipped the pattern of {pid}: {e}", file=sys.stderr)
    out.sort(key=lambda t: (t[0], t[1]))
    return [(pid, rx) for _, _, pid, rx in out]


def normalize_url(url: str) -> str:
    parts = urllib.parse.urlsplit(url.strip())
    host = parts.hostname or ""
    port = f":{parts.port}" if parts.port and parts.port not in (80, 443) else ""
    path = parts.path
    if len(path) > 1:
        path = path.rstrip("/")
    query = "&".join(q for q in parts.query.split("&")
                     if q and not re.match(r"(utm_[^=]*|fbclid|gclid|mc_cid|mc_eid)=", q))
    return urllib.parse.urlunsplit((parts.scheme.lower(), host.lower() + port, path, query, ""))


def identify(url: str, patterns) -> List[Tuple[str, str]]:
    found = []
    for pid, rx in patterns:
        m = rx.search(url)
        if m:
            value = next((g for g in m.groups() if g), None) if m.groups() else m.group(0)
            if value and (pid, value) not in found:
                found.append((pid, value))
    return found


def host_lookup(maps: Maps, name: str, url: str) -> Optional[str]:
    host = (urllib.parse.urlsplit(url).hostname or "").lower()
    labels = host.split(".")
    for k in range(len(labels) - 1):
        hit = maps.peek(name, ".".join(labels[k:]))
        if hit:
            return hit
    return None


# --- the extractor ------------------------------------------------------------------------

class Extractor:
    def __init__(self, vocab: dict, patterns, base: str):
        self.vocab = vocab
        self.source = next(iter(vocab["extraction"].values()))
        self.settings = self.source["lines"]
        self.maps = Maps(vocab.get("value-map", {}))
        self.patterns = patterns
        self.base = base
        self.ignore = [h.lower() for h in self.settings.get("ignore_hosts", [])]
        self.generic = {norm(g) for g in self.settings.get("generic_labels", [])}
        self.placeholders = [re.compile(p) for p in self.settings.get("placeholders", [])]
        self.rows: List[Dict[str, List[str]]] = []
        self.problems: List[dict] = []
        self.skipped = collections.Counter()
        self.columns: List[str] = ["label"]

    def column(self, name: str) -> None:
        if name not in self.columns:
            self.columns.append(name)

    def problem(self, kind: str, page: str, line: Optional[Line], detail: str) -> None:
        self.problems.append({"kind": kind, "page": page, "line": line.number if line else "",
                              "detail": detail, "evidence": (line.text[:MAX_EVIDENCE] if line else "")})

    def page_facts(self, title: str, text: str) -> Dict[str, List[str]]:
        facts: Dict[str, List[str]] = collections.defaultdict(list)
        for name, positional, named in template_calls(text):
            for m in self.vocab.get("mapping", {}).values():
                if m.get("subject") != "page" or not any(same_template(name, t) for t in [m["template"], *m.get("aliases", [])]):
                    continue
                if not all(condition_holds(c, positional, named) for c in m.get("when", [])):
                    continue
                for st in m.get("statements", []):
                    value = self.statement_value(st, positional, named, title)
                    if value and value not in facts[st["property"]]:
                        facts[st["property"]].append(value)
        return facts

    def statement_value(self, st: dict, positional, named, page: str) -> Optional[str]:
        if "value" in st:
            return st["value"].get("entity")
        raw = param(positional, named, str(st["param"]))
        if raw is None:
            return None
        if st.get("parser") == "item":
            return self.maps.get(st["map"], raw, page)
        return raw

    def call_subjects(self, text: str, page: str) -> List[dict]:
        """Resources from template calls that a `subject = call` mapping matches (13 §7.2)."""
        out = []
        for name, positional, named in template_calls(text):
            for m in self.vocab.get("mapping", {}).values():
                if m.get("subject") != "call" or not any(same_template(name, t) for t in [m["template"], *m.get("aliases", [])]):
                    continue
                if not all(condition_holds(c, positional, named) for c in m.get("when", [])):
                    continue
                ids = []
                for key in m.get("match", []):
                    value = param(positional, named, str(key["param"]))
                    if value:
                        ids.append((key["property"], value.strip()))
                if not ids:
                    continue
                facts = collections.defaultdict(list)
                for st in m.get("statements", []):
                    value = self.statement_value(st, positional, named, page)
                    if value:
                        facts[st["property"]].append(value)
                out.append({"ids": ids, "label": plain(fill(m.get("label", ""), positional, named)), "facts": facts})
        return out

    def link_subjects(self, line: Line, page: str) -> List[dict]:
        text = re.sub(r"<ref[^>]*/>|<ref[^>]*>.*?</ref>", "", line.text, flags=re.S)  # lines.in_ref = false
        text = TEMPLATE.sub(" ", text)
        links = [(m.group(1), m.group(2) or "") for m in EXT_LINK.finditer(text)]
        links += [(u, "") for u in BARE_URL.findall(EXT_LINK.sub(" ", text))]
        out = []
        for url, label in links:
            normalized = normalize_url(html.unescape(url))
            if any((urllib.parse.urlsplit(normalized).netloc + urllib.parse.urlsplit(normalized).path).startswith(h) for h in self.ignore):
                self.skipped["link to an ignored host"] += 1
                continue
            ids = identify(normalized, self.patterns)
            if not ids:
                ids = [(self.settings["url_property"], normalized)]
            facts = collections.defaultdict(list)
            providers = self.settings.get("providers")
            if providers:
                hit = host_lookup(self.maps, providers["map"], normalized)
                if hit:
                    facts[providers["property"]].append(hit)
            out.append({"ids": ids, "label": plain(label) or normalized, "facts": facts, "link_years": year_ranges(plain(label))})
            if self.settings.get("first_link_only"):
                break
        return out

    def run(self, title: str, revision: str, text: str) -> None:
        url = f"{self.base}index.php?title={urllib.parse.quote(title.replace(' ', '_'))}&oldid={revision}"
        page_facts = self.page_facts(title, text)
        cited: Dict[Tuple[str, str], Dict[Tuple, Line]] = collections.defaultdict(dict)
        for line in lines_of(text):
            if any(SKIP_SECTIONS.search(h) for h in line.path):
                self.skipped["line under a history, timeline, populated-places or references heading"] += 1
                continue
            subjects = self.call_subjects(re.sub(r"<ref[^>]*>.*?</ref>", "", line.text, flags=re.S), title) + self.link_subjects(line, title)
            # A resource with no label of its own, or one that names only the site ("FamilySearch
            # Catalog", {{WorldCat|1054132|disp=At various libraries (WorldCat)}} beside the
            # book's {{FSC}}), takes the label of the line's first resource with a name.
            for s in subjects:
                if norm(s["label"]) in self.generic or s["label"].startswith("http"):
                    s["label"] = ""
            named = next((s["label"] for s in subjects if s["label"]), "")
            for s in subjects:
                s["label"] = s["label"] or named or plain(line.text).lstrip("*#: ")[:250]
            for rx in self.placeholders:
                if rx.search(plain(line.text)):
                    self.problem("placeholder text", title, line, f"the line still holds the boilerplate's {rx.pattern!r}")
            line_facts = self.line_facts(line, title, page_facts)
            years = self.years(line, title)
            if not subjects:
                if ANY_YEAR.search(plain(line.text)) and not line.text.lstrip().startswith(("*[[", "#[[")):
                    self.problem("year without a resource", title, line, "the line has a year but no identifier or link")
                else:
                    self.skipped["line without a resource"] += 1
                continue
            for s in subjects:
                facts = collections.defaultdict(list)
                for source in (line_facts, s["facts"]):
                    for p, vs in source.items():
                        for v in vs:
                            if v not in facts[p]:
                                facts[p].append(v)
                if years:
                    start, end = years
                    facts["WDP7103"] = [str(start)]
                    if end:
                        facts["WDP7104"] = [str(end)]
                for start, end in s.get("link_years", []):
                    if years and end and (start, end) != years:
                        self.problem("years disagree", title, line,
                                     f"the link says {start}-{end}, the Years covered column {years[0]}-{years[1] or ''}")
                row = {"label": [s["label"][:250]]}
                for pid, value in s["ids"]:
                    row.setdefault(pid, []).append(value)
                    cited[(pid, value)][years] = line
                row.update(facts)
                row["page url"] = [url]
                row["page"] = [title]
                row["line"] = [line.text if len(line.text) <= MAX_EVIDENCE else line.text[:MAX_EVIDENCE - 1] + "…"]
                for k in row:
                    self.column(k)
                self.rows.append(row)
        for (pid, value), by_years in cited.items():
            spans = [y for y in by_years if y]
            if len(set(spans)) > 1:
                shown = ", ".join(f"{a}-{b or ''} (line {by_years[(a, b)].number})" for a, b in spans)
                self.problem("one identifier, different years", title, by_years[spans[0]], f"{pid} {value} is cited as {shown}")

    def years(self, line: Line, page: str) -> Optional[Tuple[int, Optional[int]]]:
        """The line's years: its columns' year-range cell, else its text outside URLs and templates."""
        found = []
        for name, spec in self.settings.get("columns", {}).items():
            if spec.get("parser") == "year-range" and name in line.columns:
                found = year_ranges(plain(line.columns[name]))
                break
        else:
            found = year_ranges(without_urls(line.text))
        for start, end in found:
            if end is not None and end < start:
                self.problem("inverted year range", page, line, f"{start}-{end}: the end is before the start")
        good = [(s, e) for s, e in found if e is None or e >= s]
        return good[0] if good else None

    def line_facts(self, line: Line, page: str, page_facts) -> Dict[str, List[str]]:
        facts: Dict[str, List[str]] = collections.defaultdict(list)
        for p in self.settings.get("inherit", []):
            facts[p] = list(page_facts.get(p, []))
        headings = self.settings.get("headings", [])
        if isinstance(headings, dict):
            headings = [headings]
        for h in headings:
            for heading in reversed(line.path):  # the nearest heading the map holds
                hit = self.maps.peek(h["map"], heading)
                if hit:
                    facts[h["property"]] = [hit]
                    break
        for name, spec in self.settings.get("columns", {}).items():
            if name not in line.columns or spec.get("parser") != "item":
                continue
            seps = spec.get("split", [])
            seps = [seps] if isinstance(seps, str) else seps
            pieces = [plain(line.columns[name])]
            for sep in seps:
                pieces = [x for p in pieces for x in p.split(sep)]
            values = []
            for piece in pieces:
                for t in spec.get("trim", []):
                    piece = re.sub(t, "", piece.strip(), flags=re.I)
                hit = self.maps.get(spec["map"], piece, page)
                if hit and hit not in values:
                    values.append(hit)
            if values:
                facts[spec["property"]] = values  # a column's values replace the heading's
        return facts

    def stem(self, label: str) -> str:
        """A resource's name without a trailing place: `…, Malta`, `…, Fiji` or the boilerplate's
        `…, COUNTRY` name one collection, where the place is a key of a value map or a placeholder."""
        head, _, tail = label.rpartition(",")
        if head and (any(norm(tail) in m for m in self.maps.maps.values())
                     or any(rx.search(tail) for rx in self.placeholders)):
            return head.strip()
        return label.strip()

    def alias_report(self) -> None:
        """One resource under two identifiers of one property: rows on different pages whose names
        differ only by a trailing place and whose values of an identifier property differ, no page
        citing two of them (Ancestry's collection as `ukforeignvitals` on Malta's page and as
        `1993` on Fiji's). The import matches by identifier, so these become two items; the report
        names them for a person to judge."""
        seen: Dict[Tuple[str, str], Dict[str, List[str]]] = collections.defaultdict(dict)
        names: Dict[str, str] = {}
        for row in self.rows:
            stem = self.stem(row["label"][0])
            key = norm(stem)
            names.setdefault(key, stem)
            for pid in self.settings["identifiers"]:
                for value in row.get(pid, []):
                    pages = seen[(key, pid)].setdefault(value, [])
                    if row["page"][0] not in pages:
                        pages.append(row["page"][0])
        for (key, pid), values in sorted(seen.items()):
            # A page that cites two of the values lists two resources of one name (parish
            # registers under separate headings): only values no page holds together are
            # one resource cited two ways.
            pages_of = [set(p) for p in values.values()]
            if len(values) < 2 or any(a & b for i, a in enumerate(pages_of) for b in pages_of[i + 1:]):
                continue
            shown = "; ".join(f"{v} on {', '.join(p[:3])}{' and others' if len(p) > 3 else ''}"
                              for v, p in sorted(values.items(), key=lambda kv: -len(kv[1])))
            # One page for each value, so that each way of citing it is a click away.
            pages = [ps[0] for ps in values.values()]
            self.problems.append({"kind": "identifier alias?", "page": "; ".join(pages), "line": "",
                                  "detail": f'"{names[key]}" has {len(values)} values of {pid}: {shown}',
                                  "evidence": ""})

    def unmapped_report(self) -> None:
        for (name, key), (count, pages) in sorted(self.maps.unmapped.items(), key=lambda kv: -kv[1][0]):
            self.problems.append({"kind": "unmapped string", "page": "; ".join(pages), "line": "",
                                  "detail": f'"{key}" is not in the {name} map ({count} times)', "evidence": ""})


def escape(value: str) -> str:
    """A value in a cell: `\\` and `|` escaped, as 21 §6.6 (0106 A8) reads them."""
    return value.replace("\\", "\\\\").replace("|", "\\|")


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("export")
    p.add_argument("--vocabulary", required=True)
    p.add_argument("--api", required=True, help="the instance's api.php, for the identifier properties' URL patterns")
    p.add_argument("--out", required=True, help="the table (CSV)")
    p.add_argument("--report", required=True, help="the quality report (CSV)")
    args = p.parse_args()

    vocab = load_vocabulary(args.vocabulary)
    settings = next(iter(vocab["extraction"].values()))["lines"]
    patterns = fetch_patterns(args.api, settings["identifiers"])
    header, pages = read_export(args.export)
    base_page = re.search(r"<base>(.*?)</base>", header)
    base = base_page.group(1).rsplit("/", 1)[0] + "/" if base_page else ""
    ex = Extractor(vocab, patterns, base)
    n = 0
    for page in pages:
        title = html.unescape(re.search(r"<title>(.*?)</title>", page).group(1))
        revision = re.search(r"<revision>\s*<id>(\d+)</id>", page)
        text = re.search(r"<text[^>]*>(.*?)</text>", page, re.S)
        if "<redirect" in page or not text:
            continue
        ex.run(title, revision.group(1) if revision else "", html.unescape(text.group(1)))
        n += 1
    ex.alias_report()
    ex.unmapped_report()

    columns = [c for c in ex.columns if c not in ("page", "page url", "line")] + ["page url", "line"]
    with open(args.out, "w", newline="", encoding="utf-8") as f:
        w = csv.writer(f)
        w.writerow(columns)
        for row in ex.rows:
            w.writerow(["|".join(escape(v) for v in row.get(c, [])) if c not in ("page url", "line") else
                        escape(row[c][0]) for c in columns])
    with open(args.report, "w", newline="", encoding="utf-8") as f:
        w = csv.DictWriter(f, fieldnames=["kind", "page", "line", "detail", "evidence"])
        w.writeheader()
        w.writerows(ex.problems)

    kinds = collections.Counter(p["kind"] for p in ex.problems)
    print(f"{n} pages, {len(ex.rows)} rows to {args.out}; {len(ex.problems)} problems to {args.report}")
    for k, c in kinds.most_common():
        print(f"  {c:5} {k}")
    print("skipped:")
    for k, c in ex.skipped.most_common():
        print(f"  {c:5} {k}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
