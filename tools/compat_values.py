"""The datatypes the client checks write, shared by api_check.py (WikibaseIntegrator),
pwb_check.py (Pywikibot) and wdi_check.py (WikidataIntegrator).

Each check writes one statement of every datatype below through its own client, then compares
the datavalue the client sent with the one the server answers (`wbgetentities`), and reads the
statement back through the client. The Librarybase sample fixture defines properties of the
first six; with `--create-properties` a check
creates, through its client, a property of each datatype it did not find, which is how the last
two are covered on a fresh tenant.

Not a script: the checks import it from their own directory.
"""

import json
import urllib.parse
import urllib.request

# In the order the checks write them.
DATATYPES = [
    "string",
    "external-id",
    "url",
    "wikibase-item",
    "monolingualtext",
    "time",
    "quantity",
    "globe-coordinate",
]

# The values each check writes, as plain data; each client builds its own value from them.
TIME = "+2001-01-15T00:00:00Z"   # day precision (11), Gregorian, UTC
QUANTITY = 42                     # unit "1"
LATITUDE, LONGITUDE, COORD_PRECISION = 51.5, -0.125, 0.001
LANGUAGE = "en"                   # of the monolingual text


def text(stamp, datatype):
    """The string-like value of a datatype for this run."""
    return {
        "string": f"compat {stamp}",
        "external-id": f"compat-{stamp}",
        "url": f"https://example.org/compat/{stamp}",
        "monolingualtext": f"compat {stamp}",
    }[datatype]


def find_properties(datatype_of, want=DATATYPES, gap=5, limit=500):
    """{datatype: property ID} for the first property of each wanted datatype.

    `datatype_of(pid)` answers a property's datatype, or None when there is no such property;
    the scan stops after `gap` missing numbers in a row.
    """
    found, missing = {}, 0
    for n in range(1, limit):
        dt = datatype_of(f"P{n}")
        if dt is None:
            missing += 1
            if missing >= gap:
                break
            continue
        missing = 0
        if dt in want and dt not in found:
            found[dt] = f"P{n}"
            if len(found) == len(want):
                break
    return found


def entity(api, eid):
    """The entity as `wbgetentities` gives it, read without any client."""
    url = f"{api.rstrip('/')}/w/api.php?" + urllib.parse.urlencode(
        {"action": "wbgetentities", "ids": eid, "format": "json"})
    with urllib.request.urlopen(url, timeout=60) as r:
        return json.load(r)["entities"][eid]


def claim_ids(entity_json):
    """{property: set of statement IDs}."""
    return {p: {c["id"] for c in cs} for p, cs in entity_json.get("claims", {}).items()}


def new_claims(before, after):
    """{property: statement JSON} for the statements of `after` that `before` did not have,
    one per property (the checks add one per property)."""
    old = claim_ids(before)
    out = {}
    for p, cs in after.get("claims", {}).items():
        for c in cs:
            if c["id"] not in old.get(p, set()):
                out[p] = c
    return out


def _drop_nulls(v):
    # A client may send an optional field as null (Pywikibot's quantity bounds); Wikibase
    # answers without it. Absent and null are the same value.
    if isinstance(v, dict):
        return {k: _drop_nulls(x) for k, x in v.items() if x is not None}
    return v


def compare(sent, got):
    """None if the server's datavalue is the one the client sent, else what differs."""
    sent, got = _drop_nulls(sent), _drop_nulls(got)
    # An entity value sent by `numeric-id` alone (Pywikibot) is answered with its `id` added,
    # as Wikibase answers it: the same value.
    sv, gv = (sent or {}).get("value"), (got or {}).get("value")
    if (isinstance(sv, dict) and isinstance(gv, dict) and "id" not in sv and "id" in gv
            and "numeric-id" in sv and sv.get("numeric-id") == gv.get("numeric-id")):
        got = {**got, "value": {k: x for k, x in gv.items() if k != "id"}}
    if sent == got:
        return None
    if not isinstance(sent, dict) or not isinstance(got, dict):
        return f"sent {sent!r}, got {got!r}"
    diffs = []
    for k in sorted(set(sent) | set(got)):
        if sent.get(k) != got.get(k):
            diffs.append(f"{k}: sent {sent.get(k)!r}, got {got.get(k)!r}")
    return "; ".join(diffs)


def json_diff(a, b, path=""):
    """The paths at which two JSON values differ, as `path: a vs b` lines."""
    out = []
    if isinstance(a, dict) and isinstance(b, dict):
        for k in sorted(set(a) | set(b)):
            p = f"{path}/{k}"
            if k not in a:
                out.append(f"{p}: missing vs {str(b[k])[:80]}")
            elif k not in b:
                out.append(f"{p}: {str(a[k])[:80]} vs missing")
            else:
                out += json_diff(a[k], b[k], p)
    elif isinstance(a, list) and isinstance(b, list):
        if len(a) != len(b):
            out.append(f"{path}: {len(a)} entries vs {len(b)}")
        for i, (x, y) in enumerate(zip(a, b)):
            out += json_diff(x, y, f"{path}[{i}]")
    elif a != b:
        out.append(f"{path}: {str(a)[:80]} vs {str(b)[:80]}")
    return out
