#!/usr/bin/env python3
"""Exercise a Triplespace tenant with Pywikibot, the client most Wikibase operators use.

    pip install pywikibot
    tools/pwb_check.py --login "James bot@test" --secret "$SECRET" [--api http://127.0.0.1:8080] \\
        [--item Q1] [--property P3] [--item-floor 250000] [--no-write]

Test plan 1.4 (optional item): "point Pywikibot at the server and record where it breaks".
Every step runs on its own and reports PASS, FAIL (with the exception) or SKIP, so one
failure does not hide the next; the exit status is the number of failures. Pywikibot is
configured in-process (no user-config.py, no pwb wrapper): a WikibaseFamily is written
to a temporary directory and registered, the bot password goes into a temporary
password file, throttling is off and retries are few so a wrong answer fails fast. The
"user-config.py cannot be loaded" lines Pywikibot prints at import are expected: the
same settings are made in code right after. Pywikibot's on-disk API cache is kept in the
temporary directory too, so each run sees the server as it is now, not as it was.

What is exercised, roughly in the order Pywikibot itself needs it:
  site      siteinfo, version parsing, paraminfo, the data repository, concept base URI
  login     bot-password login (lgname `name@label`), userinfo, rights
  read      ItemPage.get(), labels, claims (with datatype), latest_revision_id
  property  PropertyPage.get() and its datatype
  search    site.search_entities by label
  write     editLabels, addClaim, addQualifier, removeQualifier, addSources, removeSources,
            removeClaims, a statement of every datatype of compat_values.py (with
            --create-properties, a property of each the tenant lacks, through
            PropertyPage), each datavalue compared with what the server answers and read
            back as the value Pywikibot built, a new item above the counter floor,
            and an edit against a stale baserevid, which must be refused
  pages     Page.save, action=compare, a stale save refused, action=parse, Page.purge,
            Page.move with its redirect, and site.rollbackpage of an edit a second account
            made (--other-login; without it the rollback step is skipped)
Writes are permanent on the tenant; --no-write skips them.
"""

import argparse
import atexit
import os
import shutil
import sys
import tempfile
import time
import traceback

import compat_values as cv

os.environ.setdefault("PYWIKIBOT_NO_USER_CONFIG", "1")

