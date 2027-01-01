#!/usr/bin/env python3
"""Captures Wikidata's `wbparsevalue` and `wbformatvalue` for a fixed list of inputs.

    python3 tools/capture_values.py docs/samples/wikidata/values.json

The answers are the samples `docs/samples/wikidata/values.json` holds, which
`triplespace-api-action` tests its own two modules against (18 §2.3). Requests are read-only,
one at a time and paced; a `429` is waited out. An existing file is added to: only cases it does
not hold are asked for, so delete it to capture everything again.
"""

import json
import pathlib
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

API = "https://www.wikidata.org/w/api.php"
PAUSE = 3.0
GREGORIAN = "http://www.wikidata.org/entity/Q1985727"
JULIAN = "http://www.wikidata.org/entity/Q1985786"
EARTH = "http://www.wikidata.org/entity/Q2"

# (parameters beside `values`, values)
PARSE = [
    ({"datatype": "time"}, [
        "1994-02-08", "1994-2-8", "+1994-02-08T00:00:00Z", "1994-02-08T12:30:00Z", "1994-02",
        "1994", "-44", "-0044", "44 BC", "44 BCE", "44 B.C.", "100 AD", "100 CE", "8 February 1994",
        "February 8, 1994", "Feb 8 1994", "8 Feb 1994", "8. February 1994", "8th February 1994",
        "1994 February 8", "February 1994", "1994 Feb", "8.2.1994", "8/2/1994", "2/8/1994",
        "13/2/1994", "2/13/1994", "1994/02/08", "1994.02.08", "15 March 44 BC", "4 July 1776",
        "1 January 1583", "31 December 1582", "15 October 1582", "4 October 1582", "1582-10-04",
        "1500", "1583", "1582", "99", "5", "0", "12000", "123456", "2 million BC", "13 billion BCE",
        "1994-13-01", "1994-02-30", "00:00"]),
    ({"datatype": "time"}, [
        "1994-02-08 (Julian)", "1994-02-08 Julian", "1994-02-08 Gregorian", "1994 (Gregorian)",
        "8 february 1994", "FEBRUARY 1994", "Sept 1994", "Sep 1994", "1994-00-00", "1994-02-00",
        "+1994-00-00T00:00:00Z", "+1994-02-00T00:00:00Z", "+0000001994-02-08T00:00:00Z",
        "-0044-03-15T00:00:00Z", "-44-03-15", "2001-02-03 04:05", "20010203", " 1994 ", "1994  ",
        "08-02-1994", "8-2-1994", "02-1994", "2/1994", "8 2 1994", "1994-1995", "today",
        "10000 BC", "1,994", "1 000 000", "2000000 BC", "8 février 1994", "8. Februar 1994",
        "1.1.2000", "12.11.10", "32 January 2000", "29 February 1900", ]),
    # Wikibase keeps a century's or a millennium's precision for the values after it in the same
    # request, so these stand apart, the ones that set none first.
    ({"datatype": "time"}, [
        "1980's", "19th century", "1st century BC", "2nd millennium", "100 years ago", "about 1994",
        "c. 1994", "1994?", "80s", "1800s", "2000s", "1980s", "1980s BCE", "19. century",
        "19. century CE", "2. century BCE", "2. millennium", "1. millennium BCE", "10,000 years BCE",
        "10000 years BCE", "100,000 years BCE", "2 million years BCE", "20 million years CE",
        "200 million years BCE", "13 billion years BCE", ]),
    ({"datatype": "time", "options": '{"precision":9}'}, ["1994-02-08", "1994-02", "1994"]),
    ({"datatype": "time", "options": '{"precision":7}'}, ["1994-02-08", "1994"]),
    ({"datatype": "time", "options": '{"precision":14}'}, ["1994-02-08"]),
    ({"datatype": "time", "options": '{"precision":14}', "validate": "1"}, ["1994-02-08"]),
    ({"datatype": "time", "options": '{"precision":15}'}, ["1994-02-08"]),
    ({"datatype": "time", "options": '{"precision":"day"}'}, ["1994-02-08"]),
    ({"datatype": "time", "options": json.dumps({"calendar": JULIAN})}, ["1994-02-08", "1994"]),
    ({"datatype": "time", "options": '{"calendar":"Julian"}'}, ["1994-02-08"]),
    ({"datatype": "time", "options": '{"lang":"de"}'},
     ["8. Februar 1994", "Februar 1994", "8 February 1994", "8.2.1994", "44 v. Chr."]),
    ({"datatype": "time", "options": '{"lang":"fr"}'}, ["8 février 1994", "1er mars 1994", "44 av. J.-C."]),
    ({"datatype": "time", "validate": "1"},
     ["1994-02-08", "1994", "1994-02-30", "2 million BC", "99999", "foo"]),
    ({"datatype": "quantity"}, [
        "12", "+12", "-12", "−12", "12.5", "012", "0", "-0", "+0.0", ".5", "5.", "1,234", "1,234.5",
        "1,23", "12,5", "1 234", "1.234,5", "1e3", "1.5e3", "1.5e-3", "1.5E3", "1.5x10^3", "12+-0.5",
        "12±0.5", "12 ± 0.5", "12+/-0.5", "12.5+-1", "12+-0", "12!", "12~", "12.5~", "1200~", "12?",
        "12 kg", "12kg", "10%", "1.5(3)", "12.0", "12.50", " 12 ", "twelve", "--12", "1e", "1e3+-10",
        "100+-10%", "12+-", "0.000001", "123456789012345678901234567890", ]),
    ({"datatype": "quantity", "options": '{"unit":"http://www.wikidata.org/entity/Q11573"}'}, ["12", "12 kg"]),
    ({"datatype": "quantity", "options": '{"unit":"Q11573"}'}, ["12"]),
    ({"datatype": "quantity", "options": '{"unit":"Q11573"}', "validate": "1"}, ["12"]),
    ({"datatype": "quantity", "options": '{"lang":"de"}'}, ["1.234,5", "1,234.5", "12,5"]),
    ({"datatype": "quantity", "validate": "1"}, ["12", "x"]),
    ({"datatype": "globe-coordinate"}, [
        "45.5, -122.6", "45.5 -122.6", "45.5,-122.6", "45, -122", "45.50, -122.60", "45.5° N, 122.6° W",
        "45.5 N, 122.6 W", "45.5N 122.6W", "N45.5 W122.6", "45° 30' N, 122° 36' W", "45°30'N 122°36'W",
        "45°30′00″N 122°36′00″W", "45° 30' 15\" N, 122° 36' 20\" W", "45° 30' 15.5\" N, 122° 36' 20.25\" W",
        "45° 30.5' N, 122° 36.25' W", "45 30 15 N, 122 36 20 W", "S 45, E 122", "95, 0", "0, 200", "0, 0",
        "-45.5, 122.6", "45.5; -122.6", "45.5/-122.6", "45.123456, -122.654321", "45", "foo",
        "0, 361", "90, 180", "90.1, 0", "45° 30' -122° 36'", "122.6 W, 45.5 N", ]),
    ({"datatype": "globe-coordinate", "options": '{"precision":0.1}'}, ["45.123, -122.654"]),
    ({"datatype": "globe-coordinate", "options": '{"globe":"http://www.wikidata.org/entity/Q405"}'}, ["1.5, 2.5"]),
    ({"datatype": "globe-coordinate", "validate": "1"}, ["45.5, -122.6", "0, 200", "95, 0"]),
    ({"datatype": "monolingualtext"}, ["Hallo"]),
    ({"datatype": "monolingualtext", "options": '{"valuelang":"de"}'}, ["Hallo", " Hallo "]),
    ({"datatype": "monolingualtext", "options": '{"valuelang":"xx-nope"}'}, ["Hallo"]),
    ({"datatype": "monolingualtext", "options": '{"valuelang":"xx-nope"}', "validate": "1"}, ["Hallo"]),
    ({"datatype": "string"}, ["foo", " foo ", "a  b", "a\tb"]),
    ({"datatype": "string", "validate": "1"}, ["foo", " foo ", "x" * 1501]),
    ({"datatype": "external-id"}, ["foo", " foo "]),
    ({"datatype": "url"}, ["https://example.org/", "example.org", " https://example.org/a b "]),
    ({"datatype": "url", "validate": "1"},
     ["https://example.org/", "example.org", "https://example.org/a b", "javascript:alert(1)", "mailto:a@example.org"]),
    ({"datatype": "commonsMedia"}, ["Example.jpg", "File:Example.jpg"]),
    ({"datatype": "commonsMedia", "validate": "1"},
     ["Example.jpg", "File:Example.jpg", "No such file 9f8e7d.jpg", "no extension"]),
    ({"datatype": "wikibase-item"}, ["Q42", "q42", " Q42 ", "P31", "L1", "42", "Douglas Adams",
                                    "http://www.wikidata.org/entity/Q42"]),
    ({"datatype": "wikibase-item", "validate": "1"}, ["Q42", "P31", "Q999999999999"]),
    ({"datatype": "wikibase-item", "validate": "1"}, ["Q2000000000"]),
    ({"datatype": "url", "validate": "1"},
     ["http://", "ftp://example.org/", "//example.org/", "urn:isbn:0451450523", "https://example.org/[a]",
      "HTTPS://example.org/", "tel:+1", "https://example.org/é"]),
    ({"datatype": "commonsMedia", "validate": "1"}, ["a/b.jpg", "Example.nope", "Exam#ple.jpg", ".jpg"]),
    ({"datatype": "quantity", "options": '{"unit":"http://www.wikidata.org/entity/Q11573"}', "validate": "1"}, ["12"]),
    ({"datatype": "quantity", "options": '{"unit":"http://example.org/Q1"}', "validate": "1"}, ["12"]),
    ({"datatype": "time", "validate": "1", "formatversion": "1"}, ["1994", "x"]),
    ({"datatype": "url", "validate": "1", "formatversion": "1"}, ["example.org"]),
    ({"datatype": "wikibase-property"}, ["P31", "p31", "Q42"]),
    ({"datatype": "math"}, ["x^2"]),
    ({"datatype": "nonsense"}, ["x"]),
    ({"parser": "time"}, ["1994"]),
    ({"parser": "globecoordinate"}, ["1, 2"]),
    ({"parser": "wikibase-entityid"}, ["Q42", "x"]),
    ({"parser": "null"}, ["x"]),
    ({"property": "P569"}, ["1952-03-11"]),
    ({"property": "P569", "validate": "1"}, ["1952-03-11", "x"]),
    ({"property": "P999999"}, ["x"]),
    ({"property": "Q42"}, ["x"]),
    ({"property": "x"}, ["x"]),
    ({"property": "P569", "datatype": "time"}, ["1952"]),
    ({"datatype": "time", "parser": "string"}, ["1952"]),
    ({}, ["x"]),
    ({"datatype": "time", "options": "{"}, ["1952"]),
    ({"datatype": "time", "options": "3"}, ["1952"]),
    # One empty value fails the request it is in, whatever the others are.
    ({"datatype": "string"}, ["foo", "", "bar"]),
    ({"datatype": "string"}, [""]),
    ({"datatype": "string"}, None),
]

