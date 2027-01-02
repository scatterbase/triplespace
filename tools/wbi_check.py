#!/usr/bin/env python3
"""Exercise a Triplespace tenant with WikibaseIntegrator (WBI), the client most Wikibase bots use.

    pip install wikibaseintegrator
    tools/wbi_check.py --login "James bot@test" --secret "$SECRET" [--api http://127.0.0.1:8080] \\
        [--item Q1] [--item-floor 250000] [--property-floor 44] [--create-properties] [--no-write]

Test plan 1.4: every step goes through WBI's own API (entities, datatypes, `wbi_helpers`,
its exceptions), never a request of the script's own, so a step that passes is one a WBI user
can take. Every step runs on its own and reports PASS, FAIL (with the exception), INFO or
SKIP; the exit status is the number of failures. Writes are permanent on the tenant;
--no-write skips them.

What is exercised:
  login     bot-password login (lgname `name@label`), userinfo and rights through WBI's session
  read      item.get(): WBI's own JSON of the item equals the server's; property.get() and
            its datatype for the datatypes of compat_values.py
  search    wbi_helpers.search_entities by the item's label
  write     a label, description and alias written with baserevid; an item write and
            wbi_helpers.remove_claims against a stale baserevid, both refused with
            `editconflict`; a statement of every datatype in compat_values.py, one with a
            qualifier and a reference, each datavalue compared with what the server answers
            and read back through WBI, then all removed through WBI; a new item above the
            counter floor; with --create-properties, a property of each datatype the tenant
            lacks and a new property, above the property floor

WBI's `write()` sends no baserevid unless it is given one (`item.write(baserevid=...)`), so a
WBI bot that does not pass it has no edit-conflict protection; the steps here pass it, as a
careful WBI user does, and one INFO line records the default.
"""

import argparse
import os
import sys
import time
import traceback