FAMILY = """\
from pywikibot import family

class Family(family.WikibaseFamily):
    name = 'triplespace'
    langs = {{'{code}': '{host}'}}

    def protocol(self, code):
        return '{protocol}'

    def scriptpath(self, code):
        return '/w'

    def interface(self, code):
        return 'DataSite'

    # WikibaseFamily defines none of these: without them WbTime and Coordinate fail with
    # "DataSite instance has no attribute 'calendarmodel'". Wikibase writes Wikidata's URIs
    # on any installation, as DefaultWikibaseFamily does.
    def calendarmodel(self, code):
        return 'http://www.wikidata.org/entity/Q1985727'

    def default_globe(self, code):
        return 'earth'

    def globes(self, code):
        return {{'earth': 'http://www.wikidata.org/entity/Q2'}}
"""


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--api", default="http://127.0.0.1:8080", help="server base URL")
    ap.add_argument("--tenant", default="librarybase", help="family code (any slug)")
    ap.add_argument("--login", required=True, metavar="NAME@LABEL", help="bot-password login name from `subsidiary key`")
    ap.add_argument("--secret", help="the key's secret (or TRIPLESPACE_WBI_SECRET)")
    ap.add_argument("--item", default="Q1")
    ap.add_argument("--property", help="a string-typed property for the claim test (default: first found)")
    ap.add_argument("--item-floor", type=int, default=0, help="a new item's number must exceed this")
    ap.add_argument("--other-login", metavar="NAME@LABEL",
                    help="a second bot-password login, whose edit the rollback step rolls back "
                         "(secret in TRIPLESPACE_OTHER_SECRET)")
    ap.add_argument("--create-properties", action="store_true",
                    help="create a property of each datatype of compat_values.py the tenant lacks")
    ap.add_argument("--no-write", action="store_true")
    a = ap.parse_args()

    secret = a.secret or os.environ.get("TRIPLESPACE_WBI_SECRET")
    if not secret:
        sys.exit("no secret: --secret or TRIPLESPACE_WBI_SECRET")
    if "@" not in a.login:
        sys.exit("--login must be name@label (a bot password)")
    user, label = a.login.split("@", 1)

    from urllib.parse import urlparse
    u = urlparse(a.api)
    host = u.netloc
    protocol = u.scheme or "http"

    # Pywikibot configuration, in-process.
    # The directory holds the bot password and is removed when the run ends.
    tmp = tempfile.mkdtemp(prefix="pwb_check_")
    atexit.register(shutil.rmtree, tmp, ignore_errors=True)
    family_path = os.path.join(tmp, "triplespace_family.py")
    with open(family_path, "w", encoding="utf-8") as f:
        f.write(FAMILY.format(code=a.tenant, host=host, protocol=protocol))
    pw_path = os.path.join(tmp, "passwords.py")
    # Owner-only from creation, never readable by others in between.
    fd = os.open(pw_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as f:
        f.write(f"({user!r}, BotPassword({label!r}, {secret!r}))\n")

    import pywikibot
    from pywikibot import config

    # Pywikibot finds `<name>_family.py` in registered folders.
    config.register_families_folder(tmp)
    # Pywikibot caches API answers on disk (paraminfo for 30 days, `meta=wikibase` for
    # 7) under base_dir, which would replay a previous run's answers against a changed
    # server. A fresh directory per run keeps every answer live.
    config.base_dir = tmp
    config.family = "triplespace"
    config.mylang = a.tenant
    config.usernames["triplespace"][a.tenant] = user
    config.password_file = pw_path
    config.put_throttle = 0
    config.max_retries = 1
    config.retry_wait = 1
    config.socket_timeout = 30
    config.user_agent_description = "tools/pwb_check.py"

    results = []

    def step(name, fn, skip=False):
        if skip:
            print(f"SKIP {name}")
            results.append((name, None))
            return None
        try:
            out = fn()
            print(f"PASS {name}" + (f": {out}" if out not in (None, True) else ""))
            results.append((name, True))
            return out if out is not True else None
        except Exception as e:  # noqa: BLE001
            tb = traceback.extract_tb(e.__traceback__)[-1]
            print(f"FAIL {name}: {type(e).__name__}: {e}  [{os.path.basename(tb.filename)}:{tb.lineno}]")
            results.append((name, False))
            return None

    state = {}
    stamp = time.strftime("%Y%m%d-%H%M%S")

    # --- site -------------------------------------------------------------------------
    def site_init():
        site = pywikibot.Site(a.tenant, "triplespace")
        state["site"] = site
        gen = site.siteinfo["general"]
        return f"{gen.get('sitename')!r}, generator {gen.get('generator')!r}, version {site.version()}"
    step("site: siteinfo and version", site_init)
    if "site" not in state:
        print("\ncannot continue without a site")
        sys.exit(1)
    site = state["site"]

    step("site: paraminfo (modules Pywikibot asks about)",
         lambda: f"{len(site._paraminfo.query_modules)} query modules known")  # noqa: SLF001
    step("site: data repository", lambda: (state.__setitem__("repo", site.data_repository()),
                                           f"{state['repo']}, concept base {state['repo'].concept_base_uri}")[1])
    repo = state.get("repo", site)
    step("site: namespaces", lambda: f"{len(site.namespaces)} namespaces; item ns {repo.item_namespace.id}, "
                                     f"property ns {repo.property_namespace.id}")

    # --- login ------------------------------------------------------------------------
    def login():
        site.login()
        if not site.logged_in():
            raise RuntimeError("site.logged_in() is False after login()")
        ui = site.userinfo
        return f"as {ui.get('name')!r}, groups {ui.get('groups')}, {len(ui.get('rights', []))} rights"
    step("login: bot password", login)
    logged_in = results[-1][1] is True
    step("login: has 'edit' right", lambda: "edit" in site.userinfo.get("rights", []) or
         (_ for _ in ()).throw(RuntimeError(f"rights: {site.userinfo.get('rights')}")), skip=not logged_in)

    # --- read -------------------------------------------------------------------------
    def read_item():
        item = pywikibot.ItemPage(repo, a.item)
        item.get()
        state["item"] = item
        n_claims = sum(len(v) for v in item.claims.values())
        untyped = [c for cs in item.claims.values() for c in cs if not getattr(c, "type", None)]
        if untyped:
            raise RuntimeError(f"{len(untyped)} claims without a datatype")
        return (f"{len(item.labels)} labels, {len(item.descriptions)} descriptions, {n_claims} claims, "
                f"revision {item.latest_revision_id}, pageid {item.pageid}")
    step(f"read: ItemPage({a.item}).get()", read_item)

    def find_property():
        if a.property:
            p = pywikibot.PropertyPage(repo, a.property)
            p.get()
            if p.type != "string":
                raise RuntimeError(f"{a.property} is {p.type!r}, not string")
            return a.property
        item = state.get("item")
        candidates = list(item.claims) if item else []
        candidates += [f"P{n}" for n in range(1, 60)]
        for pid in dict.fromkeys(candidates):
            try:
                p = pywikibot.PropertyPage(repo, pid)
                p.get()
            except Exception:  # noqa: BLE001
                continue
            if p.type == "string":
                return pid
        raise RuntimeError("no string-typed property found; pass --property")
    prop = step("read: PropertyPage.get() and a string-typed property", find_property)

    def search():
        # The item's own English label (or any label it has): the hit must include it.
        item = state["item"]
        lang, text = next(((lg, t) for lg, t in item.labels.items() if lg == "en"),
                          next(iter(item.labels.items())))
        hits = list(site.search_entities(text, lang, total=10))
        ids = [h["id"] for h in hits]
        if a.item not in ids:
            raise RuntimeError(f"{a.item} not in {ids} for {text!r} ({lang})")
        return f"{text!r} ({lang}) -> {ids}"
    step("search: search_entities by the item's label", search, skip="item" not in state)

    def parse_values():
        got = repo.parsevalue("time", ["1994-02-08", "44 BC"], {"precision": 9})
        years = [v["time"] for v in got]
        if years != ["+1994-02-08T00:00:00Z", "-0044-00-00T00:00:00Z"] or {v["precision"] for v in got} != {9}:
            raise RuntimeError(f"parsevalue gives {got}")
        try:
            repo.parsevalue("quantity", ["twelve"])
        except ValueError:
            return f"{years}; 'twelve' is no quantity"
        raise RuntimeError("'twelve' was read as a quantity")
    step("read: site.parsevalue", parse_values)

    # --- write ------------------------------------------------------------------------
    skip_w = a.no_write or not logged_in or "item" not in state
    item = state.get("item")

    def edit_label():
        text = f"pwb {stamp}"
        before = item.latest_revision_id
        item.editLabels({"de": text}, summary="pwb_check: label")
        fresh = pywikibot.ItemPage(repo, a.item)
        fresh.get()
        if fresh.labels.get("de") != text:
            raise RuntimeError(f"de label is {fresh.labels.get('de')!r}")
        state["rev_after_label"] = fresh.latest_revision_id
        state["rev_before_label"] = before
        state["label"] = text
        return f"revision {before} -> {fresh.latest_revision_id}"
    step("write: editLabels (de)", edit_label, skip=skip_w)

    def entity_compare():
        # action=compare of two entity revisions: the local graph's JSON, line by line.
        html = repo.compare(state["rev_before_label"], state["rev_after_label"])
        if "diff-addedline" not in html or state["label"] not in html:
            raise RuntimeError(f"unexpected diff: {html[:300]!r}")
        return f"{html.count('<tr>')} rows"
    step("read: action=compare of the item's revisions", entity_compare,
         skip=skip_w or "rev_after_label" not in state)

    def add_claim():
        claim = pywikibot.Claim(repo, prop)
        claim.setTarget(f"pwb {stamp}")
        item.addClaim(claim, summary="pwb_check: add claim")
        if not claim.snak:
            raise RuntimeError("claim has no GUID after addClaim")
        state["claim"] = claim
        fresh = pywikibot.ItemPage(repo, a.item)
        fresh.get()
        if not any(c.snak == claim.snak for c in fresh.claims.get(prop, [])):
            raise RuntimeError("claim not read back")
        return claim.snak
    step(f"write: addClaim on {prop}", add_claim, skip=skip_w or not prop)

    def read_claim():
        # The same item object throughout, so the later steps hold its current revision.
        item.get(force=True)
        state["claim"] = next(c for c in item.claims.get(prop, []) if c.snak == state["claim"].snak)
        return state["claim"]

    def qualifiers():
        claim = state["claim"]
        q = pywikibot.Claim(repo, prop, is_qualifier=True)
        q.setTarget(f"pwb qualifier {stamp}")
        claim.addQualifier(q, summary="pwb_check: add qualifier")
        got = read_claim().qualifiers.get(prop, [])
        if [x.getTarget() for x in got] != [f"pwb qualifier {stamp}"]:
            raise RuntimeError(f"qualifier not read back: {got}")
        if not got[0].hash:
            raise RuntimeError("the qualifier read back has no hash")
        # By its hash: changed where it stands, then removed.
        fresh = read_claim()
        changed = fresh.qualifiers[prop][0]
        changed.setTarget(f"pwb qualifier {stamp}, changed")
        repo.editQualifier(fresh, changed, summary="pwb_check: change qualifier")
        got = read_claim().qualifiers.get(prop, [])
        if [x.getTarget() for x in got] != [f"pwb qualifier {stamp}, changed"]:
            raise RuntimeError(f"qualifier not changed in place: {[x.getTarget() for x in got]}")
        fresh = read_claim()
        fresh.removeQualifier(fresh.qualifiers[prop][0], summary="pwb_check: remove qualifier")
        if read_claim().qualifiers:
            raise RuntimeError("qualifier still present")
        return "added, changed by its hash, removed"
    step("write: addQualifier, editQualifier by hash, removeQualifier", qualifiers,
         skip=skip_w or "claim" not in state)

    def sources():
        claim = read_claim()
        src = pywikibot.Claim(repo, prop, is_reference=True)
        src.setTarget(f"pwb source {stamp}")
        claim.addSources([src], summary="pwb_check: add source")
        got = read_claim().sources
        if len(got) != 1 or got[0][prop][0].getTarget() != f"pwb source {stamp}":
            raise RuntimeError(f"source not read back: {got}")
        fresh = read_claim()
        fresh.removeSources(fresh.sources[0][prop], summary="pwb_check: remove source")
        if read_claim().sources:
            raise RuntimeError("source still present")
        return "added, removed"
    step("write: addSources, removeSources", sources, skip=skip_w or "claim" not in state)

    def remove_claim():
        item.removeClaims([state["claim"]], summary="pwb_check: remove claim")
        fresh = pywikibot.ItemPage(repo, a.item)
        fresh.get()
        if any(c.snak == state["claim"].snak for c in fresh.claims.get(prop, [])):
            raise RuntimeError("claim still present")
        return True
    step("write: removeClaims", remove_claim, skip=skip_w or "claim" not in state)

    def stale_baserevid():
        # Pywikibot passes baserevid from the entity it holds; hold an old one on purpose.
        stale = pywikibot.ItemPage(repo, a.item)
        stale.get()
        # editLabels sends baserevid=latest_revision_id itself; an old value there is a
        # stale base revision (0006 section 8).
        stale.latest_revision_id = state.get("rev_after_label", stale.latest_revision_id) - 1
        try:
            stale.editLabels({"de": f"pwb stale {stamp}"}, summary="pwb_check: must fail")
        except (pywikibot.exceptions.APIError, pywikibot.exceptions.PageSaveRelatedError) as e:
            # Pywikibot's save decorators wrap the API error in OtherPageSaveError.
            if "editconflict" in str(e).lower() or "conflict" in str(e).lower():
                return "refused with editconflict"
            raise
        raise RuntimeError("edit with a stale baserevid was accepted")
    step("write: stale baserevid is refused", stale_baserevid, skip=skip_w)

    def find_typed_properties():
        def datatype_of(pid):
            try:
                p = pywikibot.PropertyPage(repo, pid)
                p.get()
            except pywikibot.exceptions.NoPageError:
                return None
            return p.type
        state["props"] = cv.find_properties(datatype_of)
        lacking = [d for d in cv.DATATYPES if d not in state["props"]]
        return f"{state['props']}" + (f"; none of {lacking}" if lacking else "")
    step("read: PropertyPage.type, one property per datatype", find_typed_properties)
    props = state.get("props", {})

    def missing_properties():
        made = {}
        for d in cv.DATATYPES:
            if d not in props:
                p = pywikibot.PropertyPage(repo, datatype=d)
                p.editEntity({"labels": {"en": f"pwb {d} {stamp}"}}, summary="pwb_check: new property")
                made[d] = props[d] = p.getID()
        return f"created {made}" if made else "none lacking"
    step("write: a property of each datatype the tenant lacks (PropertyPage)", missing_properties,
         skip=skip_w or not a.create_properties or "props" not in state)

    def target(d):
        return {
            "string": lambda: cv.text(stamp, d),
            "external-id": lambda: cv.text(stamp, d),
            "url": lambda: cv.text(stamp, d),
            "wikibase-item": lambda: pywikibot.ItemPage(repo, a.item),
            "monolingualtext": lambda: pywikibot.WbMonolingualText(cv.text(stamp, d), cv.LANGUAGE),
            "time": lambda: pywikibot.WbTime(2001, 1, 15, precision=11, site=repo),
            "quantity": lambda: pywikibot.WbQuantity(cv.QUANTITY, site=repo),
            "globe-coordinate": lambda: pywikibot.Coordinate(cv.LATITUDE, cv.LONGITUDE, precision=cv.COORD_PRECISION,
                                                             globe="earth", site=repo),
        }[d]()

    def typed_statements():
        item.get(force=True)
        before = cv.entity(a.api, a.item)
        sent, targets, refused = {}, {}, {}
        for d in cv.DATATYPES:
            if d not in props:
                continue
            claim = pywikibot.Claim(repo, props[d])
            try:
                targets[d] = target(d)
                claim.setTarget(targets[d])
                item.addClaim(claim, summary=f"pwb_check: {d} claim")
            except Exception as e:  # noqa: BLE001
                # One datatype refused does not hide the others.
                refused[d] = " ".join(str(e).split())[:200]
                continue
            sent[d] = claim.toJSON()["mainsnak"]["datavalue"]
        added = cv.new_claims(before, cv.entity(a.api, a.item))
        fresh = pywikibot.ItemPage(repo, a.item)
        fresh.get()
        problems = [f"{d}: refused: {why}" for d, why in refused.items()]
        for d, s in sent.items():
            got = added.get(props[d])
            if not got:
                problems.append(f"{d}: no new statement on {props[d]}")
                continue
            diff = cv.compare(s, got["mainsnak"].get("datavalue"))
            if diff:
                problems.append(f"{d}: {diff}")
            mine = next((c for c in fresh.claims.get(props[d], []) if c.snak == got["id"]), None)
            if mine is None:
                problems.append(f"{d}: Pywikibot does not read back {got['id']}")
            elif mine.getTarget() != targets[d]:
                problems.append(f"{d}: Pywikibot reads {mine.getTarget()!r}, built {targets[d]!r}")
        state["typed"] = [c for d in sent for c in fresh.claims.get(props[d], [])
                          if props[d] in added and c.snak == added[props[d]]["id"]]
        if problems:
            raise RuntimeError("; ".join(problems))
        return f"{len(sent)} datatypes: {', '.join(sent)}; each datavalue as sent, and read back as built"
    step("write: addClaim of every datatype", typed_statements, skip=skip_w or not props)

    def remove_typed():
        ids = {c.snak for c in state["typed"]}
        item.get(force=True)
        mine = [c for cs in item.claims.values() for c in cs if c.snak in ids]
        item.removeClaims(mine, summary="pwb_check: remove typed claims")
        left = [c["id"] for cs in cv.entity(a.api, a.item).get("claims", {}).values() for c in cs if c["id"] in ids]
        if left:
            raise RuntimeError(f"still present: {left}")
        return f"{len(ids)} removed in one removeClaims"
    step("write: removeClaims of those", remove_typed, skip=skip_w or not state.get("typed"))

    def new_item():
        new = pywikibot.ItemPage(repo)
        new.editEntity({"labels": {"en": f"pwb item {stamp}"},
                        "descriptions": {"en": "created by tools/pwb_check.py; safe to delete"}},
                       summary="pwb_check: new item")
        n = int(new.getID()[1:])
        if n <= a.item_floor:
            raise RuntimeError(f"{new.getID()} is not above the floor {a.item_floor}")
        return f"{new.getID()}" + (f" (floor {a.item_floor})" if a.item_floor else "")
    step("write: new item above the counter floor", new_item, skip=skip_w)

    def sitelinks():
        item, title = pywikibot.ItemPage(repo), f"Pwb item {stamp}"
        item.editLabels({"en": f"pwb linked item {stamp}"}, summary="pwb_check: new item to link")
        repo.wbsetsitelink(item, {"linksite": "enwiki", "linktitle": title, "badges": ""})
        links = pywikibot.ItemPage(repo, item.id).get(force=True) and repo.loadcontent(
            {"sites": "enwiki", "titles": title}, "info", "sitelinks")
        if list(links) != [item.id] or links[item.id]["sitelinks"]["enwiki"]["title"] != title:
            raise RuntimeError(f"enwiki:{title} gives {links}, not {item.id}")
        return f"{item.id} has enwiki:{title}, and is found by it"
    step("write: wbsetsitelink, and the item found by site and title", sitelinks, skip=skip_w)

    def link_titles():
        # As Pywikibot's linkTitles asks, whose two pages would each need its own wiki.
        en, de = f"Pwb item {stamp}", f"Pwb-Objekt {stamp}"
        out = repo.simple_request(action="wblinktitles", fromsite="enwiki", fromtitle=en,
                                  tosite="dewiki", totitle=de, bot=True,
                                  token=repo.tokens["csrf"]).submit()
        by_en, by_de = (list(repo.loadcontent({"sites": s, "titles": t}, "info", "sitelinks"))
                        for s, t in (("enwiki", en), ("dewiki", de)))
        if by_en != by_de or by_de != [out["entity"]["id"]]:
            raise RuntimeError(f"enwiki:{en} is on {by_en}, dewiki:{de} on {by_de}: {out}")
        return f"dewiki:{de} joined enwiki:{en} on {by_de[0]}"
    step("write: wblinktitles, a page joining another's item", link_titles, skip=skip_w)

    def merged():
        def made(word):
            item = pywikibot.ItemPage(repo)
            item.editLabels({"en": f"pwb {word} {stamp}"}, summary="pwb_check: new item to merge")
            return item
        source, target = made("merged"), made("merge target")
        source.mergeInto(target, summary="pwb_check: merge")
        fresh = pywikibot.ItemPage(repo, source.id)
        if not fresh.isRedirectPage() or fresh.getRedirectTarget().id != target.id:
            raise RuntimeError(f"{source.id} is no redirect to {target.id}")
        aliases = pywikibot.ItemPage(repo, target.id).get(force=True)["aliases"].get("en", [])
        if f"pwb merged {stamp}" not in aliases:
            raise RuntimeError(f"{target.id} has the aliases {aliases}")
        # An item that says nothing is made a redirect without a merge.
        empty = repo.simple_request(action="wbeditentity", new="item", data="{}", bot=True,
                                    token=repo.tokens["csrf"]).submit()["entity"]["id"]
        pywikibot.ItemPage(repo, empty).set_redirect_target(target, force=True)
        if pywikibot.ItemPage(repo, empty).getRedirectTarget().id != target.id:
            raise RuntimeError(f"{empty} is no redirect to {target.id}")
        return f"{source.id} merged into {target.id}, and {empty} redirected to it"
    step("write: mergeInto and set_redirect_target", merged, skip=skip_w)

    # --- feeds (0020 section 5): the edits above are recent changes and contributions ----
    def recent_changes():
        # Pywikibot validates every parameter against paraminfo before sending it.
        rows = list(repo.recentchanges(total=20, changetype="edit"))
        if not rows:
            raise RuntimeError("no recent changes")
        titles = {r.get("title") for r in rows}
        if a.item not in titles and f"Item:{a.item}" not in titles:
            raise RuntimeError(f"{a.item} is not in recent changes: {sorted(titles)[:5]}")
        return f"{len(rows)} rows, newest {rows[0]['timestamp']}"
    step("read: list=recentchanges", recent_changes, skip=skip_w)

    def contributions():
        user = pywikibot.User(repo, repo.username())
        rows = list(repo.usercontribs(user=user.username, total=20))
        if not rows:
            raise RuntimeError("no contributions")
        if any(r.get("user") != user.username for r in rows):
            raise RuntimeError("a row by someone else")
        return f"{len(rows)} rows"
    step("read: list=usercontribs", contributions, skip=skip_w)

    def revisions():
        # Pywikibot's page history reads prop=revisions; the content at an old
        # revision is the entity as it then was.
        item = pywikibot.ItemPage(repo, a.item)
        revs = list(item.revisions(total=5, content=False))
        if not revs:
            raise RuntimeError("no revisions")
        newest = revs[0]
        if newest.revid != item.latest_revision_id:
            raise RuntimeError(f"newest {newest.revid} != latest {item.latest_revision_id}")
        oldest = revs[-1]
        text = item.getOldVersion(oldest.revid)
        if not text or a.item not in text:
            raise RuntimeError("getOldVersion returned no content")
        return f"{len(revs)} revisions, oldest {oldest.revid} by {oldest.user}"
    step("read: prop=revisions and getOldVersion", revisions)

    def log_events():
        rows = list(repo.logevents(logtype="job", total=5))
        return f"{len(rows)} job events"
    step("read: list=logevents", log_events)

    # --- document pages (0008; 10 section 3): Pywikibot's Page, as a bot edits a wiki ----
    def page_save():
        page = pywikibot.Page(site, f"Project:Pwb check {stamp}")
        if page.exists():
            raise RuntimeError(f"{page.title()} exists already")
        page.text = "Created by '''tools/pwb_check.py''' at " + stamp + ". [[Project:Home]]"
        page.save(summary="pwb_check: new page", minor=False)
        state["page"] = page.title()
        # A second second, so that the edit's base by time is unambiguous.
        time.sleep(1.1)
        again = pywikibot.Page(site, page.title())
        text = again.get(force=True)
        if "tools/pwb_check.py" not in text:
            raise RuntimeError(f"the saved text did not come back: {text!r}")
        again.text = text + "\n\nEdited."
        again.save(summary="pwb_check: edit")
        revs = list(again.revisions(total=5))
        if len(revs) != 2:
            raise RuntimeError(f"{len(revs)} revisions, not 2")
        return f"{page.title()}: revisions {[r.revid for r in revs]}"
    # Pywikibot checks every save for {{nobots}} with prop=templates&tlnamespace=10, so the
    # Template namespace must be listed, as it always is (0042 A19).
    step("write: Page.save creates and edits a Project page", page_save, skip=skip_w)

    def page_compare():
        page = pywikibot.Page(site, state["page"])
        revs = list(page.revisions(total=5))
        newest, older = revs[0], revs[1]
        if newest.parentid != older.revid:
            raise RuntimeError(f"parentid {newest.parentid}, not {older.revid}")
        if older.parentid != 0:
            raise RuntimeError(f"the first revision's parentid is {older.parentid}")
        html = site.compare(older.revid, newest.revid)
        if "diff-addedline" not in html or "Edited." not in html:
            raise RuntimeError(f"unexpected diff: {html[:200]!r}")
        return f"{older.revid} -> {newest.revid}: {html.count('<tr>')} rows"
    def category_members():
        # Three members read two at a time: Pywikibot follows `gcmcontinue`, so a
        # continuation that did not advance would list for ever.
        name = f"Category:Pwb check {stamp}"
        made = []
        for n, key in enumerate("cab"):
            page = pywikibot.Page(site, f"Project:Pwb member {stamp} {n}")
            page.text = f"A member. [[{name}|{key}]]"
            page.save(summary="pwb_check: category member")
            made.append((key, page.title()))
        cat = pywikibot.Category(site, name)
        step_was, pywikibot.config.step = pywikibot.config.step, 2
        try:
            got = []
            for member in site.categorymembers(cat):
                got.append(member.title())
                if len(got) > 10:
                    raise AssertionError(f"the listing does not end: {got}")
        finally:
            pywikibot.config.step = step_was
        want = [title for _, title in sorted(made)]
        assert got == want, f"{got}, not {want}"
        only = [m.title() for m in cat.members(namespaces=[14])]
        assert only == [], f"no subcategory was made, yet: {only}"
        return f"{len(got)} members by sort key, two at a time"
    step("read: Category members, with continuation and a namespace filter", category_members,
         skip=skip_w)

    step("read: action=compare and parentid", page_compare, skip=skip_w or "page" not in state)

    def page_conflict():
        title = state["page"]
        time.sleep(1.1)
        first = pywikibot.Page(site, title)
        second = pywikibot.Page(site, title)
        first.get()
        second.get()
        first.text += "\nOne."
        first.save(summary="pwb_check: one")
        second.text += "\nTwo."
        try:
            second.save(summary="pwb_check: must conflict")
        except pywikibot.exceptions.EditConflictError:
            return "refused with editconflict"
        raise RuntimeError("a save from a stale base was accepted")
    step("write: a stale Page.save conflicts", page_conflict, skip=skip_w or "page" not in state)

    def page_parse():
        html = pywikibot.Page(site, state["page"]).get_parsed_page(force=True)
        if "Edited." not in html or "<b>tools/pwb_check.py</b>" not in html:
            raise RuntimeError(f"unexpected HTML: {html[:200]!r}")
        return f"{len(html)} bytes of HTML"
    step("read: action=parse of the page", page_parse, skip=skip_w or "page" not in state)

    def page_purge():
        page = pywikibot.Page(site, state["page"])
        if not page.purge():
            raise RuntimeError("Page.purge() answered False")
        return "purged"
    step("write: Page.purge", page_purge, skip=skip_w or "page" not in state)

    # The rollback comes before the move, so that it runs on a title with no redirect history.
    def page_rollback():
        import requests
        title = state["page"]
        page = pywikibot.Page(site, title)
        before = page.get(force=True)
        # The other account's edit, over plain HTTP: Pywikibot holds one login per site.
        s = requests.Session()
        s.headers["User-Agent"] = "tools/pwb_check.py"
        api = a.api.rstrip("/") + "/w/api.php"
        token = s.get(api, params={"action": "query", "meta": "tokens", "type": "login",
                                   "format": "json"}, timeout=30).json()["query"]["tokens"]["logintoken"]
        r = s.post(api, data={"action": "login", "lgname": a.other_login, "lgtoken": token, "format": "json",
                              "lgpassword": os.environ["TRIPLESPACE_OTHER_SECRET"]}, timeout=30).json()
        if r.get("login", {}).get("result") != "Success":
            raise RuntimeError(f"the other account could not log in: {r}")
        csrf = s.get(api, params={"action": "query", "meta": "tokens", "format": "json"},
                     timeout=30).json()["query"]["tokens"]["csrftoken"]
        for n in (1, 2):
            r = s.post(api, data={"action": "edit", "title": title, "appendtext": f"\nUnwanted {n}.",
                                  "summary": "pwb_check: to be rolled back", "token": csrf,
                                  "format": "json"}, timeout=30).json()
            if r.get("edit", {}).get("result") != "Success":
                raise RuntimeError(f"the other account could not edit: {r}")
        other = a.other_login.split("@", 1)[0]
        page = pywikibot.Page(site, title)
        if "Unwanted 2." not in page.get(force=True) or page.latest_revision.user != other:
            raise RuntimeError(f"the other account's edits are not the latest: {page.latest_revision.user!r}")
        site.rollbackpage(page, user=other, summary="pwb_check: rollback")
        page = pywikibot.Page(site, title)
        after = page.get(force=True)
        if after != before:
            raise RuntimeError(f"the text after the rollback is not the text before the edits: {after!r}")
        last = page.latest_revision
        if last.user != user:
            raise RuntimeError(f"the rollback's revision is by {last.user!r}, not {user!r}")
        return f"both of {other}'s edits undone by revision {last.revid}"
    step("write: site.rollbackpage undoes another account's run of edits", page_rollback,
         skip=skip_w or "page" not in state or not a.other_login)

    def page_move():
        old = state["page"]
        new = old + " moved"
        page = pywikibot.Page(site, old)
        text = page.get(force=True)
        moved = page.move(new, reason="pwb_check: move", movetalk=False, noredirect=False)
        target = pywikibot.Page(site, new)
        if moved.title() != target.title() or not target.exists():
            raise RuntimeError(f"no page at {new!r} after the move")
        if target.get(force=True) != text:
            raise RuntimeError("the moved page's text changed")
        source = pywikibot.Page(site, old)
        if not source.isRedirectPage():
            raise RuntimeError(f"{old!r} is not a redirect after the move")
        if source.getRedirectTarget().title() != target.title():
            raise RuntimeError(f"the redirect points to {source.getRedirectTarget().title()!r}")
        # The move is a record on the moved page (10 §2.5), so its log event is found under
        # the title the page has now; and under the old title, where MediaWiki files it and
        # its clients look, though that title is now the redirect's (0051 A11).
        for where, name in ((target, new), (source, old)):
            moves = list(site.logevents(logtype="move", page=where, total=5))
            if len(moves) != 1 or moves[0].user() != user:
                raise RuntimeError(f"{len(moves)} move events under {name!r}")
            if moves[0].target_page != target:
                raise RuntimeError(f"the move event's target is {moves[0].target_title!r}")
        state["page"] = target.title()
        return f"{old} -> {new}, redirect left, the move event under both titles"
    step("write: Page.move leaves a redirect and a log event", page_move, skip=skip_w or "page" not in state)

    failures = sum(1 for _, ok in results if ok is False)
    passed = sum(1 for _, ok in results if ok is True)
    skipped = sum(1 for _, ok in results if ok is None)
    print(f"\n{passed} passed, {failures} failed, {skipped} skipped  (pywikibot {pywikibot.__version__})")
    sys.exit(failures)


if __name__ == "__main__":
    main()