TIME = lambda t, p, cal=GREGORIAN: {"type": "time", "value": {
    "time": t, "timezone": 0, "before": 0, "after": 0, "precision": p, "calendarmodel": cal}}
QTY = lambda a, unit="1", **b: {"type": "quantity", "value": {"amount": a, "unit": unit, **b}}
GEO = lambda lat, lon, p, globe=EARTH: {"type": "globecoordinate", "value": {
    "latitude": lat, "longitude": lon, "precision": p, "globe": globe}}
STR = lambda s: {"type": "string", "value": s}
MONO = lambda code: {"type": "monolingualtext", "value": {"text": "x", "language": code}}
ENT = lambda t, i: {"type": "wikibase-entityid", "value": {"entity-type": t, "id": i}}
PLAIN, HTML, VERBOSE, WIKI = ("text/plain", "text/html", "text/html; disposition=verbose", "text/x-wiki")

# (data value, parameters beside it, formats)
FORMAT = [
    (STR("hello <b> [[x]] & '''y'''"), {}, [PLAIN, HTML, WIKI]),
    (STR("http://acme.org"), {"datatype": "url"}, [PLAIN, HTML, WIKI]),
    (STR("Example.jpg"), {"datatype": "commonsMedia"}, [PLAIN, HTML, WIKI]),
    (STR("113230702"), {"property": "P214"}, [PLAIN, HTML, WIKI]),
    (STR("abc"), {"datatype": "external-id"}, [HTML]),
    (STR("Data:Example.map"), {"datatype": "geo-shape"}, [HTML, WIKI]),
    (ENT("item", "Q42"), {"datatype": "wikibase-item"}, [PLAIN, HTML, WIKI]),
    (ENT("item", "Q42"), {}, [PLAIN]),
    (ENT("item", "Q42"), {"options": '{"lang":"ja"}'}, [PLAIN, HTML]),
    (ENT("item", "Q999999999999"), {}, [PLAIN, HTML, WIKI]),
    (ENT("item", "Q2000000000"), {}, [PLAIN, HTML, WIKI]),
    (ENT("property", "P31"), {}, [HTML]),
    (TIME("+1879-03-14T00:00:00Z", 11), {}, [PLAIN, HTML, VERBOSE, WIKI]),
    (TIME("+1879-03-14T00:00:00Z", 11), {"options": '{"showcalendar":"auto"}'}, [PLAIN]),
    (TIME("+1879-03-14T00:00:00Z", 11), {"options": '{"showcalendar":true}'}, [PLAIN]),
    (TIME("+1879-03-14T00:00:00Z", 11), {"options": '{"lang":"de"}'}, [PLAIN]),
    (TIME("+1879-03-14T00:00:00Z", 11, JULIAN), {}, [PLAIN, HTML]),
    (TIME("+1500-03-14T00:00:00Z", 11), {}, [PLAIN, HTML]),
    (TIME("+1500-03-14T00:00:00Z", 11, JULIAN), {}, [PLAIN]),
    (TIME("+1879-03-00T00:00:00Z", 10), {}, [PLAIN]),
    (TIME("+1879-00-00T00:00:00Z", 9), {}, [PLAIN]),
    (TIME("-0044-03-15T00:00:00Z", 11, JULIAN), {}, [PLAIN]),
    (TIME("-0044-00-00T00:00:00Z", 9, JULIAN), {}, [PLAIN]),
    (TIME("+1980-00-00T00:00:00Z", 8), {}, [PLAIN]),
    (TIME("+1987-00-00T00:00:00Z", 8), {}, [PLAIN]),
    (TIME("-0044-00-00T00:00:00Z", 8, JULIAN), {}, [PLAIN]),
    (TIME("+1850-00-00T00:00:00Z", 7), {}, [PLAIN]),
    (TIME("+1900-00-00T00:00:00Z", 7), {}, [PLAIN]),
    (TIME("+1901-00-00T00:00:00Z", 7), {}, [PLAIN]),
    (TIME("-0044-00-00T00:00:00Z", 7, JULIAN), {}, [PLAIN]),
    (TIME("+1850-00-00T00:00:00Z", 6), {}, [PLAIN]),
    (TIME("-0044-00-00T00:00:00Z", 6, JULIAN), {}, [PLAIN]),
    (TIME("-10000-00-00T00:00:00Z", 5, JULIAN), {}, [PLAIN]),
    (TIME("-100000-00-00T00:00:00Z", 4, JULIAN), {}, [PLAIN]),
    (TIME("-2000000-00-00T00:00:00Z", 3, JULIAN), {}, [PLAIN]),
    (TIME("-13000000000-00-00T00:00:00Z", 0, JULIAN), {}, [PLAIN]),
    (TIME("+20000-00-00T00:00:00Z", 5), {}, [PLAIN]),
    (TIME("+1879-03-14T12:30:00Z", 13), {}, [PLAIN]),
    (QTY("+1234567.50"), {}, [PLAIN, HTML, VERBOSE]),
    (QTY("-12"), {}, [PLAIN]),
    (QTY("+1234.5", upperBound="+1235.0", lowerBound="+1234.0"), {}, [PLAIN, HTML, VERBOSE]),
    (QTY("+10", upperBound="+12", lowerBound="+9"), {}, [PLAIN, HTML]),
    (QTY("+10", upperBound="+10", lowerBound="+10"), {}, [PLAIN]),
    (QTY("+12.345", upperBound="+12.845", lowerBound="+11.845"), {}, [PLAIN]),
    (QTY("+12", "http://www.wikidata.org/entity/Q11573"), {}, [PLAIN, HTML, WIKI]),
    (QTY("+12", "http://www.wikidata.org/entity/Q11573"), {"options": '{"lang":"de"}'}, [PLAIN]),
    (QTY("+1234.5"), {"options": '{"lang":"de"}'}, [PLAIN]),
    (QTY("+0.000001"), {}, [PLAIN]),
    (GEO(45.5, -122.6, 0.1), {}, [PLAIN, HTML, WIKI]),
    (GEO(45.5, -122.6, 1), {}, [PLAIN]),
    (GEO(45.51234, -122.61234, 1 / 3600), {}, [PLAIN]),
    (GEO(45.51234, -122.61234, 1 / 60), {}, [PLAIN]),
    (GEO(45.51234, -122.61234, 0.0001), {}, [PLAIN]),
    (GEO(45.51234, -122.61234, 0.000001), {}, [PLAIN]),
    (GEO(45.51234, -122.61234, None), {}, [PLAIN]),
    (GEO(0, 0, 1), {}, [PLAIN]),
    ({"type": "monolingualtext", "value": {"text": "Hallo <i>", "language": "de"}}, {}, [PLAIN, HTML, VERBOSE, WIKI]),
    *((MONO(code), {}, [HTML]) for code in ("en-gb", "mul", "zxx", "mis", "und", "tpv", "xx-nope")),
    (MONO("de"), {"options": '{"lang":"de"}'}, [HTML]),
    ({"type": "string", "value": 5}, {}, [PLAIN]),
    ({"type": "nonsense", "value": "x"}, {}, [PLAIN]),
    ({"value": "x"}, {}, [PLAIN]),
    ("{", {}, [PLAIN]),
    (STR("x"), {"datatype": "time"}, [PLAIN]),
    (STR("x"), {"property": "P999999"}, [PLAIN]),
    (STR("x"), {"property": "P569"}, [PLAIN, HTML, WIKI]),
    (STR("x"), {"property": "P999999"}, [HTML]),
    (STR("x"), {"property": "Q42"}, [PLAIN]),
    (STR("a b/c"), {"property": "P214"}, [HTML, WIKI]),
    (STR("Data:Example.tab"), {"datatype": "tabular-data"}, [HTML]),
    (TIME("+1879-03-14T12:30:00Z", 13), {}, [HTML]),
    (TIME("+1980-00-00T00:00:00Z", 9), {}, [HTML]),
    (TIME("+1582-01-01T00:00:00Z", 11, JULIAN), {}, [HTML]),
    (TIME("+1990-01-01T00:00:00Z", 11), {}, [HTML]),
    (TIME("+1990-01-01T00:00:00Z", 11, JULIAN), {}, [HTML]),
    (TIME("+1990-01-01T00:00:00Z", 11), {"options": '{"showcalendar":"auto"}'}, [PLAIN]),
    (TIME("+1000-00-00T00:00:00Z", 9, JULIAN), {}, [HTML]),
    (TIME("+1700-00-00T00:00:00Z", 9), {}, [HTML]),
    (TIME("-0044-00-00T00:00:00Z", 9, JULIAN), {}, [HTML]),
    (TIME("-0044-00-00T00:00:00Z", 9), {}, [HTML]),
    (STR("x"), {"property": "P214", "datatype": "string"}, [PLAIN]),
    (STR("x"), {"options": "{"}, [PLAIN]),
]