import compat_values as cv


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--api", default="http://127.0.0.1:8080")
    ap.add_argument("--login", required=True, metavar="NAME@LABEL", help="bot-password login name from `subsidiary key`")
    ap.add_argument("--secret", help="the key's secret (or set TRIPLESPACE_WBI_SECRET)")
    ap.add_argument("--item", default="Q1")
    ap.add_argument("--item-floor", type=int, default=0)
    ap.add_argument("--property-floor", type=int, default=0)
    ap.add_argument("--create-properties", action="store_true",
                    help="create a property of each datatype the tenant lacks, and one more (consumes P numbers)")
    ap.add_argument("--no-write", action="store_true")
    a = ap.parse_args()

    secret = a.secret or os.environ.get("TRIPLESPACE_WBI_SECRET")
    if not secret:
        sys.exit("no secret: --secret or TRIPLESPACE_WBI_SECRET")
    api_url = f"{a.api.rstrip('/')}/w/api.php"

    try:
        from wikibaseintegrator import WikibaseIntegrator, wbi_helpers, wbi_login
        from wikibaseintegrator import datatypes as dt
        from wikibaseintegrator.wbi_config import config as wbi_config
        from wikibaseintegrator.wbi_enums import ActionIfExists
        from wikibaseintegrator.wbi_exceptions import MWApiError, NonExistentEntityError
    except ImportError:
        sys.exit(f"wikibaseintegrator is not installed in {sys.executable} (pip install wikibaseintegrator)")

    wbi_config["MEDIAWIKI_API_URL"] = api_url
    wbi_config["USER_AGENT"] = "triplespace wbi_check (tools/wbi_check.py)"
    # A wrong answer should fail the step, not be retried for minutes.
    wbi_config["BACKOFF_MAX_TRIES"] = 2
    wbi_config["BACKOFF_MAX_VALUE"] = 1

    results = []

    def step(name, fn, skip=False, info=False):
        if skip:
            print(f"SKIP {name}")
            results.append((name, None))
            return None
        try:
            out = fn()
            print(f"{'INFO' if info else 'PASS'} {name}" + (f": {out}" if out not in (None, True) else ""))
            results.append((name, True))
            return out if out is not True else None
        except Exception as e:  # noqa: BLE001
            tb = traceback.extract_tb(e.__traceback__)[-1]
            first = (str(e).strip().splitlines() or [""])[0][:300]
            print(f"FAIL {name}: {type(e).__name__}: {first}  [{os.path.basename(tb.filename)}:{tb.lineno}]")
            results.append((name, False))
            return None

    state = {}
    stamp = time.strftime("%Y%m%d-%H%M%S")

    # --- login ------------------------------------------------------------------------
    def login():
        lg = wbi_login.Login(user=a.login, password=secret, mediawiki_api_url=api_url)
        ui = wbi_helpers.mediawiki_api_call_helper(
            data={"action": "query", "meta": "userinfo", "uiprop": "groups|rights"},
            login=lg, allow_anonymous=False)["query"]["userinfo"]
        if "anon" in ui:
            raise RuntimeError("userinfo through WBI's session is anonymous")
        if "edit" not in ui.get("rights", []):
            raise RuntimeError(f"{ui.get('name')!r} lacks 'edit': {ui.get('rights')}")
        state["login"] = lg
        return f"as {ui.get('name')!r}, groups {ui.get('groups')}"
    step("login: bot password, userinfo through WBI's session", login)
    logged_in = "login" in state
    wbi = WikibaseIntegrator(login=state.get("login"))

    # --- read -------------------------------------------------------------------------
    def read():
        item = wbi.item.get(entity_id=a.item)
        state["item"] = item
        mine, theirs = item.get_json(), cv.entity(a.api, a.item)
        diffs = []
        for k in ("labels", "descriptions", "aliases", "claims", "sitelinks"):
            diffs += cv.json_diff(mine.get(k) or {}, theirs.get(k) or {}, k)
        # A snak's hash is output only: WBI keeps the qualifiers' and references' but leaves
        # the mainsnak's out of its JSON, as it would out of a write.
        diffs = [d for d in diffs if not (d.split(":")[0].endswith("/mainsnak/hash") and ": missing vs" in d)]
        if diffs:
            raise RuntimeError(f"WBI's JSON differs from the server's (WBI vs server) at {len(diffs)} "
                               f"places: {'; '.join(diffs[:6])}")
        untyped = [c.id for cs in item.claims.claims.values() for c in cs if not c.mainsnak.datatype]
        if untyped:
            raise RuntimeError(f"mainsnaks without datatype: {untyped[:5]}")
        n = sum(len(cs) for cs in item.claims.claims.values())
        return f"{len(item.labels.values)} labels, {n} claims, lastrevid {item.lastrevid}; WBI's JSON equals the server's"
    step(f"read: item.get({a.item}) and its JSON through WBI", read)

    def get_claims():
        claims = state["item"].claims.claims
        prop = max(claims, key=lambda p: len(claims[p]), default=None)
        if prop is None:
            raise RuntimeError(f"{a.item} has no statement to ask for")
        fresh = wbi.item.new()
        fresh.id = a.item
        got = fresh.get_claims(property=prop).claims.claims
        want, mine = ({p: sorted(c.id for c in cs) for p, cs in m.items()}
                      for m in ({prop: claims[prop]}, got))
        if mine != want:
            raise RuntimeError(f"wbgetclaims gives {mine}, item.get() {want}")
        return f"{len(want[prop])} statements of {prop}"
    def parse_values():
        good, bad = wbi_helpers.parse_value(["12±0.5", "twelve"], datatype="quantity", validate=True)
        want = {"amount": "+12", "unit": "1", "upperBound": "+12.5", "lowerBound": "+11.5"}
        if good.get("value") != want or "valid" not in good:
            raise RuntimeError(f"parse_value gives {good}")
        if "error" not in bad or bad["messages"][0]["name"] != "wikibase-parse-error-quantity":
            raise RuntimeError(f"parse_value of a word gives {bad}")
        return "12±0.5 is read and valid; 'twelve' is an error beside it"
    step("read: wbi_helpers.parse_value, with validate", parse_values)

    step("read: wbgetclaims for one property, through WBI's item.get_claims", get_claims,
         skip="item" not in state)

    def find_properties():
        def datatype_of(pid):
            try:
                d = wbi.property.get(entity_id=pid).datatype
                return getattr(d, "value", d)
            except NonExistentEntityError:
                return None
        state["props"] = cv.find_properties(datatype_of)
        lacking = [d for d in cv.DATATYPES if d not in state["props"]]
        return f"{state['props']}" + (f"; none of {lacking}" if lacking else "")
    step("read: property.get() and its datatype, one property per datatype", find_properties)
    props = state.get("props", {})

    def search():
        item = state["item"]
        labels = item.labels.values
        lang = "en" if "en" in labels else next(iter(labels))
        label = labels[lang].value
        ids = wbi_helpers.search_entities(label, language=lang, search_type="item", max_results=10)
        if a.item not in ids:
            raise RuntimeError(f"{a.item} not in {ids} for {label!r} ({lang})")
        return f"{label!r} ({lang}) -> {ids}"
    step("search: wbi_helpers.search_entities by the item's label", search, skip="item" not in state)

    # --- write ------------------------------------------------------------------------
    skip_w = a.no_write or not logged_in or "item" not in state

    def terms():
        item = wbi.item.get(entity_id=a.item)
        before = item.lastrevid
        item.labels.set(language="fr", value=f"wbi {stamp}")
        item.descriptions.set(language="fr", value=f"wbi description {stamp}")
        item.aliases.set(language="fr", values=[f"wbi alias {stamp}"], action_if_exists=ActionIfExists.APPEND_OR_REPLACE)
        item.write(summary="wbi_check: terms", baserevid=before)
        got = wbi.item.get(entity_id=a.item)
        if got.labels.get("fr").value != f"wbi {stamp}":
            raise RuntimeError(f"fr label is {got.labels.get('fr')}")
        if got.descriptions.get("fr").value != f"wbi description {stamp}":
            raise RuntimeError(f"fr description is {got.descriptions.get('fr')}")
        if f"wbi alias {stamp}" not in [x.value for x in got.aliases.get("fr") or []]:
            raise RuntimeError(f"fr alias missing: {got.aliases.get('fr')}")
        if not got.lastrevid > before:
            raise RuntimeError(f"lastrevid did not advance ({before} -> {got.lastrevid})")
        state["rev_before_terms"] = before
        return f"revision {before} -> {got.lastrevid}"
    step("write: label, description and alias (fr) with baserevid", terms, skip=skip_w)

    step("info: item.write() sends no baserevid unless given one",
         lambda: "WBI's default has no edit-conflict protection; pass baserevid=item.lastrevid",
         skip=skip_w, info=True)

    def expect_conflict(fn):
        try:
            fn()
        except MWApiError as e:
            if e.code == "editconflict":
                return "refused with editconflict"
            raise
        raise RuntimeError("accepted against a stale baserevid")

    def stale_write():
        stale = state["rev_before_terms"]
        item = wbi.item.get(entity_id=a.item)
        item.labels.set(language="fr", value=f"wbi stale {stamp}")
        out = expect_conflict(lambda: item.write(summary="wbi_check: must fail", baserevid=stale))
        if wbi.item.get(entity_id=a.item).labels.get("fr").value != f"wbi {stamp}":
            raise RuntimeError("the refused write changed the label")
        return out
    step("write: item.write() with a stale baserevid is refused", stale_write,
         skip=skip_w or "rev_before_terms" not in state)

    def create_property(datatype, label):
        p = wbi.property.new(datatype=datatype)
        p.labels.set(language="en", value=label)
        p = p.write(summary="wbi_check: new property")
        n = int(p.id[1:])
        if n <= a.property_floor:
            raise RuntimeError(f"{p.id} is not above the property floor {a.property_floor}")
        return p.id

    def missing_properties():
        made = {}
        for d in cv.DATATYPES:
            if d not in props:
                made[d] = props[d] = create_property(d, f"wbi {d} {stamp}")
        return f"created {made}" if made else "none lacking"
    step("write: a property of each datatype the tenant lacks", missing_properties,
         skip=skip_w or not a.create_properties or "props" not in state)

    def value(d, pid, **kw):
        t = lambda: cv.text(stamp, d)  # noqa: E731
        return {
            "string": lambda: dt.String(value=t(), prop_nr=pid, **kw),
            "external-id": lambda: dt.ExternalID(value=t(), prop_nr=pid, **kw),
            "url": lambda: dt.URL(value=t(), prop_nr=pid, **kw),
            "wikibase-item": lambda: dt.Item(value=a.item, prop_nr=pid, **kw),
            "monolingualtext": lambda: dt.MonolingualText(text=t(), language=cv.LANGUAGE, prop_nr=pid, **kw),
            "time": lambda: dt.Time(time=cv.TIME, precision=11, prop_nr=pid, **kw),
            "quantity": lambda: dt.Quantity(amount=cv.QUANTITY, prop_nr=pid, **kw),
            "globe-coordinate": lambda: dt.GlobeCoordinate(latitude=cv.LATITUDE, longitude=cv.LONGITUDE,
                                                           precision=cv.COORD_PRECISION, prop_nr=pid, **kw),
        }[d]()

    def statements():
        item = wbi.item.get(entity_id=a.item)
        before_json = cv.entity(a.api, a.item)
        sent = {}
        for d in cv.DATATYPES:
            if d not in props:
                continue
            kw = {}
            if d == "string":
                # One statement carries a qualifier and a reference of other datatypes.
                if "time" in props:
                    kw["qualifiers"] = [value("time", props["time"])]
                if "url" in props:
                    kw["references"] = [[value("url", props["url"])]]
            claim = value(d, props[d], **kw)
            sent[d] = claim.get_json()
            item.claims.add(claim, action_if_exists=ActionIfExists.FORCE_APPEND)
        item.write(summary="wbi_check: a statement of every datatype", baserevid=before_json["lastrevid"])
        after_json = cv.entity(a.api, a.item)
        added = cv.new_claims(before_json, after_json)
        reread = wbi.item.get(entity_id=a.item)
        problems = []
        for d, s in sent.items():
            got = added.get(props[d])
            if not got:
                problems.append(f"{d}: no new statement on {props[d]}")
                continue
            if got["mainsnak"].get("datatype") != d:
                problems.append(f"{d}: datatype {got['mainsnak'].get('datatype')!r}")
            diff = cv.compare(s["mainsnak"]["datavalue"], got["mainsnak"].get("datavalue"))
            if diff:
                problems.append(f"{d}: {diff}")
            mine = next((c for c in reread.claims.get(props[d]) if c.id == got["id"]), None)
            if mine is None:
                problems.append(f"{d}: WBI does not read back {got['id']}")
            elif mine.mainsnak.datavalue != got["mainsnak"].get("datavalue"):
                problems.append(f"{d}: WBI reads {mine.mainsnak.datavalue}, server has {got['mainsnak'].get('datavalue')}")
            if d == "string":
                for q in s.get("qualifiers", {}).values():
                    qd = q[0]["datavalue"]
                    gq = [x.get("datavalue") for x in got.get("qualifiers", {}).get(q[0]["property"], [])]
                    if gq != [qd]:
                        problems.append(f"string qualifier: sent {qd}, got {gq}")
                for r in s.get("references", []):
                    rs = next(iter(r["snaks"].values()))[0]
                    gr = [x["snaks"].get(rs["property"], [{}])[0].get("datavalue") for x in got.get("references", [])]
                    if gr != [rs["datavalue"]]:
                        problems.append(f"string reference: sent {rs['datavalue']}, got {gr}")
        state["added"] = {d: added[props[d]]["id"] for d in sent if props[d] in added}
        state["rev_before_statements"] = before_json["lastrevid"]
        if problems:
            raise RuntimeError("; ".join(problems))
        return f"{len(sent)} datatypes: {', '.join(sent)}; each datavalue as sent, and read back through WBI"
    step("write: a statement of every datatype, one with a qualifier and a reference", statements,
         skip=skip_w or not props)

    def stale_remove():
        claim = next(iter(state["added"].values()))
        out = expect_conflict(lambda: wbi_helpers.remove_claims(
            claim, baserevid=state["rev_before_statements"], login=state["login"]))
        if not any(c["id"] == claim for cs in cv.entity(a.api, a.item).get("claims", {}).values() for c in cs):
            raise RuntimeError("the refused removal removed the statement")
        return out
    step("write: wbi_helpers.remove_claims with a stale baserevid is refused", stale_remove,
         skip=skip_w or not state.get("added"))

    def remove_all():
        item = wbi.item.get(entity_id=a.item)
        ids = set(state["added"].values())
        for cs in item.claims.claims.values():
            for c in cs:
                if c.id in ids:
                    c.remove()
        item.write(summary="wbi_check: remove statements", baserevid=item.lastrevid)
        left = [c.id for c in wbi.item.get(entity_id=a.item).claims if c.id in ids]
        if left:
            raise RuntimeError(f"still present: {left}")
        return f"{len(ids)} removed"
    step("write: remove those statements (claim.remove() + write)", remove_all,
         skip=skip_w or not state.get("added"))

    def new_item():
        new = wbi.item.new()
        new.labels.set(language="en", value=f"wbi item {stamp}")
        new.descriptions.set(language="en", value="created by tools/wbi_check.py; safe to delete")
        new = new.write(summary="wbi_check: new item")
        n = int(new.id[1:])
        if n <= a.item_floor:
            raise RuntimeError(f"{new.id} is not above the floor {a.item_floor}")
        if wbi.item.get(entity_id=new.id).labels.get("en").value != f"wbi item {stamp}":
            raise RuntimeError(f"{new.id} not read back")
        return f"{new.id}" + (f" (floor {a.item_floor})" if a.item_floor else "")
    step("write: new item above the counter floor", new_item, skip=skip_w)

    def sitelink():
        title = f"Wbi item {stamp}"
        new = wbi.item.new()
        new.labels.set(language="en", value=f"wbi linked item {stamp}")
        new.sitelinks.set(site="enwiki", title=title)
        new = new.write(summary="wbi_check: new item with a sitelink")
        if wbi.item.get(entity_id=new.id).sitelinks.get("enwiki").title != title:
            raise RuntimeError(f"{new.id}'s sitelink is not read back")
        found = wbi_helpers.mediawiki_api_call_helper(
            data={"action": "wbgetentities", "sites": "enwiki", "titles": title, "props": "info"},
            allow_anonymous=True)["entities"]
        if list(found) != [new.id]:
            raise RuntimeError(f"enwiki:{title} is on {list(found)}, not {new.id}")
        return f"{new.id} has enwiki:{title}, and is found by it"
    step("write: new item with a sitelink, found by site and title", sitelink, skip=skip_w)

    def merged():
        def made(word):
            new = wbi.item.new()
            new.labels.set(language="en", value=f"wbi {word} {stamp}")
            return new.write(summary="wbi_check: new item to merge").id
        source, target = made("merged"), made("merge target")
        out = wbi_helpers.merge_items(from_id=source, to_id=target, login=state["login"])
        if out.get("redirected") != 1 or out["to"]["id"] != target:
            raise RuntimeError(f"{source} into {target}: {out}")
        item = wbi.item.get(entity_id=source)
        aliases = [alias.value for alias in item.aliases.get("en") or []]
        if item.id != target or aliases != [f"wbi merged {stamp}"]:
            raise RuntimeError(f"{source} is read as {item.id}, with the aliases {aliases}")
        return f"{source} merged into {target}, and read as it"
    step("write: wbi_helpers.merge_items", merged, skip=skip_w)

    step("write: new property above the counter floor",
         lambda: create_property("string", f"wbi property {stamp}")
         + (f" (floor {a.property_floor})" if a.property_floor else ""),
         skip=skip_w or not a.create_properties)

    failures = sum(1 for _, ok in results if ok is False)
    passed = sum(1 for _, ok in results if ok is True)
    skipped = sum(1 for _, ok in results if ok is None)
    try:
        from importlib.metadata import version
        v = version("wikibaseintegrator")
    except Exception:  # noqa: BLE001
        v = "?"
    print(f"\n{passed} passed/info, {failures} failed, {skipped} skipped  (wikibaseintegrator {v})")
    sys.exit(failures)


if __name__ == "__main__":
    main()