def cases():
    for params, values in PARSE:
        p = {"action": "wbparsevalue", **params}
        if values is not None:
            p["values"] = "|".join(values)
        yield p
    for value, params, formats in FORMAT:
        text = value if isinstance(value, str) else json.dumps(value)
        for f in formats:
            yield {"action": "wbformatvalue", "datavalue": text, "generate": f, **params}


def ask(params):
    data = urllib.parse.urlencode({"format": "json", "formatversion": "2", "maxlag": "5", **params}).encode()
    for attempt in range(6):
        req = urllib.request.Request(API, data=data, headers={"User-Agent": "wikibase-value-capture/1.0"})
        try:
            with urllib.request.urlopen(req, timeout=60) as r:
                body = json.load(r)
            if body.get("error", {}).get("code") != "maxlag":
                body.pop("servedby", None)
                return body
            wait = 10
        except urllib.error.HTTPError as e:
            if e.code not in (429, 502, 503):
                raise
            wait = int(e.headers.get("Retry-After") or 0) or 15 * (attempt + 1)
        print(f"  waiting {wait} s", file=sys.stderr)
        time.sleep(wait)
    raise SystemExit("Wikidata kept refusing; run it again later to go on from here")


def main():
    out = pathlib.Path(sys.argv[1])
    held = json.loads(out.read_text()) if out.exists() else []
    known = {json.dumps(c["request"], sort_keys=True): c for c in held}
    kept = []
    todo = list(cases())
    for i, params in enumerate(todo):
        key = json.dumps(params, sort_keys=True)
        if key not in known:
            known[key] = {"request": params, "response": ask(params)}
            print(f"{i + 1}/{len(todo)}", file=sys.stderr)
            time.sleep(PAUSE)
        kept.append(known[key])
        # What is held and not reached yet stays in the file, so a run that stops loses none.
        later = [known[k] for p in todo[i + 1:] if (k := json.dumps(p, sort_keys=True)) in known]
        out.write_text(json.dumps(kept + later, indent=1, ensure_ascii=False) + "\n")


if __name__ == "__main__":
    main()
