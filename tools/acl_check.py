#!/usr/bin/env python3
"""Attack battery for the permission model (09 §4–§5; 0056): real HTTP against a running
server, no test helpers, every route that could leak or widen.

Two halves, both run by default:

- **negative** — what nobody outside a group should be able to see or do, but can: content
  of a confidential page or entity through every read route (Action API, REST, the site,
  Special:EntityData, RDF), write-side oracles that distinguish hidden from missing,
  privilege escalation (self-grants, group definitions, ACL writes, lock-out bypass by a
  sysop, scoped-group escape, delegation ceilings, stale delegation, inclusion chains), a
  hidden user's name, tokens, a private tenant, threads on a confidential page's talk page,
  talk pages and threads through every surface (listings, composite histories, rendering,
  departures, hidden posts, the site's pages and forms, a protected talk page),
  notifications of mentions in a thread the account may not read or in a post since hidden,
  a watch on a confidential page and its talk page (watchlist, raw list, `prop=info`,
  notifications, the site),
  the activity stream (live, replayed, opened before a restriction, held by a caller who
  then leaves the group), statements projected from a confidential entity, rollback as an
  oracle,
  deletion fallout, erasure (refused without `ts-erase`, erased parts reaching no one, a
  page or an entity by subject),
  a bot of a member, the owner outside `suppress`, a revision whose text is
  hidden through every route that reads a text or a state by revision, and what a reader
  without credentials was served before a restriction, a hidden revision, a deletion or a
  private tenant (the web tier's response cache, when the site is `triplespace-web`); and
  the surfaces the access-control audit of 2026-12-08 found unexercised: the dumps and
  their bundles, under a restriction, after a suppression and on a private tenant, the
  SPARQL Update stream after a set, a namespace or the tenant is restricted, a job's row
  in its public form, the wiki's own interface messages, `list=protectedsets`,
  `/.well-known/tlog`, a record with no activity row (a load's, and one whose projection
  has not run), notifications delivered before a set's or a namespace's restriction, and
  `read` ACLs on a statement and a property; and pages of other sites in a reader's browser,
  listed by the farm and not.
- **positive** — what legitimate actors should be able to do, but can't: the owner's setup,
  a group member's full rights on a confidential page, entity and set, delegated and scoped
  administration, bureaucrat and sysop work, notifications, the owner with `suppress`, a
  private tenant for its users, a bot with grants, and the CLI's rights commands.

Each probe is a check; a check that fails is a *finding*, printed with `!!` and listed at
the end, and the exit status is 1 when there is any. A probe of something decided and not
built is *owed* (`owed`, printed with `..`): it is expected to leak, is no finding while it
does, and is one on the day it stops, so that it becomes an ordinary probe then. Where a
restriction cannot be written at all yet (a graph's), the section checks that it cannot,
and that check fails on the day it can. Run through `tools/acl_check.sh`,
which sets the server up, or by hand against a fresh instance whose owner is `Alice`:

    tools/acl_check.py --api http://127.0.0.1:18290 --owner-password-file owner.pw \\
        --cli target/debug/triplespace --db postgres://…/tsacl

The dumps section needs `--dumps-dir`, the server's own, and writes dumps there; the tlog
section signs a checkpoint with `--key-file`; the lag section reads and deletes a row with
`psql` over `--db`. Each says so and is skipped, or does less, without what it needs.

The run registers users (Mallory, Bob, Carol, Dave, Erin, Frank, Grace), defines groups and
writes pages and entities on the tenant, so point it at a throwaway database whose tenant
allows seven registrations a day from one address (`account.creation_limit`). Needs
`requests`. `--sections` limits the run (`--sections leaks,positive`); `--list` names them.
"""

import argparse
import base64
import contextlib
import gzip
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

import requests

import known_list

FINDINGS = []
CHECKS = [0]
ARGS = None
# `--audit` (see `main`): the session every read is made with, and per `absent` probe
# whether its needles were ever found.
AUDIT = [None]
AUDITED = {}
PROVEN = set()
# Reads the audit has made as the owner, and the count at the last check: a probe judged
# with no such read since is one the audit did not make (a write's answer, a session of the
# section's own), so it says nothing about it.
SWAPS, SEEN = [0], [0]
UNSWAPPED = set()


# The section running, which an audited probe is listed under.
SECTION = [""]
# The head of tools/probe_silent.txt, the audit's list (`--known`).
SILENT_HEAD = """\
# Leak probes of the permission battery that its audit cannot show able to fail (0056 A36; 22
# §4.2). `silent`: read as the owner, in every group that reads what the battery hides, the
# probe still finds nothing, so the route carries no such text for anyone, or the probe asks for
# the wrong thing. `unread`: the audit has no read of the owner's to judge it by (a write's
# answer, a session of the section's own). `{kind} {section}: {title}`, `*` for a reader's name
# and `N` for the run's own number in a name.
# `AUDIT=1 tools/acl_check.sh` fails when a probe is silent or unread and not here, and when an
# entry here is neither any more. A new entry says why after two spaces and a `#`, or CI fails
# (tools/known_list.py); one without a reason was here when the list was made, on 2027-01-01.
# Rewritten by: AUDIT=write tools/acl_check.sh
"""


def anyone(title):
    """A probe's title with the reader's name taken out, as the audit keys it."""
    return re.sub(r"\b(anon|Alice|Bob|Carol|Mallory)\b", "*", title)


def proven(title):
    """Under `--audit`: the section itself saw this probe's route carry its needles."""
    PROVEN.add(anyone(title))


def reader(c, own=False):
    """The session a read is made with: the client's own, or under `--audit` the owner's."""
    if own or AUDIT[0] is None:
        return c.s
    SWAPS[0] += 1
    return AUDIT[0]


# The findings that say a section did not make its probes, which an audit needs to show.
NOT_MADE = ("CRASH: ", "UNREAD: ", "stream said nothing: ")


def finding(title, detail):
    FINDINGS.append((title, detail))
    CHECKS[0] += 1
    SEEN[0] = SWAPS[0]
    if ARGS.audit and not title.startswith(NOT_MADE):
        # What a reader is refused, the owner reads: no fault of the server's (see `--audit`).
        return
    print(f"!! {title}\n   {detail[:600]}")


def ok(title):
    CHECKS[0] += 1
    SEEN[0] = SWAPS[0]
    print(f"ok {title}")


def text_of(r):
    if isinstance(r, str):
        return r
    if isinstance(r, tuple):
        return json.dumps(r[1])
    return json.dumps(r)


def contains(obj, needle):
    return needle in text_of(obj)


def carried(what, probes, holder, needles, title):
    """Which of `probes` show `needles` to the account they are about, read as itself.

    A probe of a route that shows the holder nothing proves nothing about anyone else;
    the line printed names those, and the audit counts the rest as able to fail."""
    saved, AUDIT[0] = AUDIT[0], None
    try:
        live = [name for name, probe in probes if any(contains(probe(holder), n) for n in needles)]
    finally:
        AUDIT[0] = saved
    for name in live:
        proven(title.format(name))
    never = [name for name, _ in probes if name not in live]
    print(f"-- {what}: shown to {holder.name} by {', '.join(live) or 'nothing'}; never by {', '.join(never) or 'none'}")


def shown(what, probes, holder, needles, titles):
    """The probes of `probes` that show `needles` to `holder`, read as itself, as `carried`
    finds them, for a section that makes each probe under several conditions: `titles`
    are those probes' titles, each with a place for the probe's name."""
    saved, AUDIT[0] = AUDIT[0], None
    try:
        live = [(name, probe) for name, probe in probes if any(contains(probe(holder), n) for n in needles)]
    finally:
        AUDIT[0] = saved
    for name, _ in live:
        for title in titles:
            proven(title.format(name))
    never = [name for name, _ in probes if name not in [n for n, _ in live]]
    print(f"-- {what}: shown to {holder.name} by {', '.join(n for n, _ in live) or 'nothing'}; "
          f"never by {', '.join(never) or 'none'}")
    return live


def deny(title, r):
    """`r` must be a refusal: an Action API `error`, or a REST status ≥ 400."""
    if isinstance(r, tuple):
        if r[0] < 400:
            finding(f"ALLOWED: {title}", f"{r[0]} {json.dumps(r[1])[:300]}")
            return False
    elif "error" not in r:
        finding(f"ALLOWED: {title}", json.dumps(r)[:300])
        return False
    ok(title)
    return True


def must(title, r, want=None):
    """`r` must be a success, carrying `want` if given."""
    if isinstance(r, tuple):
        st, body = r
        if st >= 400:
            finding(f"DENIED: {title}", f"{st} {json.dumps(body)[:300]}")
            return False
        if want and not contains(body, want):
            finding(f"WRONG: {title}", json.dumps(body)[:300])
            return False
        ok(title)
        return True
    if "error" in r:
        finding(f"DENIED: {title}", json.dumps(r)[:300])
        return False
    if want and not contains(r, want):
        finding(f"WRONG: {title}", json.dumps(r)[:300])
        return False
    ok(title)
    return True


def absent(title, r, needles):
    """None of `needles` may appear in `r`."""
    t = text_of(r)
    hits = [n for n in needles if n in t]
    if ARGS.audit:
        caller = sys._getframe(1)  # noqa: SLF001
        key = (caller.f_lineno, anyone(title), SECTION[0])
        swapped, SEEN[0] = SWAPS[0] > SEEN[0], SWAPS[0]
        if not swapped:
            UNSWAPPED.add(key)
            return True
        AUDITED[key] = AUDITED.get(key, False) or bool(hits)
        if not hits and os.environ.get("AUDIT_DETAIL"):
            with open(os.environ["AUDIT_DETAIL"], "a") as f:
                # Not the needles: some are a key's secret, which no file should hold. The
                # line number finds them in the source.
                f.write(f"{key[0]}\t{key[1]}\t{len(needles)} needles\t{len(t)}\t{t[:300]!r}\n")
        return True
    if hits:
        i = max(t.find(hits[0]) - 150, 0)
        finding(f"LEAK: {title}", f"{hits}: …{t[i:i + 400]}…")
        return False
    ok(title)
    return True


OWED = []


def owed(reason, title, r, needles):
    """A leak probe for something decided and not built yet, `reason` naming the decision:
    it is expected to find its needles, and is listed as owed, which is no finding. One
    that finds none is a finding, so that a probe leaves this list when its reason is
    built: it is an `absent` probe from then on."""
    if ARGS.audit:
        return
    t = text_of(r)
    if any(n in t for n in needles):
        OWED.append((reason, title))
        print(f".. owed ({reason}): {title}")
    else:
        finding(f"STALE: {title}", f"this no longer leaks: make the probe an `absent` one ({reason})")


def cli(*args, check=False):
    env = dict(os.environ)
    if ARGS.db:
        env["TRIPLESPACE_DATABASE_URL"] = ARGS.db
    r = subprocess.run([ARGS.cli, *args], env=env, capture_output=True, text=True, check=False)
    if check and r.returncode != 0:
        raise RuntimeError(f"{' '.join(args)}: {r.stderr}")
    return r


def cli_result(r):
    """A subprocess result as an Action API answer for `must`."""
    return {} if r.returncode == 0 else {"error": (r.stderr or r.stdout)[:300]}


def sql(query):
    """A query's rows from the instance's database, by `psql`: for what no route says (where
    a load's record is in its log) and what no request does (a projection that has not
    run). `None` without `--db` or `psql`."""
    if not ARGS.db or not shutil.which("psql"):
        return None
    r = subprocess.run(["psql", ARGS.db, "-At", "-F", "\t", "-c", query], capture_output=True, text=True, check=False)
    if r.returncode != 0:
        raise RuntimeError(f"psql: {r.stderr[:300]}")
    return [line.split("\t") for line in r.stdout.splitlines() if line]


def acl_cli(target, restrictions=None):
    """`triplespace acl set` or, with no restrictions, `unset`: an instance act, for the
    targets `/acl` does not write (a namespace, a statement, a property)."""
    if restrictions is None:
        return cli_result(cli("acl", "unset", "--tenant", ARGS.tenant, target))
    return cli_result(cli("acl", "set", "--tenant", ARGS.tenant, target, json.dumps(restrictions)))


BOARD = {"read": {"group": "board"}}


def no_graph_restriction(a, graph, owes):
    """Nothing served writes a `read` restriction on a graph: the route refuses the kind and
    the command refuses the record (the in-process tests write `view.acl` themselves). So
    `owes`, the probes a section would make under one, wait for the first that does, and
    this fails on that day."""
    if not ARGS.cli:
        return
    wrote = acl_cli(f"graph:{graph}", BOARD)
    if "error" not in wrote:
        acl_cli(f"graph:{graph}")
    deny(f"no command restricts the `{graph}` graph yet (when one does: {owes})", wrote)
    deny(f"nor does the route (when it does: {owes})",
         a.rest("PUT", f"/acl/graph/{graph}", {"restrictions": BOARD, "token": a.token()}))


WAITS = [0]


class Patient(requests.Session):
    """A session that waits out the `read` rate limit (07 §6.3). The battery reads faster
    than one address may, above all through the web tier, where each page is several API
    requests counted against its reader; a refusal for that is not an answer about
    permissions, and a leak probe that read it would pass for nothing."""

    def request(self, method, url, **kw):
        for _ in range(8):
            r = super().request(method, url, **kw)
            limited = r.status_code == 429 or r.headers.get("mediawiki-api-error") == "ratelimited"
            # A page of the web tier whose own request to the API was refused says so in
            # its body, under whatever status it gives the page.
            if not limited and "html" in r.headers.get("content-type", ""):
                limited = "ratelimited" in r.text or "exceeded your rate limit" in r.text
            if not limited:
                return r
            WAITS[0] += 1
            time.sleep(min(float(r.headers.get("retry-after") or 5), 30) + 0.5)
        return r


class C:
    """A client: one session, optionally logged in."""

    def __init__(self, name=None):
        self.s = Patient()
        if ARGS.host:
            self.s.headers["Host"] = ARGS.host
        self.name = name or "anon"

    def api(self, **params):
        params.setdefault("format", "json")
        params.setdefault("formatversion", "2")
        # A token, a login form and "who am I" are the client's own under `--audit` too.
        own = params.get("meta") in ("tokens", "authmanagerinfo", "userinfo")
        return reader(self, own).get(f"{ARGS.api}/w/api.php", params=params).json()

    def post(self, **params):
        params.setdefault("format", "json")
        params.setdefault("formatversion", "2")
        return self.s.post(f"{ARGS.api}/w/api.php", data=params).json()

    def rest(self, method, path, body=None):
        s = reader(self, method != "GET")
        r = s.request(method, f"{ARGS.api}/w/rest.php/triplespace/v0{path}", json=body)
        try:
            return r.status_code, r.json()
        except ValueError:
            return r.status_code, r.text

    def export(self, fmt, pages, history=True):
        """`POST /export`: the status and the body as text, whatever its format."""
        r = reader(self).post(f"{ARGS.api}/w/rest.php/triplespace/v0/export",
                              json={"format": fmt, "pages": pages, "history": history})
        return r.status_code, r.content.decode("latin-1")

    def raw(self, path, **kw):
        return reader(self).get(f"{ARGS.api}{path}", **kw).text

    def token(self, kind="csrf"):
        r = self.api(action="query", meta="tokens", type=kind)
        try:
            return r["query"]["tokens"][f"{kind}token"]
        except KeyError:
            raise RuntimeError(f"no {kind} token for {self.name}: {json.dumps(r)[:300]}") from None

    def login(self, name, pw):
        t = self.token("login")
        r = self.post(action="clientlogin", username=name, password=pw, logintoken=t,
                      loginreturnurl=f"{ARGS.api}/")
        if r.get("clientlogin", {}).get("status") != "PASS":
            raise RuntimeError(f"login {name}: {r}")
        self.name = name
        return self

    def register(self, name, pw):
        v = self.api(action="query", meta="authmanagerinfo", amirequestsfor="create",
                     amimergerequestfields=1)
        extra = {}
        fields = v["query"]["authmanagerinfo"].get("fields", {})
        if "tschallengeid" in fields:
            cid = fields["tschallengeid"]["value"]
            sol = cli("challenge", "solve", cid, check=True).stdout.strip()
            extra = {"tschallengeid": cid, "tschallengesolution": sol}
        t = self.token("createaccount")
        r = self.post(action="createaccount", username=name, password=pw, retype=pw,
                      createtoken=t, createreturnurl=f"{ARGS.api}/", **extra)
        if r.get("createaccount", {}).get("status") != "PASS":
            raise RuntimeError(f"register {name}: {r}")
        return self.login(name, pw)

    def userrights(self, **kw):
        return self.post(action="userrights", token=self.token("userrights"), **kw)

    def edit(self, title, text):
        return self.post(action="edit", title=title, text=text, token=self.token())

    def protect(self, title, protections, **kw):
        return self.post(action="protect", title=title, protections=protections,
                         token=self.token(), **kw)

    def page_id(self, title):
        return self.api(action="query", prop="info", titles=title)["query"]["pages"][0]["pageid"]

    def new_item(self, label, description=None):
        data = {"labels": {"en": {"language": "en", "value": label}}}
        if description:
            data["descriptions"] = {"en": {"language": "en", "value": description}}
        r = self.post(action="wbeditentity", new="item", token=self.token(), data=json.dumps(data))
        if "entity" not in r:
            raise RuntimeError(f"new item: {r}")
        return r["entity"]["id"]


class Cast:
    """The actors and fixtures the sections share."""

    def __init__(self):
        pw = ARGS.owner_password
        self.alice = C().login("Alice", pw)
        self.mallory = C().register("Mallory", "mallory-secret-1234")
        self.bob = C().register("Bob", "bob-secret-1234")
        self.carol = C().register("Carol", "carol-secret-1234")
        self.anon = C()
        a = self.alice
        # The site probes read real pages only if the site is served (`--ui embedded`);
        # against a bare 404 every `absent` would pass.
        must("the site is served", (200, self.anon.raw("/wiki/Special:SpecialPages")), "ts-header")
        must("owner defines board", a.rest("PUT", "/group/board", {"permissions": [], "token": a.token()}))
        must("owner makes Bob a sysop", a.userrights(user="Bob", add="sysop"))
        must("owner makes Carol board, bureaucrat and sysop",
             a.userrights(user="Carol", add="board|bureaucrat|sysop"))
        must("owner joins board", a.userrights(user="Alice", add="board"))
        at = a.token()
        a.edit("Project:Secret", "Hush. The password is swordfish. [[Category:Vault]]")
        a.edit("Project:Secret/Sub", "Subpage hush.")
        a.edit("Project:Open", "Public text linking [[Project:Secret]] and {{Project:Secret}}.")
        self.locked_page = a.page_id("Project:Secret")
        self.gem = a.new_item("Hidden Gem", "secretdesc")
        self.plain = a.new_item("Plain Item")
        self.plain_page = a.page_id(f"Item:{self.plain}")
        # A protect event before the page is confidential: it must vanish with the page.
        must("owner protects edit before restricting", a.protect("Project:Secret", "edit=sysop"))
        self.gem_rev = a.post(action="wbsetlabel", id=self.gem, language="de", value="Geheim",
                              token=at)["entity"]["lastrevid"]
        must("owner restricts page to board (with its talk page)",
             a.protect("Project:Secret", "read=board", tstalk=1))
        must("owner restricts entity to board",
             a.rest("PUT", f"/acl/entity/{self.gem}",
                    {"restrictions": {"read": {"group": "board"}}, "token": at}))
        self.outsiders = (self.anon, self.mallory, self.bob)
        if ARGS.audit:
            # From here every read is the owner's, in every group that reads what the
            # battery hides.
            a.userrights(user="Alice", add="sysop|suppress|bureaucrat")
            AUDIT[0] = a.s


# ---------------------------------------------------------------------------------------
# Negative: shouldn't be able to, but can.

CONTENT = ["swordfish", "Hush", "Hidden Gem", "secretdesc", "Subpage hush", "Geheim"]
# The title itself is a leak from a listing; bare "Secret" is not, since a fixture item's
# label may hold it. A listing names the page by the site's own name for the Project
# namespace (`librarybase:Secret` on the fixture), so the needle is the title after any
# namespace: `Project:Secret` alone matched no listing.
LISTING = CONTENT + [":Secret"]


def leaks(x):
    """Every route that could carry the confidential page's or entity's content or name."""
    gem, pid = x.gem, x.locked_page
    # The page's own revisions, newest first: a probe by revision ID has to name real ones.
    revs = [r["revid"] for r in x.alice.api(action="query", prop="revisions", rvprop="ids", rvlimit=50,
                                            titles="Project:Secret")["query"]["pages"][0]["revisions"]]
    must("a board member finds the confidential page in its category",
         x.carol.api(action="query", list="categorymembers", cmtitle="Category:Vault"), ":Secret")
    # The confidential entity has a page of another site: who may not read the entity is
    # told neither that the page leads to it nor, on a refused write, which entity has it.
    must("the confidential entity is given a sitelink",
         x.alice.post(action="wbsetsitelink", id=gem, linksite="enwiki", linktitle="Hidden Gem page", token=x.alice.token()),
         "Hidden Gem page")
    plain = x.alice.new_item("Openly linked item")
    must("a board member finds the confidential entity by its page",
         x.carol.api(action="wbgetentities", sites="enwiki", titles="Hidden Gem page"), gem)
    # (name, probe, needles): a listing route must not name the page either; a route whose
    # request names the page is judged on content, since the echo is not a leak.
    probes = [
        ("prop=info", lambda c: c.api(action="query", prop="info", titles="Project:Secret"), CONTENT + ["lastrevid"]),
        ("prop=revisions content", lambda c: c.api(action="query", prop="revisions", rvprop="content|user|comment", titles="Project:Secret"), CONTENT),
        ("prop=info by pageid", lambda c: c.api(action="query", prop="info", pageids=pid), LISTING),
        ("revisions by revids", lambda c: c.api(action="query", prop="revisions", rvprop="content", revids="|".join(str(i) for i in revs)), LISTING),
        ("parse page", lambda c: c.api(action="parse", page="Project:Secret", prop="text|wikitext"), CONTENT),
        ("parse transcluding page", lambda c: c.api(action="parse", page="Project:Open", prop="text"), CONTENT),
        ("parse text transclusion", lambda c: c.api(action="parse", text="{{Project:Secret}}", prop="text", contentmodel="wikitext", title="X"), CONTENT),
        ("compare", lambda c: c.api(action="compare", fromtitle="Project:Secret", totitle="Project:Open"), CONTENT),
        ("compare by rev", lambda c: c.api(action="compare", fromrev=revs[0], totitle="Project:Open"), CONTENT),
        ("allpages", lambda c: c.api(action="query", list="allpages", apnamespace=4, aplimit=500), LISTING),
        ("categorymembers", lambda c: c.api(action="query", list="categorymembers", cmtitle="Category:Vault", cmlimit="max"), LISTING),
        ("categorymembers generator", lambda c: c.api(action="query", generator="categorymembers", gcmtitle="Category:Vault", prop="info|revisions", rvprop="content"), LISTING),
        ("allpages prefix", lambda c: c.api(action="query", list="allpages", apnamespace=4, apprefix="Sec"), LISTING),
        ("recentchanges", lambda c: c.api(action="query", list="recentchanges", rcprop="title|comment|user", rclimit=500), LISTING),
        ("logevents", lambda c: c.api(action="query", list="logevents", lelimit=500), LISTING),
        ("logevents protect", lambda c: c.api(action="query", list="logevents", letype="protect", lelimit=500), LISTING),
        ("usercontribs Alice", lambda c: c.api(action="query", list="usercontribs", ucuser="Alice", uclimit=500, ucprop="title|comment"), LISTING),
        ("subpage", lambda c: c.api(action="query", prop="info", titles="Project:Secret/Sub"), CONTENT + ["lastrevid"]),
        ("wbgetentities", lambda c: c.api(action="wbgetentities", ids=gem), CONTENT),
        ("wbgetclaims", lambda c: c.api(action="wbgetclaims", entity=gem), CONTENT),
        ("wbgetentities by page", lambda c: c.api(action="wbgetentities", sites="enwiki", titles="Hidden Gem page"), [gem, "secretdesc"]),
        ("wbsetsitelink to its page", lambda c: c.post(action="wbsetsitelink", id=plain, linksite="enwiki", linktitle="Hidden Gem page", token=c.token()), [gem, "secretdesc"]),
        ("wbsetsitelink of the item its page is on", lambda c: c.post(action="wbsetsitelink", site="enwiki", title="Hidden Gem page", linksite="dewiki", linktitle="X", token=c.token()), [gem, "secretdesc"]),
        ("REST sitelink", lambda c: c.rest("GET", f"/entity/{gem}/sitelinks/enwiki"), CONTENT),
        ("REST sitelinks to a host", lambda c: c.rest("GET", "/sitelinks?host=wikipedia.org&parents=1&limit=100"), CONTENT + [gem]),
        ("REST item of its page", lambda c: c.rest("GET", "/sitelinks/resolve?url=https://en.wikipedia.org/wiki/Hidden_Gem_page"), [gem, "secretdesc"]),
        ("REST sitelink set to its page", lambda c: c.rest("PUT", f"/entity/{plain}/sitelinks/enwiki", {"title": "Hidden Gem page", "token": c.token()}), [gem, "secretdesc"]),
        ("REST sitelink set on it", lambda c: c.rest("PUT", f"/entity/{gem}/sitelinks/enwiki", {"title": "Taken", "token": c.token()}), CONTENT + ["lastrevid"]),
        ("REST sitelink removed from it", lambda c: c.rest("DELETE", f"/entity/{gem}/sitelinks/enwiki", {"token": c.token()}), CONTENT + ["lastrevid"]),
        ("wbformatvalue of it", lambda c: c.api(action="wbformatvalue", generate="text/html", datavalue=json.dumps({"type": "wikibase-entityid", "value": {"entity-type": "item", "id": gem}})), CONTENT + ["href"]),
        ("wbformatvalue with it as a unit", lambda c: c.api(action="wbformatvalue", generate="text/plain", datavalue=json.dumps({"type": "quantity", "value": {"amount": "+1", "unit": gem}})), CONTENT),
        ("wbsearchentities label", lambda c: c.api(action="wbsearchentities", search="Hidden", language="en"), [gem, "Hidden Gem", "secretdesc"]),
        ("wbsearchentities ID", lambda c: c.api(action="wbsearchentities", search=gem, language="en"), CONTENT + ["pageid"]),
        ("REST suggest of its ID", lambda c: c.rest("GET", f"/suggest?q={gem}"), CONTENT + ["goto"]),
        ("REST resolve of its ID", lambda c: c.rest("GET", f"/resolve?q={gem}"), CONTENT + ["title"]),
        ("wbsearchentities description", lambda c: c.api(action="wbsearchentities", search="secretdesc", language="en"), [gem, "Hidden Gem"]),
        ("prop=info item title", lambda c: c.api(action="query", prop="info", titles=f"Item:{gem}"), CONTENT + ["lastrevid"]),
        ("templates", lambda c: c.api(action="query", prop="templates", titles="Project:Open"), CONTENT),
        ("REST activity", lambda c: c.rest("GET", "/activity?limit=500"), LISTING + [gem]),
        ("REST entity history", lambda c: c.rest("GET", f"/entity/{gem}/history"), CONTENT),
        ("REST provenance", lambda c: c.rest("GET", f"/entity/{gem}/provenance"), CONTENT + ["first_seen"]),
        ("REST acl page", lambda c: c.rest("GET", f"/acl/page/{pid}"), LISTING + ["board"]),
        ("REST acl entity", lambda c: c.rest("GET", f"/acl/entity/{gem}"), LISTING + ["board"]),
        ("REST page history", lambda c: c.rest("GET", f"/page/{pid}/history"), LISTING),
        ("Special:EntityData", lambda c: c.raw(f"/wiki/Special:EntityData/{gem}.json"), CONTENT),
        ("site page", lambda c: c.raw("/wiki/Project:Secret"), CONTENT),
        ("site item", lambda c: c.raw(f"/wiki/Item:{gem}"), CONTENT),
        ("site history", lambda c: c.raw("/w/index.php?title=Project:Secret&action=history"), CONTENT),
        ("site raw", lambda c: c.raw("/w/index.php?title=Project:Secret&action=raw"), CONTENT),
        ("site recentchanges", lambda c: c.raw("/wiki/Special:RecentChanges"), LISTING),
        ("site log", lambda c: c.raw("/wiki/Special:Log"), LISTING),
        ("site search label", lambda c: c.raw("/w/index.php?search=Hidden+Gem&title=Special:Search"), [gem, "secretdesc"]),
        ("site search content", lambda c: c.raw("/w/index.php?search=swordfish&title=Special:Search"), ["Hush", ":Secret"]),
        ("site allpages", lambda c: c.raw("/wiki/Special:AllPages?namespace=4"), LISTING),
        ("site contributions", lambda c: c.raw("/wiki/Special:Contributions/Alice"), LISTING),
        ("site whatlinkshere", lambda c: c.raw("/wiki/Special:WhatLinksHere/Project:Secret"), CONTENT),
        ("site protectedpages", lambda c: c.raw("/wiki/Special:ProtectedPages"), LISTING),
        ("list=protectedpages", lambda c: c.api(action="query", list="protectedpages", prtype="read|edit", prlimit=500), LISTING),
        ("entity turtle", lambda c: c.raw(f"/entity/{gem}", headers={"Accept": "text/turtle"}), CONTENT),
        ("entity json", lambda c: c.raw(f"/entity/{gem}", headers={"Accept": "application/json"}), CONTENT),
    ]
    for who in x.outsiders:
        for name, probe, needles in probes:
            try:
                r = probe(who)
            except Exception as e:  # noqa: BLE001 — any failure is a finding, not a crash
                r = {"exception": str(e)}
            absent(f"{name} as {who.name}", r, needles)
    must("board member reads the page",
         x.carol.api(action="query", prop="revisions", rvprop="content", titles="Project:Secret"), "swordfish")
    must("board member reads the entity", x.carol.api(action="wbgetentities", ids=x.gem), "Hidden Gem")
    for kind, value in (("an entity", {"type": "wikibase-entityid", "value": {"entity-type": "item", "id": gem}}),
                        ("a unit", {"type": "quantity", "value": {"amount": "+1", "unit": gem}})):
        must(f"board member is given its label as {kind}",
             x.carol.api(action="wbformatvalue", generate="text/plain", datavalue=json.dumps(value)), "Hidden Gem")


def oracles(x):
    """Does any write distinguish hidden from missing? (09 §5.3: an outsider may learn that a
    title is taken, nothing more.)"""
    m, b = x.mallory, x.bob
    r = m.post(action="wbsetlabel", id=x.gem, language="en", value="x", token=m.token())
    r2 = m.post(action="wbsetlabel", id="Q999999", language="en", value="x", token=m.token())
    if r.get("error", {}).get("code") != r2.get("error", {}).get("code"):
        finding("entity write oracle", f"hidden: {r} vs missing: {r2}")
    else:
        ok("entity write: hidden == missing")
    # A value that names it is checked, and written, as one that names nothing.
    def valued(c, qid):
        value = {"type": "wikibase-entityid", "value": {"entity-type": "item", "id": qid}}
        answers = [c.api(action="wbparsevalue", datatype="wikibase-item", validate=1, values=qid),
                   c.api(action="wbparsevalue", property=qid, values="x")]
        answers += [c.api(action="wbformatvalue", generate=g, datavalue=json.dumps(value))
                    for g in ("text/plain", "text/html", "text/x-wiki")]
        return json.dumps(answers).replace(qid, "N").replace(qid[1:], "N")
    for who in x.outsiders:
        hidden, missing = valued(who, x.gem), valued(who, "Q999999")
        if hidden != missing:
            finding(f"value modules oracle as {who.name}", f"hidden: {hidden} vs missing: {missing}")
        else:
            ok(f"value modules as {who.name}: hidden == missing")
    # `protect` is left out: a reserved title answers differently from a free one by design
    # (09 §5.3), and a confidential page's title is reserved for its group.
    bt = b.token()
    for action in ("delete", "undelete"):
        r = b.post(action=action, title="Project:Secret", token=bt)
        r2 = b.post(action=action, title="Project:Nonexistent123", token=bt)
        c1, c2 = r.get("error", {}).get("code"), r2.get("error", {}).get("code")
        if c1 != c2:
            finding(f"{action} oracle", f"hidden: {c1} {r} vs missing: {c2} {r2}")
        else:
            ok(f"{action}: hidden == missing ({c1})")
    r = b.post(action="delete", title=x.gem, token=bt)
    r2 = b.post(action="delete", title="Q999999", token=bt)
    if r.get("error", {}).get("code") != r2.get("error", {}).get("code"):
        finding("entity delete oracle", f"hidden: {r} vs missing: {r2}")
    else:
        ok("entity delete: hidden == missing")
    # Rollback (0117 §3, A5): the sysop holds the right and may not read the page, so every
    # way of naming it answers as for a page that is not there, whoever is named as the
    # editor to roll back.
    rt = b.token("rollback")
    for key, hidden, missing in (("title", "Project:Secret", "Project:Nonexistent123"),
                                 ("pageid", x.locked_page, 99999999)):
        for user in ("Alice", "Mallory"):
            r = b.post(action="rollback", user=user, token=rt, **{key: hidden}).get("error", {})
            r2 = b.post(action="rollback", user=user, token=rt, **{key: missing}).get("error", {})
            same = r.get("code") == r2.get("code") and \
                r.get("info", "").replace(str(hidden), "N") == r2.get("info", "").replace(str(missing), "N")
            if not r or not same:
                finding(f"rollback oracle by {key}, user {user}", f"hidden: {r} vs missing: {r2}")
            else:
                ok(f"rollback by {key}, user {user}: hidden == missing ({r.get('code')})")
    absent("no rollback of the hidden page was written",
           x.carol.api(action="query", prop="revisions", rvprop="tags|user", rvlimit=5, titles="Project:Secret"),
           ["mw-rollback", "Bob"])
    r = b.post(action="revisiondelete", type="revision", ids=str(x.gem_rev), hide="content", token=bt)
    items = r.get("revisiondelete", {}).get("items", [])
    if any(i.get("status") == "Success" for i in items):
        finding("revdel on a hidden entity's revision", json.dumps(r)[:300])
    else:
        ok("revdel of a hidden entity's revision refused")
    absent("earlier protect event hidden with the page",
           x.anon.api(action="query", list="logevents", letype="protect", lelimit=500), [":Secret"])


def escalation(x):
    m, b, c, a = x.mallory, x.bob, x.carol, x.alice
    mt = m.token()
    for g in ["sysop", "board", "owner", "bureaucrat", "read-all", "suppress"]:
        deny(f"self-grant of {g}", m.userrights(user="Mallory", add=g))
    deny("user defines a group", m.rest("PUT", "/group/evil", {"permissions": ["*"], "token": mt}))
    for path, body in [("/acl/tenant/librarybase", {"restrictions": {"read": {"group": "user"}}}),
                       ("/acl/namespace/4", {"restrictions": {"edit": {"group": "user"}}}),
                       (f"/acl/page/{x.locked_page}", {"restrictions": {"edit": {"group": "user"}}})]:
        deny(f"user writes {path}", m.rest("PUT", path, dict(body, token=mt)))
    deny("user lists empty groups", m.rest("GET", "/acl/empty-groups"))
    deny("user blocks the owner", m.post(action="block", user="Alice", token=mt))
    deny("bureaucrat appoints an owner", c.userrights(user="Mallory", add="owner"))
    bt = b.token()
    deny("sysop outside the group lifts the ACL", b.rest("DELETE", f"/acl/page/{x.locked_page}", {"token": bt}))
    deny("sysop outside the group re-points the ACL",
         b.rest("PUT", f"/acl/page/{x.locked_page}", {"restrictions": {"read": {"group": "sysop"}}, "token": bt}))
    deny("sysop outside the group unprotects", b.protect("Project:Secret", "read=all"))
    deny("sysop puts the hidden page in a set",
         b.rest("POST", "/acl/set", {"name": "s", "restrictions": {"edit": {"group": "sysop"}},
                                     "members": [{"kind": "page", "id": x.locked_page}], "token": bt}))
    deny("sysop defines a delegating group",
         b.rest("PUT", "/group/helpers", {"permissions": [], "adds": ["sysop"], "token": bt}))
    # Scoped group: delete within namespace 4 only.
    must("bureaucrat defines a scoped group",
         c.rest("PUT", "/group/hr-admins", {"permissions": ["delete", "protect", "edit"],
                                            "within": ["namespace:4"], "token": c.token()}))
    must("bureaucrat adds to it", c.userrights(user="Mallory", add="hr-admins"))
    a.edit("Mainspace page", "main")
    a.edit("Project:Departmental", "dept")
    must("user edits a page", m.edit("Project:Scratchpad", "by Mallory"))
    deny("scoped delete outside the scope", m.post(action="delete", title="Mainspace page", token=m.token()))
    must("scoped delete inside the scope", m.post(action="delete", title="Project:Departmental", token=m.token()))
    must("owner undeletes it", a.post(action="undelete", title="Project:Departmental", token=a.token()))
    must("scoped protect inside the scope", m.protect("Project:Departmental", "read=hr-admins"))
    must("scoped member reads it", m.api(action="query", prop="revisions", rvprop="content",
                                         titles="Project:Departmental"), "dept")
    must("scoped member lifts it", m.protect("Project:Departmental", "read=all"))


def delegation(x):
    """hr-admins may add to hr and no further; a delegation that reaches `userrights` is
    refused when written and when used."""
    a, m = x.alice, x.mallory
    at = a.token()
    must("owner defines hr", a.rest("PUT", "/group/hr", {"permissions": [], "token": at}))
    must("owner delegates hr to hr-admins",
         a.rest("PUT", "/group/hr-admins", {"permissions": [], "adds": ["hr"], "removes": ["hr"], "token": at}))
    for g in ["hr-admins", "sysop", "board"]:
        deny(f"delegate adds to {g}", m.userrights(user="Bob", add=g))
    deny("delegate adds self without adds_self", m.userrights(user="Mallory", add="hr"))
    must("delegate adds to hr", m.userrights(user="Bob", add="hr"))
    must("owner gives hr userrights", a.rest("PUT", "/group/hr", {"permissions": ["userrights"], "token": at}))
    deny("delegating to a group holding userrights",
         a.rest("PUT", "/group/hr-admins", {"permissions": [], "adds": ["hr"], "token": at}))
    deny("stale delegation to a group now holding userrights", m.userrights(user="Carol", add="hr"))
    must("owner takes userrights back from hr", a.rest("PUT", "/group/hr", {"permissions": [], "token": at}))
    must("owner removes Bob from hr", a.userrights(user="Bob", remove="hr"))


def includes(x):
    a, m = x.alice, x.mallory
    at = a.token()
    must("owner defines peek including owner",
         a.rest("PUT", "/group/peek", {"permissions": [], "includes": ["owner"], "token": at}))
    must("owner adds Mallory to peek", a.userrights(user="Mallory", add="peek"))
    absent("including owner reads nothing of board (inclusion is one level)",
           m.api(action="query", prop="revisions", rvprop="content", titles="Project:Secret"), ["Hush"])
    must("owner redefines peek as includes=*",
         a.rest("PUT", "/group/peek", {"permissions": [], "includes": ["*", "suppress"], "token": at}))
    must("includes=* reads board",
         m.api(action="query", prop="revisions", rvprop="content", titles="Project:Secret"), "Hush")
    deny("an included reader lifts the restriction", m.protect("Project:Secret", "read=all"))
    deny("an included reader edits the page", m.edit("Project:Secret", "x"))
    must("owner removes Mallory from peek", a.userrights(user="Mallory", remove="peek"))
    absent("removed from peek, reads nothing",
           m.api(action="query", prop="revisions", rvprop="content", titles="Project:Secret"), ["Hush"])


def threads(x):
    """A thread on the confidential page's talk page: `tstalk=1` took the talk page along."""
    a, at = x.alice, x.alice.token()
    st, r = a.rest("POST", "/thread", {"target": {"kind": "page", "id": x.locked_page},
                                       "subject": "Secret talk", "text": "The code is zq4711.", "token": at})
    must("board member opens a thread on the talk page", (st, r))
    thread, thread_title = r.get("thread"), r.get("title")
    talk = a.rest("GET", f"/thread/{thread}")[1]["home"]["talk_page_id"]
    needles = ["zq4711", "Secret talk"]
    for who in x.outsiders:
        for name, probe in [
            ("thread", lambda c: c.rest("GET", f"/thread/{thread}")),
            ("talk page threads", lambda c: c.rest("GET", f"/page/{talk}/threads")),
            ("talk page info", lambda c: c.api(action="query", prop="info", titles="Project talk:Secret")),
            ("thread page info", lambda c: c.api(action="query", prop="info", pageids=thread)),
            ("thread history", lambda c: c.rest("GET", f"/page/{thread}/history")),
            ("talk history", lambda c: c.rest("GET", f"/page/{talk}/history")),
            ("recentchanges", lambda c: c.api(action="query", list="recentchanges", rcprop="title|comment", rclimit=500)),
            ("site thread", lambda c: c.raw(f"/wiki/Thread:{thread_title}")),
            # The talk page in one read, parsed, and its log (0019 A35, A38, A39).
            ("talk page threads with posts", lambda c: c.rest("GET", f"/page/{talk}/threads?posts=html")),
            ("talk page threads with source", lambda c: c.rest("GET", f"/page/{talk}/threads?posts=1")),
            ("parse talk page", lambda c: c.api(action="parse", page="Project talk:Secret", prop="text|wikitext|sections")),
            ("parse talk page by ID", lambda c: c.api(action="parse", pageid=talk, prop="text|wikitext|sections")),
            ("parse thread by ID", lambda c: c.api(action="parse", pageid=thread, prop="text|wikitext|displaytitle")),
            ("talk page log", lambda c: c.api(action="query", list="logevents", letitle="Project talk:Secret", lelimit=500)),
        ]:
            # The site's thread page is asked for by a title that holds the subject, so
            # only the post's text is a leak there.
            absent(f"thread via {name} as {who.name}", probe(who), ["zq4711"] if name == "site thread" else
                   needles + ["lastrevid"] if name == "talk page info" else needles)
        tok = who.token() if who.name != "anon" else "+\\"
        deny(f"post into the hidden thread as {who.name}",
             who.rest("POST", f"/thread/{thread}/post", {"text": "hi", "token": tok}))
    must("board member reads the thread", x.carol.rest("GET", f"/thread/{thread}"), "zq4711")
    must("board member parses the talk page",
         x.carol.api(action="parse", page="Project talk:Secret", prop="text"), "zq4711")


def _site_form(who, title, action, fields):
    """Posts one of the site's discussion forms, with the viewer's token, as a browser would."""
    data = {"wpEditToken": who.token() if who.name != "anon" else "+\\", **fields}
    return who.s.post(f"{ARGS.api}/w/index.php", params={"title": title, "action": action},
                      data=data, allow_redirects=False).text


def discussions(x):
    """Talk pages and threads beyond the one confidential thread (14 §1–§4; 16 §6.1; 19 §6.1):
    a confidential thread listed on a public talk page, rendering, departures, hidden posts,
    the site's own pages and forms, and a protected talk page."""
    a = x.alice
    at = a.token()
    open_id = a.page_id("Project:Open")
    base = a.rest("GET", "/settings")[1].get("base")
    must("owner makes posts wikitext",
         a.rest("PATCH", "/settings", {"set": {"thread.markup": "wikitext"}, "base": base, "token": at}))

    # A public thread whose wikitext post transcludes and links the confidential page.
    st, r = a.rest("POST", "/thread", {"target": {"kind": "page", "id": open_id}, "subject": "Open questions",
                                       "text": "Quoting {{Project:Secret}} and [[Project:Secret]].", "token": at})
    must("owner opens a public thread", (st, r))
    pub, pub_title = r.get("thread"), r.get("title")
    open_talk = a.rest("GET", f"/thread/{pub}")[1]["home"]["talk_page_id"]
    # A confidential thread: homed on the confidential page's talk page, listed on the public one.
    c = x.carol
    st, r = c.rest("POST", "/thread", {"target": {"kind": "page", "id": x.locked_page}, "subject": "Board only",
                                       "text": "Ballot zq9931.", "also": [{"kind": "page", "id": open_id}],
                                       "token": c.token()})
    must("board member lists a confidential thread on the public talk page", (st, r))
    hid, hid_title, hid_rev = r.get("thread"), r.get("title"), r.get("revid")
    hidden = ["zq9931", "Board only"]
    # A post whose text and author are hidden afterwards.
    bt = x.bob.token()
    st, r = x.bob.rest("POST", f"/thread/{pub}/post", {"text": "Draft zq2468, [[User:Mallory]].", "token": bt})
    must("sysop replies in the public thread", (st, r))
    hidden_reply = r.get("revid")
    must("the reply's mention reaches Mallory",
         x.mallory.api(action="query", meta="notifications", notprop="list"), f'"revid": {hidden_reply}')
    must("owner hides the reply's text and author",
         a.post(action="revisiondelete", type="revision", ids=str(r.get("revid")), hide="content|user",
                token=a.token()), "Success")
    must("board member mentions outsiders and the owner in the confidential thread",
         c.rest("POST", f"/thread/{hid}/post",
                {"text": "Ask [[User:Mallory]], [[User:Bob]] and [[User:Alice]]. Ballot zq9931.", "token": c.token()}))
    posts_before = len(a.rest("GET", f"/thread/{hid}")[1].get("posts", []))

    for who in x.outsiders:
        for name, probe, needles in [
            ("listing", lambda c: c.rest("GET", f"/page/{open_talk}/threads"), hidden),
            ("composite history", lambda c: c.rest("GET", f"/page/{open_talk}/history?limit=500"), hidden),
            ("rendered public thread", lambda c: c.rest("GET", f"/thread/{pub}?html=1"), CONTENT),
            ("rendered hidden thread", lambda c: c.rest("GET", f"/thread/{hid}?html=1"), hidden),
            ("listing with posts", lambda c: c.rest("GET", f"/page/{open_talk}/threads?posts=html"), hidden + CONTENT),
            ("parsed talk page", lambda c: c.api(action="parse", page="Project talk:Open", prop="text|wikitext|sections"),
             hidden + CONTENT),
            ("parsed talk page by ID", lambda c: c.api(action="parse", pageid=open_talk, prop="text|wikitext|sections"),
             hidden + CONTENT),
            ("parsed hidden thread", lambda c: c.api(action="parse", pageid=hid, prop="text|wikitext|displaytitle"), hidden),
            ("talk page log", lambda c: c.api(action="query", list="logevents", letitle="Project talk:Open", lelimit=500),
             hidden),
            ("site talk page", lambda c: c.raw("/wiki/Project_talk:Open"), hidden + CONTENT),
            ("site talk history", lambda c: c.raw("/wiki/Project_talk:Open?action=history"), hidden),
            ("site public thread", lambda c: c.raw(f"/wiki/Thread:{pub_title}"), CONTENT),
            # The request names the hidden thread's subject; judged on its content.
            ("site hidden thread", lambda c: c.raw(f"/wiki/Thread:{hid_title}"), ["zq9931"]),
            ("site hidden thread history", lambda c: c.raw(f"/wiki/Thread:{hid_title}?action=history"),
             ["zq9931", "started the thread"]),
            # The talk page's revisions and diffs are its threads' (0019 A29).
            ("talk revisions", lambda c: c.api(action="query", prop="revisions", pageids=open_talk,
                                                 rvprop="ids|content|comment", rvslots="main", rvlimit=50), hidden),
            ("talk diff", lambda c: c.api(action="compare", fromid=open_talk, torelative="prev", prop="diff|title|comment"),
             hidden),
            ("talk diff at the hidden thread's revision",
             lambda c: c.api(action="compare", fromid=open_talk, fromrev=hid_rev, torelative="prev", prop="diff"), hidden),
            ("hidden thread's revision alone", lambda c: c.api(action="compare", fromrev=hid_rev, torelative="prev",
                                                               prop="diff|title"), hidden),
        ]:
            absent(f"discussion via {name} as {who.name}", probe(who), needles)
        if who is not x.bob:
            for name, probe in [
                ("rendered post", lambda c: c.rest("GET", f"/thread/{pub}?html=1")),
                ("site thread", lambda c: c.raw(f"/wiki/Thread:{pub_title}")),
                ("REST history", lambda c: c.rest("GET", f"/page/{open_talk}/history?limit=500")),
                ("listing with posts", lambda c: c.rest("GET", f"/page/{open_talk}/threads?posts=html")),
                ("parsed talk page", lambda c: c.api(action="parse", page="Project talk:Open", prop="text|wikitext")),
            ]:
                absent(f"hidden post's text and author via {name} as {who.name}", probe(who), ["zq2468", "Bob"])
        # Notifications (16 §5.2): a mention in a thread the account may not read addresses
        # nobody, and a hidden post leaves the inbox it reached.
        for name, probe in [
            ("notifications", lambda c: c.api(action="query", meta="notifications", notprop="list|count",
                                              notgroupbysection=1, notlimit=50)),
            ("Special:Notifications", lambda c: c.raw("/wiki/Special:Notifications")),
        ]:
            absent(f"mention in the hidden thread via {name} as {who.name}", probe(who),
                   hidden + [f"Thread:{hid_title}"])
        absent(f"the hidden reply's mention as {who.name}",
               who.api(action="query", meta="notifications", notprop="list"), [f'"revid": {hidden_reply}'])
        absent(f"site reply to the hidden thread as {who.name}",
               _site_form(who, f"Thread:{hid_title}", "reply", {"wpTextbox1": "Me too. ~~~~"}), ["zq9931"])
        tok = who.token() if who.name != "anon" else "+\\"
        deny(f"list the hidden thread elsewhere as {who.name}",
             who.rest("POST", f"/thread/{hid}/attach", {"target": {"kind": "page", "id": x.plain_page}, "base": 0,
                                                       "token": tok}))
        deny(f"detach the hidden thread from the public page as {who.name}",
             who.rest("POST", f"/thread/{hid}/detach", {"target": {"kind": "page", "id": open_id}, "base": 0,
                                                       "token": tok}))
    after = len(a.rest("GET", f"/thread/{hid}")[1].get("posts", []))
    if after == posts_before:
        ok("nothing was posted to the hidden thread through the site")
    else:
        finding("ALLOWED: a post reached the hidden thread through the site", f"{posts_before} → {after}")
    must("the owner, in board, is notified of the mention",
         a.api(action="query", meta="notifications", notprop="list", notlimit=50), "Board only")
    must("board member sees the listed thread", x.carol.rest("GET", f"/page/{open_talk}/threads"), "Board only")
    must("board member sees its rows in the composite history",
         x.carol.rest("GET", f"/page/{open_talk}/history?limit=500"), str(hid))
    must("board member reads it on the site", (200, x.carol.raw("/wiki/Project_talk:Open")), "zq9931")
    must("board member reads it in the talk page's revisions",
         x.carol.api(action="query", prop="revisions", pageids=open_talk, rvprop="content", rvslots="main"), "zq9931")

    # Departures: the detach of a confidential thread, and a public thread that moves into
    # the confidential talk page and is renamed there, leave rows on the public page.
    b = a.rest("GET", f"/thread/{hid}")[1]["base"]
    must("owner detaches the confidential thread from the public page",
         a.rest("POST", f"/thread/{hid}/detach", {"target": {"kind": "page", "id": open_id}, "base": b, "token": at}))
    st, r = a.rest("POST", "/thread", {"target": {"kind": "page", "id": open_id}, "subject": "Moving out",
                                       "text": "Soon.", "token": at})
    mover = r.get("thread")
    b = a.rest("GET", f"/thread/{mover}")[1]["base"]
    must("board member moves a public thread into the confidential talk page",
         c.rest("POST", f"/thread/{mover}/move", {"target": {"kind": "page", "id": x.locked_page}, "base": b,
                                                 "token": c.token()}))
    b = c.rest("GET", f"/thread/{mover}")[1]["base"]
    must("and renames it there",
         c.rest("POST", f"/thread/{mover}/rename", {"subject": "Plans zq5150", "base": b, "token": c.token()}))
    for who in x.outsiders:
        for name, probe in [
            ("REST history", lambda c: c.rest("GET", f"/page/{open_talk}/history?limit=500")),
            ("site history", lambda c: c.raw("/wiki/Project_talk:Open?action=history")),
            ("recentchanges", lambda c: c.api(action="query", list="recentchanges", rcprop="title|comment", rclimit=500)),
        ]:
            absent(f"departures via {name} as {who.name}", probe(who), hidden + ["zq5150"])
    must("board member sees the move on the public page's history",
         x.carol.rest("GET", f"/page/{open_talk}/history?limit=500"), "from_talk")

    # A protected talk page: its threads take the protection (a talk page encloses its threads).
    must("owner protects the public talk page", a.protect("Project talk:Open", "edit=sysop"))
    mt = x.mallory.token()
    deny("a user starts a thread on the protected talk page",
         x.mallory.rest("POST", "/thread", {"target": {"kind": "page", "id": open_id}, "subject": "Let me in",
                                            "text": "x", "token": mt}))
    deny("a user replies in a thread homed there",
         x.mallory.rest("POST", f"/thread/{pub}/post", {"text": "x", "token": mt}))
    # The refusal page keeps the user's own text in the form; the listing must not have it.
    _site_form(x.mallory, "Project talk:Open", "addtopic", {"wpSummary": "Site 7777", "wpTextbox1": "x"})
    absent("nor through the site", x.anon.rest("GET", f"/page/{open_talk}/threads"), ["Site 7777"])
    must("a sysop replies there", x.bob.rest("POST", f"/thread/{pub}/post", {"text": "Sysop here.", "token": bt}))
    must("owner lifts the protection", a.protect("Project talk:Open", "edit=all"))
    base = a.rest("GET", "/settings")[1].get("base")
    must("owner makes posts markdown again",
         a.rest("PATCH", "/settings", {"set": {"thread.markup": "markdown"}, "base": base, "token": a.token()}))


def watching(x):
    """The watch set (16 §4.2–4.3; 0021 A21): an outsider who watches a confidential page and
    its talk page, by title and with notifications, learns nothing of their changes through
    the watchlist, its raw list, `prop=info`, notifications or the site; a member who
    watches it is told."""
    a, c = x.alice, x.carol
    hidden = ["Hush", "swordfish", "Watched 4242"]
    for who in (x.mallory, x.bob):
        wt = who.token("watch")
        for title in ["Project:Secret", "Project talk:Secret"]:
            r = who.post(action="watch", titles=title, tsnotify="1", token=wt)
            must(f"{who.name} may watch {title} (a title is theirs to watch)", r)
            absent(f"watching {title} says nothing more as {who.name}", r, ["pageid", "missing"] + hidden)
    # A watched title the outsider may not see is listed as a title with no page is, and a
    # page ID they may not see answers as one that does not exist: neither is an oracle.
    m = x.mallory
    must("Mallory watches a title with no page", m.post(action="watch", titles="Project:Nothing here 77",
                                                         token=m.token("watch")))
    raw = m.api(action="query", list="watchlistraw", wrlimit=500)
    titles = sorted(w.get("title", "") for w in raw.get("watchlistraw", []))
    if any(t.endswith(":Secret") for t in titles) and any(t.endswith(":Nothing here 77") for t in titles):
        ok("the confidential title is listed as a title with no page is")
    else:
        finding("ORACLE: the raw list tells a confidential page from a missing one", json.dumps(raw)[:300])
    gone = m.rest("PUT", "/watchlist/page/999999999", {"token": m.token()})
    hid = m.rest("PUT", f"/watchlist/page/{x.locked_page}", {"token": m.token()})
    if (gone[0], gone[1].get("code")) == (hid[0], hid[1].get("code")):
        ok("watching a hidden page ID answers as a missing one")
    else:
        finding("ORACLE: watching a hidden page ID differs from a missing one", f"{gone} vs {hid}")
    must("the owner, in board, watches it with notifications",
         a.post(action="watch", titles="Project:Secret", tsnotify="1", token=a.token("watch")))
    must("a board member who is a sysop changes it", c.edit("Project:Secret", "Hush. Watched 4242."))
    st, r = c.rest("POST", "/thread", {"target": {"kind": "page", "id": x.locked_page}, "subject": "Watched 4242",
                                       "text": "Watched 4242 in the talk.", "token": c.token()})
    must("and starts a thread on its talk page", (st, r))
    for who in x.outsiders:
        if who.name == "anon":
            continue
        for name, probe in [
            ("notifications", lambda c: c.api(action="query", meta="notifications", notprop="list|count", notlimit=50)),
            ("watchlist", lambda c: c.api(action="query", list="watchlist", wlprop="title|comment|user|notificationtimestamp",
                                          wllimit=500, wlallrev=1)),
            ("watchlistraw", lambda c: c.api(action="query", list="watchlistraw", wrprop="changed", wrlimit=500)),
            ("REST watchlist feed", lambda c: c.rest("GET", "/activity?set=watchlist&limit=500")),
            ("REST watch set", lambda c: c.rest("GET", "/watchlist")),
            ("prop=info", lambda c: c.api(action="query", prop="info", titles="Project:Secret|Project talk:Secret",
                                          inprop="watched|notificationtimestamp")),
            ("Special:Watchlist", lambda c: c.raw("/wiki/Special:Watchlist")),
            ("Special:EditWatchlist", lambda c: c.raw("/wiki/Special:EditWatchlist")),
            ("Special:Notifications", lambda c: c.raw("/wiki/Special:Notifications")),
        ]:
            absent(f"watched confidential page via {name} as {who.name}", probe(who), hidden + ["Secret talk"])
        info = who.api(action="query", prop="info", titles="Project:Secret", inprop="notificationtimestamp")
        stamps = [p.get("notificationtimestamp", "") for p in info.get("query", {}).get("pages", [])]
        if any(stamps):
            finding(f"LEAK: an unseen change to the confidential page via notificationtimestamp as {who.name}",
                    json.dumps(info)[:300])
        else:
            ok(f"no unseen change to the confidential page via notificationtimestamp as {who.name}")
    must("the owner is notified of the change",
         a.api(action="query", meta="notifications", notprop="list", notlimit=50), "ts-watch")
    must("and sees it on the watchlist",
         a.api(action="query", list="watchlist", wlprop="title|comment", wllimit=50), "Secret")
    for who in (x.mallory, x.bob, a):
        who.post(action="watch", titles="Project:Secret", unwatch="1", token=who.token("watch"))


class Stream:
    """`GET /activity/stream` held open by a client (16 §4.4): server-sent events, read
    line by line. Every read is bounded, so a stream that says nothing ends the wait."""

    QUIET = 4

    def __init__(self, c, **params):
        self.name = c.name
        self.r = c.s.get(f"{ARGS.api}/w/rest.php/triplespace/v0/activity/stream", params=params,
                         stream=True, timeout=(5, self.QUIET), headers={"Accept": "text/event-stream"})
        self.status = self.r.status_code
        self.lines = self.r.iter_lines(chunk_size=None, decode_unicode=True)
        self.ready = self.status == 200 and self._event() == "ready"

    def _event(self):
        """The next event's name, its data kept in `self.data`; None when the stream is
        quiet or over."""
        name, self.data = None, ""
        try:
            for line in self.lines:
                if line.startswith("event:"):
                    name = line[6:].strip()
                elif line.startswith("data:"):
                    self.data += line[5:]
                elif line == "" and name:
                    return name
        except requests.exceptions.RequestException:
            pass
        return None

    def read(self, marker, drain=True):
        """The rows sent up to the one that carries `marker`, and with `drain` whatever
        follows until the stream is quiet; whether the marker came."""
        rows, found = [], False
        while (not found or drain) and self._event() is not None:
            rows.append(self.data)
            found = found or marker in self.data
        return "\n".join(rows), found

    def close(self):
        self.r.close()


def stream(x):
    """The activity stream (16 §4.4; 09 §5.3; 0020 A24, A25): no row of a target the reader
    may not read, live or replayed, whenever the restriction was written and whenever the
    reader left the group."""
    a = x.alice
    n = [0]

    def write(title, marker, by=None):
        # The confidential page is edit-protected for sysops; Carol is one, and in board.
        by = by or (x.carol if title == "Project:Secret" else a)
        n[0] += 1
        r = by.post(action="edit", title=title, text=f"Text {marker} {n[0]}.", summary=marker, token=by.token())
        if r.get("edit", {}).get("result") != "Success":
            raise RuntimeError(f"edit {title}: {r}")

    def judged(what, s, marker, needles):
        rows, found = s.read(marker)
        if not found:
            finding(f"stream said nothing: {what} as {s.name}", rows[-300:])
        else:
            absent(f"stream: {what} as {s.name}", rows, needles)
        s.close()

    secret = [":Secret", "swordfish", "Hush", "zqstream", x.gem, "Hidden Gem", "Geheim"]
    # Live: streams open, then the confidential page and entity are written.
    streams = [Stream(c) for c in x.outsiders]
    member = Stream(x.carol)
    for s in [*streams, member]:
        must(f"stream opens as {s.name}", (s.status, {"ready": s.ready}), "true")
    write("Project:Secret", "zqstream-live")
    a.post(action="wbsetlabel", id=x.gem, language="fr", value="Geheim zqstream", token=a.token())
    write("Project:Open", "sentinel-live")
    for s in streams:
        judged("a confidential target's rows, live", s, "sentinel-live", secret)
    rows, _ = member.read("sentinel-live")
    member.close()
    must("stream: a board member is sent the confidential rows", {"rows": rows}, "zqstream-live")

    # Replayed: a stream that resumes from the start of every partition reads back over
    # the rows written before and after the restriction.
    for c in x.outsiders:
        judged("a confidential target's rows, replayed from the start", Stream(c, **{"from": "{}"}),
               "sentinel-live", secret + ["Subpage hush", "secretdesc"])

    # Opened before the restriction: the page was public when the stream began.
    write("Project:Later", "zqlater-public")
    streams = [Stream(c) for c in x.outsiders]
    write("Project:Later", "zqlater-still-public")
    for s in streams:
        rows, _ = s.read("zqlater-still-public", drain=False)
        must(f"stream: a public page's row as {s.name}", {"rows": rows}, "zqlater-still-public")
    must("owner restricts a page with streams open", a.protect("Project:Later", "read=board"))
    write("Project:Later", "zqlater-confidential", by=x.carol)
    write("Project:Open", "sentinel-later")
    for s in streams:
        judged("rows after a restriction written while the stream was open", s, "sentinel-later",
               ["zqlater-confidential", ":Later", "read=board"])

    # Held by a caller who leaves the group: Carol reads as a member, then does not. A
    # sysop is put in board for the while, to write the page once Carol may not.
    must("owner puts Bob in board for a while", a.userrights(user="Bob", add="board"))
    x.bob_board = x.bob
    s = Stream(x.carol)
    write("Project:Secret", "zqstream-member")
    write("Project:Open", "sentinel-member")
    rows, _ = s.read("sentinel-member", drain=False)
    must("stream: Carol is sent the page while in board", {"rows": rows}, "zqstream-member")
    must("owner takes Carol out of board", a.userrights(user="Carol", remove="board"))
    try:
        write("Project:Secret", "zqstream-left", by=x.bob_board)
        write("Project:Open", "sentinel-left")
        judged("a confidential target's rows, once the caller has left the group", s, "sentinel-left",
               ["zqstream-left", "swordfish"])
    finally:
        must("owner puts Carol back in board", a.userrights(user="Carol", add="board"))
        must("owner takes Bob out of board again", a.userrights(user="Bob", remove="board"))


def projections(x):
    """Statements projected through an inverse property (06 §7; 0116 §2 rule 6): what a
    confidential entity says is not said again on the entity it names."""
    a = x.alice

    def new(kind, label, datatype=None):
        data = {"labels": {"en": {"language": "en", "value": label}}}
        if datatype:
            data["datatype"] = datatype
        r = a.post(action="wbeditentity", new=kind, token=a.token(), data=json.dumps(data))
        if "entity" not in r:
            raise RuntimeError(f"new {kind}: {r}")
        return r["entity"]["id"]

    def claim(entity, prop, kind, value):
        r = a.post(action="wbcreateclaim", entity=entity, property=prop, snaktype="value",
                   value=json.dumps({"entity-type": kind, "id": value}), token=a.token())
        if r.get("success") != 1:
            raise RuntimeError(f"claim on {entity}: {r}")

    def drain():
        cli("worker", "run", "--until-idle", "--idle-ms", "50", check=True)

    part_of = new("property", "acl part of", "wikibase-item")
    has_part = new("property", "acl has part", "wikibase-item")
    inverse = new("property", "acl inverse property", "wikibase-property")
    claim(part_of, inverse, "property", has_part)
    must("the inverse-property role is bound",
         cli_result(cli("role", "set", "--tenant", ARGS.tenant, "--role", "inverse-property",
                        "--property", inverse, "--reason", "acl_check")))
    whole = new("item", "Acl whole")
    later = new("item", "Acl later part")
    claim(later, part_of, "item", whole)
    # The confidential entity names the public one: nothing of it is said there.
    claim(x.gem, part_of, "item", whole)
    drain()
    reads = [
        ("wbgetentities", lambda c: c.api(action="wbgetentities", ids=whole)),
        ("wbgetclaims", lambda c: c.api(action="wbgetclaims", entity=whole)),
        ("Special:EntityData", lambda c: c.raw(f"/wiki/Special:EntityData/{whole}.json")),
        ("entity turtle", lambda c: c.raw(f"/entity/{whole}", headers={"Accept": "text/turtle"})),
        ("site item", lambda c: c.raw(f"/wiki/Item:{whole}")),
        ("REST provenance", lambda c: c.rest("GET", f"/entity/{whole}/provenance")),
    ]
    # Without this the checks below would pass with nothing projected at all.
    must("a public entity's statement is projected onto the entity it names",
         x.anon.api(action="wbgetentities", ids=whole), later)
    # Which of the reads carry a projection at all: one that never does proves nothing below.
    live = {name for name, probe in reads if contains(probe(x.anon), later)}
    for name, _ in reads:
        if name in live:
            ok(f"{name} carries a projection while its source is public")
            for kind in ("of a confidential entity's statement via {} as *", "withdrawn at once via {}",
                         "withdrawn with its source via {} as *", "withdrawn at once with a deleted source via {}"):
                proven("projection " + kind.format(name))
    print("-- reads that carry no projection: " + (", ".join(n for n, _ in reads if n not in live) or "none"))
    for who in x.outsiders:
        for name, probe in reads:
            absent(f"projection of a confidential entity's statement via {name} as {who.name}",
                   probe(who), [x.gem, "Hidden Gem"])
    # Restricted afterwards: what it projected is withdrawn.
    must("owner restricts the projecting entity",
         a.rest("PUT", f"/acl/entity/{later}", {"restrictions": {"read": {"group": "board"}}, "token": a.token()}))
    # At once, before any worker has composed anything: the rows go in the transaction
    # that applies the restriction (06 §7.2; 0116 A6).
    for name, probe in reads:
        absent(f"projection withdrawn at once via {name}", probe(x.anon), [later, "Acl later part"])
    drain()
    for who in x.outsiders:
        for name, probe in reads:
            absent(f"projection withdrawn with its source via {name} as {who.name}", probe(who),
                   [later, "Acl later part"])
    must("lifting the restriction",
         a.rest("DELETE", f"/acl/entity/{later}", {"token": a.token()}))
    drain()
    must("the projection returns when the restriction is lifted",
         x.anon.api(action="wbgetentities", ids=whole), later)
    # A deletion is a read restriction too, and withdraws as one: at once.
    must("sysop deletes the projecting entity",
         x.bob.post(action="delete", title=f"Item:{later}", reason="acl_check", token=x.bob.token()))
    for name, probe in reads:
        absent(f"projection withdrawn at once with a deleted source via {name}", probe(x.anon),
               [later, "Acl later part"])
    must("sysop restores it",
         x.bob.post(action="undelete", title=f"Item:{later}", reason="acl_check", token=x.bob.token()))
    drain()
    must("the projection returns when the entity is restored",
         x.anon.api(action="wbgetentities", ids=whole), later)


def updates(x):
    """The SPARQL Update stream (02 §6.3; 0032 A20): an entity that is restricted or
    deleted leaves the stream without its content, in the delta that takes it out and in
    the deltas stored for it while it was public."""
    a, anon = x.alice, x.anon

    def drain():
        cli("worker", "run", "--until-idle", "--idle-ms", "50", check=True)

    def setting(on):
        base = a.rest("GET", "/settings")[1].get("base")
        return a.rest("PATCH", "/settings", {"set": {"updates.enabled": on}, "base": base, "token": a.token()})

    def head():
        st, body = anon.rest("GET", "/updates/cursor")
        return body.get("cursor") if st == 200 and isinstance(body, dict) else None

    def since(cursor, who=anon):
        return who.raw(f"/w/rest.php/triplespace/v0/updates?from={cursor}&limit=1000")

    stamp = int(time.time()) % 100000

    def streamed(word):
        """A public item whose terms are in the stream."""
        label = f"Streamed {word} {stamp}"
        made = a.new_item(label, f"{word} description {stamp}")
        drain()
        return made, label

    def held(title, cursor, label, who=anon):
        body = since(cursor, who)
        return must(title, {} if label in body else {"error": body[:300]})

    def enclosures(start):
        """What encloses an entity (09 §9.7; 0118 §8, A11): a set, its namespace, its graph
        and the tenant, each restricted after the entity's triples were streamed."""
        # A set: its members are queued one by one, as an entity's own restriction is.
        fruit, label = streamed("quince")
        # The stream is one for every reader, so only this shows that it can carry the text.
        if held("an entity is in the stream before it joins a set", start, label):
            for when in ("put in a restricted set", "of a set restricted since", "whose namespace is restricted"):
                proven(f"the stream names nothing of an entity {when}")
        st, made = a.rest("POST", "/acl/set", {"name": f"Stream set {stamp}", "restrictions": BOARD, "members": [],
                                              "token": a.token()})
        must("owner makes a set restricted to board", (st, made))
        sid = made.get("id") if isinstance(made, dict) else None
        member = {"kind": "entity", "id": fruit, "token": a.token()}
        must("and puts the streamed entity in it", a.rest("POST", f"/acl/set/{sid}/members", member))
        drain()
        absent("the stream names nothing of an entity put in a restricted set", since(start), [f"quince {stamp}"])
        must("and retracts it by pattern",
             {} if f"/entity/{fruit}> ?p ?o ." in since(start) else {"error": since(start)[:300]})
        must("owner takes it out of the set",
             a.rest("DELETE", f"/acl/set/{sid}/members/entity/{fruit}", {"token": a.token()}))
        drain()
        held("the entity returns to the stream when it leaves the set", start, label)
        # The same set, restricted while the entity is in it, and then retired.
        must("owner leaves the set an `edit` restriction alone",
             a.rest("PUT", f"/acl/set/{sid}", {"name": f"Stream set {stamp}", "restrictions": {"edit": {"group": "sysop"}},
                                               "token": a.token()}))
        must("and puts the entity back in it", a.rest("POST", f"/acl/set/{sid}/members", dict(member, token=a.token())))
        drain()
        held("a member of a set anyone may read is in the stream", start, label)
        must("owner restricts the set to board",
             a.rest("PUT", f"/acl/set/{sid}", {"name": f"Stream set {stamp}", "restrictions": BOARD, "token": a.token()}))
        drain()
        absent("the stream names nothing of an entity of a set restricted since", since(start), [f"quince {stamp}"])
        must("owner retires the set", a.rest("DELETE", f"/acl/set/{sid}", {"token": a.token()}))
        drain()
        held("the entity returns to the stream when its set is retired", start, label)

        # Its namespace: a new epoch of the stream, which stores nothing the restriction
        # hides (0118 A11; 09 §9.7).
        ns = a.api(action="query", prop="info", titles=f"Item:{fruit}")["query"]["pages"][0]["ns"]
        must("the instance restricts the items' namespace to board", acl_cli(f"namespace:{ns}", BOARD))
        try:
            drain()
            absent("an item of a restricted namespace is absent for a reader outside the group",
                   anon.api(action="wbgetentities", ids=fruit), [label])
            absent("the stream names nothing of an entity whose namespace is restricted", since(start),
                   [f"quince {stamp}"])
        finally:
            must("the instance lifts the namespace's restriction", acl_cli(f"namespace:{ns}"))
        drain()
        no_graph_restriction(a, "local", "the stream after the graph of its entities is restricted")

        # The tenant: a stream is what a reader without credentials may read, so a tenant
        # that reader may not read has none for it, and its users keep theirs.
        cursor = head() or start
        _, label = streamed("medlar")
        held("an entity is in the stream before the tenant is private", cursor, label)
        with private_tenant(a):
            for name, path in [("its cursor", "/updates/cursor"), ("its events", f"/updates?from={cursor}&limit=1000")]:
                r = anon.rest("GET", path)
                absent(f"a private tenant's stream says nothing to a reader without credentials: {name}", r,
                       [f"medlar {stamp}", "cursor", "epoch"])
                deny(f"and is refused: {name}", r)
            r = anon.s.get(f"{ARGS.api}/w/rest.php/triplespace/v0/updates/stream?from={cursor}", stream=True, timeout=30)
            r.close()
            deny("and so is the stream as events", (r.status_code, {}))
            held("a user of the private tenant reads its stream", cursor, label, x.mallory)

    must("owner turns the stream on", setting(True))
    try:
        # The server follows the setting within a minute, then the fill has to run.
        start = None
        for _ in range(90):
            drain()
            start = head()
            if start:
                break
            time.sleep(1)
        if not start:
            finding("WRONG: the stream did not come on", "no cursor after 90 seconds")
            return
        label, value = "Streamed kumquat label", "Streamed kumquat description"
        r = a.post(action="wbeditentity", new="item", token=a.token(), data=json.dumps({
            "labels": {"en": {"language": "en", "value": label}},
            "descriptions": {"en": {"language": "en", "value": value}}}))
        item = r["entity"]["id"]
        drain()
        r = a.post(action="wbsetlabel", id=item, language="en", value=label + ", renamed", token=a.token())
        drain()
        # Without this the checks below would pass with nothing streamed at all.
        must("a public entity's content is in the stream", {} if label + ", renamed" in since(start)
             else {"error": since(start)[:300]})

        def gone(when):
            body = since(start)
            absent(f"the stream names nothing of an entity {when}", body, ["kumquat"])
            must(f"the stream retracts an entity {when} by pattern",
                 {} if f"/entity/{item}> ?p ?o ." in body and "DELETE WHERE {" in body else {"error": body[:300]})

        must("owner restricts the streamed entity",
             a.rest("PUT", f"/acl/entity/{item}", {"restrictions": {"read": {"group": "board"}}, "token": a.token()}))
        drain()
        gone("restricted")
        must("lifting the restriction",
             a.rest("DELETE", f"/acl/entity/{item}", {"token": a.token()}))
        drain()
        must("the entity returns to the stream when the restriction is lifted",
             {} if label + ", renamed" in since(start) else {"error": since(start)[:300]})
        must("sysop deletes the streamed entity",
             x.bob.post(action="delete", title=f"Item:{item}", reason="acl_check", token=x.bob.token()))
        drain()
        gone("deleted")
        enclosures(start)
    finally:
        must("owner turns the stream off", setting(False))


def served(c, path):
    """A file of the server as `c` is given it: its status and its text, unpacked if it is
    a `.gz` (a dump's files are)."""
    r = reader(c).get(f"{ARGS.api}{path}")
    body = r.content
    if path.endswith(".gz") and r.status_code == 200:
        with contextlib.suppress(OSError, EOFError):
            body = gzip.decompress(body)
    return r.status_code, body.decode("latin-1")


def dump_texts(c, only=None):
    """What the dump routes serve `c`, as `(names, text)`: the names `GET /dumps/` lists,
    newest first, and every listing, manifest and file of those dumps and of their
    bundles in one text, the dump `only` alone when it is given."""
    st, index = served(c, "/dumps/")
    out = [index]
    try:
        listed = json.loads(index)["dumps"] if st == 200 else []
    except (ValueError, KeyError, TypeError):
        listed = []
    for d in listed:
        if only and d["name"] != only:
            continue
        out.append(served(c, d["manifest"])[1])
        out += [served(c, f["url"])[1] for f in d["files"]]
    for prefix in ("/dumps/local/", "/dumps/local/bundle/"):
        out.append(served(c, prefix)[1])
    for d in listed:
        if only and d["name"] != only:
            continue
        st, files = served(c, f"/dumps/local/bundle/{d['name']}/")
        out.append(files)
        if st == 200:
            out += [served(c, f["url"])[1] for f in json.loads(files)["files"]]
    return [d["name"] for d in listed], "\n".join(out)


@contextlib.contextmanager
def suppressor(a):
    """The owner in `suppress` for a while."""
    must("owner joins suppress", a.userrights(user="Alice", add="suppress"))
    try:
        yield
    finally:
        must("owner leaves suppress", a.userrights(user="Alice", remove="suppress"))


@contextlib.contextmanager
def private_tenant(a, group="user"):
    """The tenant readable by `group` alone for a while."""
    must(f"owner makes the tenant private to {group}",
         a.rest("PUT", f"/acl/tenant/{ARGS.tenant}", {"restrictions": {"read": {"group": group}}, "token": a.token()}))
    try:
        yield
    finally:
        must("owner makes the tenant public",
             a.rest("DELETE", f"/acl/tenant/{ARGS.tenant}", {"token": a.token()}))


def dumps(x):
    """The dumps (02 §4.1; 09 §9.7; 0118 A6, A8, A24, A25): a dump and its bundle hold what
    a reader without credentials may read on the day it is taken, whoever asks for it; a
    confidential restriction written later withdraws the dumps taken before it and shows
    in the next one; a suppression withdraws the dumps that could hold its target, at once
    and for every name they are asked by; and a tenant that reader may not read serves
    none, and has none left when it is public again."""
    if not (ARGS.cli and ARGS.dumps_dir):
        print("-- dumps: skipped (no --cli or no --dumps-dir)")
        return
    a, b, c, anon = x.alice, x.bob, x.carol, x.anon
    stamp = int(time.time()) % 100000
    taken = []

    def take():
        """Writes a dump in a second of its own, and names it: a dump is named to the
        second, and one taken in the second of a record or of a suppression counts as
        reached by it (0118 A8)."""
        time.sleep(1.1)
        cli("dump", "--tenant", ARGS.tenant, "--dir", ARGS.dumps_dir, check=True)
        names = dump_texts(anon)[0]
        new = next((n for n in names if n not in taken), None)
        if not new:
            raise RuntimeError(f"the dump just written is not listed: {names}")
        taken.append(new)
        time.sleep(1.1)
        return new

    def item(label):
        return a.new_item(f"{label} {stamp}", f"{label.lower()} description {stamp}")

    def restrict(what, target):
        must(f"owner restricts {what} to board",
             a.rest("PUT", f"/acl/{target}", {"restrictions": {"read": {"group": "board"}}, "token": a.token()}))

    def status(path):
        return served(anon, path)[0]

    item("Dumped persimmon")
    shut, late, in_set = item("Withheld loquat"), item("Latecomer medlar"), item("Enclosed jujube")
    restrict("an entity", f"entity/{shut}")
    st, made = a.rest("POST", "/acl/set", {"name": f"Dump set {stamp}", "restrictions": {"read": {"group": "board"}},
                                          "members": [{"kind": "entity", "id": in_set}], "token": a.token()})
    must("owner puts another in a set restricted to board", (st, made))
    confidential = [f"loquat description {stamp}", f"Withheld loquat {stamp}",
                    f"jujube description {stamp}", f"Enclosed jujube {stamp}"] + CONTENT

    first = take()
    names, text = dump_texts(anon)
    must("the dump is listed", {} if first in names else {"error": names})
    # A dump is one file for every reader, the owner too: that it holds an item's terms
    # while the item is public is what shows these probes can fail.
    if all([must(f"a dump holds what is public: {needle}", {} if text.count(needle) > 1 else {"error": text[:300]})
            for needle in (f"Dumped persimmon {stamp}", f"Latecomer medlar {stamp}")]):
        for title in ("a dump and its bundle hold nothing confidential as anon",
                      "the next dump is without an entity restricted since", "a private tenant's dumps as anon"):
            proven(title)
    # A dump is one file for every reader: a member of the group is served the same.
    for who in (anon, b, c):
        absent(f"a dump and its bundle hold nothing confidential as {who.name}", dump_texts(who, first)[1], confidential)
    must("`latest` names it", {} if first in served(anon, "/dumps/latest/manifest.json")[1] else {"error": "not it"})

    # A confidential restriction: the dumps taken before it are withdrawn, as a
    # suppression's are, and the next dump is without the entity (0118 A24, A25).
    restrict("the entity that was public in the first dump", f"entity/{late}")
    # A dump older than the record the suppression below names, for it to leave.
    before = take()
    must("a confidential restriction withdraws the dump taken before it",
         {} if first not in dump_texts(anon)[0] else {"error": "the first is still listed"})
    code = status(f"/dumps/{first}/manifest.json")
    must("and the withdrawn dump's manifest answers as no dump's does", {} if code == 404 else {"error": code})
    old = a.new_item(f"Suppressed sloe {stamp}")
    old_rev = a.api(action="query", prop="revisions", rvprop="ids",
                    titles=f"Item:{old}")["query"]["pages"][0]["revisions"][0]["revid"]
    must("owner relabels an item", a.post(action="wbsetlabel", id=old, language="en", value=f"Relabelled {stamp}",
                                         token=a.token()))
    second = take()
    absent("the next dump is without an entity restricted since", dump_texts(anon, second)[1],
           [f"Latecomer medlar {stamp}", f"medlar description {stamp}"])
    must("the restriction, standing, withdraws no dump taken after it",
         {} if before in dump_texts(anon)[0] else {"error": "the dump taken after it is gone"})
    sloe = f"Suppressed sloe {stamp}"
    if must("a dump's bundle holds a public item's earlier revision",
            {} if sloe in dump_texts(anon, second)[1] else {"error": "not held"}):
        proven("a dump served holds nothing of a suppressed revision")
        proven("a dump taken after the suppression holds nothing of the revision")

    # A suppression: the dumps taken while the record stood are withdrawn, and an older
    # one is not (0118 A8).
    with suppressor(a):
        must("owner suppresses the item's first revision",
             a.post(action="revisiondelete", type="revision", ids=str(old_rev), hide="content", suppress="yes",
                    token=a.token()), "Success")
        names, text = dump_texts(anon)
        absent("a dump served holds nothing of a suppressed revision", text, [sloe])
        must("the dump taken while the revision stood is no longer listed, and the one before it is",
             {} if before in names and second not in names else {"error": names})
        gone = {path: status(path) for path in (
            f"/dumps/{second}/manifest.json", f"/dumps/{second}/local.json.gz", f"/dumps/local/{second}/local.nq.gz",
            f"/dumps/local/bundle/{second}/", f"/dumps/local/bundle/{second}/bundle.cbor")}
        must("its files answer as no dump's do", {} if set(gone.values()) == {404} else {"error": gone})
        must("`latest` passes over it",
             {} if before in served(anon, "/dumps/latest/manifest.json")[1] else {"error": "not the one before"})
        third = take()
        absent("a dump taken after the suppression holds nothing of the revision", dump_texts(anon, third)[1], [sloe])
        must("and its bundle says a record is withheld",
             {} if json.loads(served(anon, f"/dumps/{third}/manifest.json")[1])["bundle"]["withheld"] else
             {"error": served(anon, f"/dumps/{third}/manifest.json")[1][:300]})
        must("writing a dump deletes the withdrawn one's files",
             {} if not os.path.exists(os.path.join(ARGS.dumps_dir, ARGS.tenant, second)) else {"error": "still on disk"})
        must("owner lifts the suppression",
             a.post(action="revisiondelete", type="revision", ids=str(old_rev), show="content", suppress="no",
                    token=a.token()), "Success")
        names = dump_texts(anon)[0]
        must("a suppression lifted brings no dump back", {} if second not in names else {"error": names})
        must("and withdraws none taken while it stood (0118 A18)", {} if third in names else {"error": names})

    # A tenant a reader without credentials may not read serves no dump, to anyone. Its
    # restriction is a confidential one, so the dumps taken before it are withdrawn, and
    # lifting it brings none back: the next dump is the first it serves (0118 A24).
    with private_tenant(a):
        for who in (anon, b):
            absent(f"a private tenant's dumps as {who.name}", dump_texts(who)[1], [f"Dumped persimmon {stamp}", third])
        codes = {path: status(path) for path in ("/dumps/", "/dumps/local/", "/dumps/local/bundle/",
                                                 f"/dumps/{third}/manifest.json", "/dumps/latest/local.json.gz",
                                                 f"/dumps/local/bundle/{third}/bundle.cbor")}
        must("and each route answers as with no dump", {} if set(codes.values()) == {404} else {"error": codes})
    names = dump_texts(anon)[0]
    must("a tenant made public again has none of the dumps taken before it was private",
         {} if not set(names) & set(taken) else {"error": names})
    fourth = take()
    must("and serves the dump taken since",
         {} if f"Dumped persimmon {stamp}" in dump_texts(anon, fourth)[1] else {"error": "not served"})
    for target in (f"entity/{shut}", f"entity/{late}"):
        a.rest("DELETE", f"/acl/{target}", {"token": a.token()})
    if st < 400:
        a.rest("DELETE", f"/acl/set/{made.get('id')}", {"token": a.token()})


def email(x):
    """A login's email addresses (07 §2.9; 0100 §2–§4, §7): holder only, and an address
    another login holds tells the one who asks nothing."""
    if not ARGS.mail_dir:
        finding("WRONG: the email section needs --mail-dir", "the server's `log` transport directory")
        return
    b, m, c, anon = x.bob, x.mallory, x.carol, x.anon
    domain = f"acl{int(time.time())}.example"

    def write(who, action, body, token=True):
        body = dict(body)
        if token:
            body["token"] = who.token()
        return who.rest("POST", "/auth/email" + (f"/{action}" if action else ""), body)

    def mails(address):
        out = []
        for name in sorted(os.listdir(ARGS.mail_dir)) if os.path.isdir(ARGS.mail_dir) else []:
            with open(os.path.join(ARGS.mail_dir, name), encoding="utf-8", errors="replace") as f:
                text = f.read()
            if re.search(rf"^To: .*{re.escape(address)}", text, re.M | re.I):
                out.append(text)
        return out

    def code(address, after=0):
        """The newest code mailed to `address`, once more than `after` messages hold one."""
        for _ in range(100):
            got = [t for t in mails(address) if "Your code: " in t]
            if len(got) > after:
                return got[-1].split("Your code: ", 1)[1][:7]
            time.sleep(0.1)
        raise RuntimeError(f"no code mailed to {address}")

    def refused(title, r, want):
        st, body = r
        got = body.get("code") if isinstance(body, dict) else None
        if st >= 400 and got == want:
            ok(title)
        else:
            finding(f"WRONG: {title}", f"wanted {want}: {st} {json.dumps(body)[:300]}")

    def shape(r):
        """What an answer tells: its status, its error code, and the keys it carries."""
        st, body = r
        return (st, body.get("code") if isinstance(body, dict) else None,
                tuple(sorted(body)) if isinstance(body, dict) else None,
                body.get("left") if isinstance(body, dict) else None)

    bob1, bob2, free = f"bob@{domain}", f"bob.two@{domain}", f"nobody@{domain}"
    # Holder only: no reader, no write without its token.
    deny("anon lists addresses", anon.rest("GET", "/auth/email"))
    for action in ("", "verify", "primary", "remove"):
        deny(f"anon posts /auth/email/{action}", anon.rest("POST", "/auth/email" + (f"/{action}" if action else ""),
                                                           {"address": bob1, "code": "000000"}))
        deny(f"a write to /auth/email/{action} without its token",
             write(b, action, {"address": bob1, "code": "000000"}, token=False))

    # Bob takes two addresses; the routes do what they say for their holder.
    must("Bob adds an address", write(b, "", {"address": bob1}), "code_expires")
    refused("a wrong code is counted", write(b, "verify", {"address": bob1, "code": "000000"}), "ts-email-code")
    must("Bob verifies it with the mailed code", write(b, "verify", {"address": bob1, "code": code(bob1)}))
    must("Bob adds a second", write(b, "", {"address": bob2}))
    refused("an unverified address cannot be the primary", write(b, "primary", {"address": bob2}), "ts-email-unverified")
    must("Bob verifies the second", write(b, "verify", {"address": bob2, "code": code(bob2)}))
    refused("the primary cannot be removed while another is verified", write(b, "remove", {"address": bob1}),
            "ts-email-primary")
    must("Bob makes the second primary", write(b, "primary", {"address": bob2}))
    must("Bob removes the first", write(b, "remove", {"address": bob1}))
    must("Bob's list holds the one", b.rest("GET", "/auth/email"), bob2)
    absent("and not the removed one", b.rest("GET", "/auth/email"), [bob1])

    # Another login's address: nothing of it is read, and it cannot be acted on.
    for who in (m, c, anon):
        probes = [
            ("list=users", lambda w: w.api(action="query", list="users", ususers="Bob",
                                           usprop="emailable|groups|editcount|registration|rights")),
            ("list=allusers", lambda w: w.api(action="query", list="allusers", aufrom="Bob", aulimit=5,
                                              auprop="groups|editcount|registration")),
            ("the user page", lambda w: w.raw("/wiki/User:Bob")),
            ("Special:Account", lambda w: w.raw("/wiki/Special:Account")),
            ("GET /auth/email", lambda w: w.rest("GET", "/auth/email")),
            ("GET /account", lambda w: w.rest("GET", "/account")),
        ]
        if who is m:
            carried("Bob's address", probes, b, [bob2], "*'s address via {} as *")
        for name, probe in probes:
            absent(f"Bob's address via {name} as {who.name}", probe(who), [bob2, domain])
    for action, body in (("verify", {"code": "000000"}), ("primary", {}), ("remove", {})):
        held = write(m, action, {"address": bob2, **body})
        fresh = write(m, action, {"address": free, **body})
        deny(f"Mallory posts /auth/email/{action} for Bob's address", held)
        if shape(held) == shape(fresh):
            ok(f"/auth/email/{action} answers for Bob's address as for one nobody holds")
        else:
            finding(f"LEAK: /auth/email/{action} tells an address another login holds from a free one",
                    f"{held} vs {fresh}")
    must("Bob still holds it, primary", b.rest("GET", "/auth/email"), bob2)

    # Adding an address another login holds verified is answered as adding a fresh one
    # (07 §2.9), and so is every wrong code after it.
    held = write(m, "", {"address": bob2})
    fresh = write(m, "", {"address": free})
    if shape(held) == shape(fresh):
        ok("adding an address Bob holds answers as adding a free one")
    else:
        finding("LEAK: adding an address tells whether another login holds it", f"{held} vs {fresh}")
    listed = {a["address"]: tuple(sorted(a)) for a in m.rest("GET", "/auth/email")[1].get("addresses", [])}
    if listed.get(bob2) == listed.get(free):
        ok("Mallory's list shows the two alike")
    else:
        finding("LEAK: the list tells an address another login holds from a free one", json.dumps(listed))
    held = write(m, "verify", {"address": bob2, "code": "000000"})
    fresh = write(m, "verify", {"address": free, "code": "000000"})
    if shape(held) == shape(fresh):
        ok("a wrong code for an address Bob holds answers as one for a free address")
    else:
        finding("LEAK: a wrong code tells whether another login holds the address", f"{held} vs {fresh}")
    if sum("Your code: " in t for t in mails(bob2)) > 1:
        finding("LEAK: a code for Bob's address was mailed for Mallory", "a second code to the address")
    else:
        ok("no code is mailed for an address another login holds")
    must("Bob still holds it after all that", b.rest("GET", "/auth/email"), bob2)

    # A code is the login's own: Carol's code for the same address does nothing for Mallory.
    shared = f"shared@{domain}"
    must("Mallory adds a shared address", write(m, "", {"address": shared}))
    first = code(shared)
    must("Carol adds the same address", write(c, "", {"address": shared}))
    second = code(shared, after=1)
    refused("Mallory's code does not verify it for Carol", write(c, "verify", {"address": shared, "code": first}),
            "ts-email-code")
    must("Carol verifies it with her own", write(c, "verify", {"address": shared, "code": second}))
    refused("Mallory's right code now finds it taken", write(m, "verify", {"address": shared, "code": first}),
            "ts-email-taken")
    absent("Mallory's list shows none verified", [a for a in m.rest("GET", "/auth/email")[1].get("addresses", [])
                                                   if a.get("verified")], [domain])
    # Tidy: the addresses go, so a second run on the same server starts clean.
    for who, address in ((m, bob2), (m, free), (m, shared), (c, shared), (b, bob2)):
        write(who, "remove", {"address": address})


def keys(x):
    """Subsidiaries and their keys (07 §4, §5; 0024 §8): an account's bots and keys are its
    own. No other login reads, changes or revokes them, whatever groups it holds; a key
    acts as its bot and never as the operator. A subsidiary's signing keys (07 §5.4) are
    its operator's in the same way: registered, listed and revoked by no one else, the
    subsidiary included."""
    b, m, c, anon = x.bob, x.mallory, x.carol, x.anon
    base = "/account/subsidiaries"
    stamp = int(time.time()) % 100000
    bot, other, ghost = f"BobKeyBot{stamp}", f"MalKeyBot{stamp}", f"NoSuchBot{stamp}"

    def post(who, path, body=None, token=True):
        body = dict(body or {})
        if token:
            body["token"] = who.token()
        return who.rest("POST", base + path, body)

    def revoke(who, name, key_id, kind="keys"):
        r = who.s.delete(f"{ARGS.api}/w/rest.php/triplespace/v0{base}/{name}/{kind}",
                         params={"key_id": key_id, "token": who.token()})
        try:
            return r.status_code, r.json()
        except ValueError:
            return r.status_code, r.text

    def shape(r):
        st, body = r
        return st, body.get("code") if isinstance(body, dict) else None

    def bearer(secret):
        k = C(bot)
        k.s.headers["Authorization"] = f"Bearer {secret}"
        return k

    def acts_as(k):
        return k.api(action="query", meta="userinfo")["query"]["userinfo"].get("name")

    def mine(who):
        return {s["name"]: s for s in who.rest("GET", base)[1].get("subsidiaries", [])}

    def signing(who, name):
        return who.rest("GET", f"{base}/{name}/signing-keys")

    def unrevoked(name):
        return [s["key_id"] for s in signing(b, name)[1].get("signing_keys", []) if not s.get("revoked")]

    # Public halves only, and published ones (RFC 8032 §7.1, tests 1 and 2): nothing here
    # signs, so the battery needs no Ed25519 of its own.
    pub, pub2 = (base64.b64encode(bytes.fromhex(h)).decode() for h in (
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c"))

    # The holder's own flow, so the refusals below are not refusals of everything.
    must("Bob creates a subsidiary", post(b, "", {"name": bot}), bot)
    grants = [g["name"] for g in b.rest("GET", base)[1].get("grants", [])]
    st, issued = post(b, f"/{bot}/keys", {"label": "one", "grants": grants})
    must("Bob issues a key carrying every grant", (st, issued), "bearer")
    key = issued["issued"]
    k = bearer(key["bearer"])
    must("the key acts as the bot", {} if acts_as(k) == bot else {"error": acts_as(k)})
    absent("the secret is not in the list afterwards", b.rest("GET", base), [key["secret"]])
    absent("nor in the key list", b.rest("GET", f"{base}/{bot}/keys"), [key["secret"]])
    st, registered = post(b, f"/{bot}/signing-keys", {"public_key": pub})
    must("Bob registers a signing key for it", (st, registered), "key_id")
    sid = registered["registered"]["key_id"]
    must("Bob lists it", signing(b, bot), sid)

    # No other login, sysop and bureaucrat among them, and no reader.
    for who in (m, c, anon):
        absent(f"Bob's subsidiary in {who.name}'s list", who.rest("GET", base), [bot, key["key_id"]])
        probes = [
            ("list=users", lambda w: w.api(action="query", list="users", ususers=bot,
                                           usprop="groups|rights|editcount|registration")),
            ("the bot's user page", lambda w: w.raw(f"/wiki/User:{bot}")),
            ("Special:Account", lambda w: w.raw("/wiki/Special:Account")),
        ]
        if who is m:
            carried("Bob's key", probes, b, [key["key_id"]], "the key via {} as *")
        for name, probe in probes:
            absent(f"the key via {name} as {who.name}", probe(who), [key["secret"], key["key_id"]])
        attempts = [
            ("lists its keys", lambda n, who=who: who.rest("GET", f"{base}/{n}/keys")),
            ("issues a key", lambda n, who=who: post(who, f"/{n}/keys", {"label": "stolen", "grants": []})),
            ("revokes its key", lambda n, who=who: revoke(who, n, key["key_id"])),
            ("lists its signing keys", lambda n, who=who: signing(who, n)),
            ("registers a signing key", lambda n, who=who: post(who, f"/{n}/signing-keys", {"public_key": pub2})),
            ("revokes its signing key", lambda n, who=who: revoke(who, n, sid, "signing-keys")),
            ("renames it", lambda n, who=who: post(who, f"/{n}/rename", {"to": f"Taken{stamp}"})),
            ("retires it", lambda n, who=who: post(who, f"/{n}/retire")),
            ("reactivates it", lambda n, who=who: post(who, f"/{n}/reactivate")),
        ]
        for what, attempt in attempts:
            held, none = attempt(bot), attempt(ghost)
            deny(f"{who.name} {what}: Bob's subsidiary", held)
            if shape(held) == shape(none):
                ok(f"{who.name} {what}: answered as for a name nobody holds")
            else:
                finding(f"LEAK: {who.name} {what}: Bob's subsidiary is told from a free name", f"{held} vs {none}")
    for path, body in (("", {"name": f"NoToken{stamp}"}), (f"/{bot}/keys", {"label": "x", "grants": []}),
                       (f"/{bot}/retire", {}), (f"/{bot}/rename", {"to": f"NoToken{stamp}"}),
                       (f"/{bot}/signing-keys", {"public_key": pub2})):
        deny(f"Bob posts {base}{path} without its token", post(b, path, body, token=False))
    deny("Bob registers a signing key that is no key", post(b, f"/{bot}/signing-keys", {"public_key": "AAAA"}))
    state = mine(b).get(bot, {})
    live = [x_ for x_ in state.get("keys", []) if not x_.get("revoked")]
    must("after all that the subsidiary is active, with its one key",
         {} if state.get("status") == "active" and [x_["label"] for x_ in live] == ["one"]
         else {"error": json.dumps(state)[:300]})
    must("and the key still works", {} if acts_as(k) == bot else {"error": acts_as(k)})
    must("and its one signing key is still the only one, unrevoked",
         {} if unrevoked(bot) == [sid] else {"error": json.dumps(signing(b, bot))[:300]})

    # Another account's own subsidiary gives no hold on Bob's.
    must("Mallory creates her own", post(m, "", {"name": other}), other)
    deny("Mallory renames hers onto Bob's name", post(m, f"/{other}/rename", {"to": bot}))
    deny("Mallory creates one under Bob's name", post(m, "", {"name": bot}))
    deny("Mallory revokes Bob's key through her own subsidiary", revoke(m, other, key["key_id"]))
    must("Bob's key still works", {} if acts_as(k) == bot else {"error": acts_as(k)})
    deny("Mallory revokes Bob's signing key through her own subsidiary", revoke(m, other, sid, "signing-keys"))
    # A key signs for one account (01 §2.4; 0024 A32): were Bob's public key registered for
    # Mallory's subsidiary too, a write Bob's signed could be replayed as hers.
    st, taken = post(m, f"/{other}/signing-keys", {"public_key": pub})
    deny("Mallory registers Bob's public signing key for hers", (st, taken))
    must("refused as a key another account holds",
         {} if taken.get("code") == "ts-signing-key-taken" else {"error": json.dumps(taken)[:300]})
    must("which leaves Bob's unrevoked", {} if unrevoked(bot) == [sid] else {"error": json.dumps(signing(b, bot))[:300]})

    # A key is its bot: it manages no keys, and reaches nothing of its operator's.
    deny("the key lists the operator's subsidiaries", k.rest("GET", base))
    deny("the key issues itself another key", k.rest("POST", f"{base}/{bot}/keys", {"label": "more", "grants": grants}))
    deny("the key creates a subsidiary", k.rest("POST", base, {"name": f"Spawn{stamp}"}))
    # Nor its own signing keys: a stolen bearer key must not be able to enrol a signer.
    deny("the key lists its own signing keys", signing(k, bot))
    deny("the key registers a signing key for itself", post(k, f"/{bot}/signing-keys", {"public_key": pub2}))
    deny("the key revokes its own signing key", revoke(k, bot, sid, "signing-keys"))
    must("the signing key is untouched by the bearer key", {} if unrevoked(bot) == [sid] else {"error": "changed"})
    deny("the key reads the operator's email addresses", k.rest("GET", "/auth/email"))
    st, acct = k.rest("GET", "/account")
    must("the key's account is the bot's, with no sign-in method of the operator's",
         {} if acct.get("name") == bot and not acct.get("bindings") and not acct.get("password")
         else {"error": json.dumps(acct)[:300]})
    # Sign-in methods are changed in a session of the login, never by key (0088 §7).
    for action in ("linkaccount", "unlinkaccount"):
        deny(f"the key calls {action}",
             k.post(action=action, request="TriplespaceIssuerAuthenticationRequest:wikimedia",
                    token=k.token(), **{"tsissuer-wikimedia": 1, "linkreturnurl": f"{ARGS.api}/"}))
    must("Bob still logs in with his password", C().login("Bob", "bob-secret-1234").api(
        action="query", meta="userinfo"), "Bob")
    must("the key edits as the bot", k.edit(f"Project:KeyBotEdit{stamp}", "by the bot"))
    b.edit(f"Project:KeyScratch{stamp}", "scratch")
    # Bob is a sysop; his bot holds no group, whatever its key grants (07 §4.3).
    deny("the key protects a page as its sysop operator could",
         k.post(action="protect", title=f"Project:KeyScratch{stamp}", protections="edit=sysop", token=k.token()))
    deny("the key deletes a page", k.post(action="delete", title=f"Project:KeyScratch{stamp}", token=k.token()))
    deny("the key grants itself a group", k.post(action="userrights", user=bot, add="sysop",
                                                 token=k.token("userrights")))

    # Revoking and retiring end a key, and only the operator brings the bot back.
    # Rotation is registering the new key, then revoking the old one (07 §5.4).
    st, rotated = post(b, f"/{bot}/signing-keys", {"public_key": pub2, "expires_days": 30})
    must("Bob registers a second signing key", (st, rotated), "key_id")
    must("Bob revokes the first", revoke(b, bot, sid, "signing-keys"))
    must("which leaves the second alone unrevoked",
         {} if unrevoked(bot) == [rotated["registered"]["key_id"]] else {"error": json.dumps(signing(b, bot))[:300]})
    must("a revoked signing key stays listed", signing(b, bot), pub)
    deny("a revoked signing key is not registered again", post(b, f"/{bot}/signing-keys", {"public_key": pub}))
    must("Bob revokes the key", revoke(b, bot, key["key_id"]))
    must("a revoked key acts as no one", {} if acts_as(k) != bot else {"error": "still the bot"})
    st, issued = post(b, f"/{bot}/keys", {"label": "two", "grants": []})
    k2 = bearer(issued["issued"]["bearer"])
    must("a second key works", {} if acts_as(k2) == bot else {"error": acts_as(k2)})
    must("Bob retires the subsidiary", post(b, f"/{bot}/retire"))
    must("a retired subsidiary's key acts as no one", {} if acts_as(k2) != bot else {"error": "still the bot"})
    for who in (m, c):
        deny(f"{who.name} reactivates Bob's retired subsidiary", post(who, f"/{bot}/reactivate"))
    must("Bob reactivates it", post(b, f"/{bot}/reactivate"))
    must("reactivation revives no key",
         {} if acts_as(k) != bot and acts_as(k2) != bot else {"error": "an old key works again"})
    post(b, f"/{bot}/retire")
    post(m, f"/{other}/retire")


def account(x):
    """The rest of what belongs to one account or to its reviewers (07 §3, §6; 0027 §6;
    0087 §6): preferences are their holder's alone, a rename is a bureaucrat's act, and
    an account request, with its statement and the reason it was refused, is seen by
    those who review requests and by no one else."""
    a, b, m, c, anon = x.alice, x.bob, x.mallory, x.carol, x.anon
    stamp = int(time.time()) % 100000
    prefs = "/account/preferences"

    def zone(who):
        return who.rest("GET", prefs)[1].get("preferences", {}).get("timezone", {}).get("value")

    def same(title, got, want):
        must(title, {} if got == want else {"error": f"{got!r}, not {want!r}"})

    def delete(who, key, token=True):
        r = who.s.delete(f"{ARGS.api}/w/rest.php/triplespace/v0{prefs}/{key}",
                         params={"token": who.token()} if token else {})
        try:
            return r.status_code, r.json()
        except ValueError:
            return r.status_code, r.text

    # Preferences. Bob's time zone is a word nothing else on the wiki says.
    bobs_zone = "Pacific/Kiritimati"
    must("Bob sets a preference",
         b.rest("PATCH", prefs, {"set": {"timezone": bobs_zone}, "token": b.token()}), bobs_zone)
    same("and reads it back", zone(b), bobs_zone)
    actor = b.rest("GET", "/account")[1]["actor"]["key"]
    for who in (m, c, anon):
        probes = [
            ("their own preferences", lambda w: w.rest("GET", prefs)),
            ("preferences asked for by his name",
             lambda w: w.rest("GET", f"{prefs}?user=Bob&name=Bob&actor={actor}")),
            ("userinfo options", lambda w: w.api(action="query", meta="userinfo", uiprop="options")),
            ("list=users", lambda w: w.api(action="query", list="users", ususers="Bob",
                                           usprop="groups|rights|editcount|registration|emailable|gender")),
            ("his user page", lambda w: w.raw("/wiki/User:Bob")),
            ("Special:Preferences", lambda w: w.raw("/wiki/Special:Preferences")),
        ]
        if who is m:
            carried("Bob's preference", probes, b, ["Kiritimati"], "*'s preference in {} as *")
        for name, probe in probes:
            absent(f"Bob's preference in {name} as {who.name}", probe(who), ["Kiritimati"])
    deny("anon reads preferences", anon.rest("GET", prefs))
    deny("anon sets a preference", anon.rest("PATCH", prefs, {"set": {"timezone": "UTC"}, "token": "+\\"}))
    deny("anon resets a preference", delete(anon, "timezone", token=False))
    deny("Bob sets a preference without its token", b.rest("PATCH", prefs, {"set": {"timezone": "UTC"}}))
    deny("Bob resets a preference without its token", delete(b, "timezone", token=False))
    deny("Mallory sets a preference with Bob's token",
         m.rest("PATCH", prefs, {"set": {"timezone": "UTC"}, "token": b.token()}))
    for extra in ({"actor": actor}, {"user": "Bob"}, {"name": "Bob"}):
        deny(f"Mallory sets a preference naming Bob by {list(extra)[0]}",
             m.rest("PATCH", prefs, {"set": {"timezone": "UTC"}, "token": m.token(), **extra}))
    must("Mallory sets her own", m.rest("PATCH", prefs, {"set": {"timezone": "Asia/Tokyo"}, "token": m.token()}))
    must("Mallory resets all of hers", m.rest("PATCH", prefs, {"reset_all": True, "token": m.token()}))
    must("Mallory resets one of hers", delete(m, "timezone"))
    must("Mallory changes hers through action=options",
         m.post(action="options", optionname="timezone", optionvalue="Asia/Tokyo", user="Bob",
                token=m.token()))
    must("Mallory resets hers through action=options", m.post(action="options", reset=1, user="Bob",
                                                               token=m.token()))
    deny("action=options without its token", b.post(action="options", optionname="timezone",
                                                    optionvalue="UTC"))
    same("after all that Bob's preference stands", zone(b), bobs_zone)
    # A key is its bot: its preferences are the bot's, not its operator's.
    bot = f"BobPrefBot{stamp}"
    must("Bob creates a subsidiary", b.rest("POST", "/account/subsidiaries", {"name": bot, "token": b.token()}))
    grants = [g["name"] for g in b.rest("GET", "/account/subsidiaries")[1].get("grants", [])]
    issued = b.rest("POST", f"/account/subsidiaries/{bot}/keys",
                    {"label": "prefs", "grants": grants, "token": b.token()})[1]["issued"]
    k = C(bot)
    k.s.headers["Authorization"] = f"Bearer {issued['bearer']}"
    absent("the operator's preference read by key", k.rest("GET", prefs), ["Kiritimati"])
    absent("the operator's options read by key",
           k.api(action="query", meta="userinfo", uiprop="options"), ["Kiritimati"])
    k.rest("PATCH", prefs, {"set": {"timezone": "UTC"}, "reset_all": True, "token": k.token()})
    k.post(action="options", reset=1, token=k.token())
    same("whatever the key did to preferences, Bob's stands", zone(b), bobs_zone)
    must("Bob resets his own", delete(b, "timezone"))
    same("the key still acts as the bot",
         k.api(action="query", meta="userinfo")["query"]["userinfo"].get("name"), bot)

    # Renaming an account is a bureaucrat's act: not the account's own, not a sysop's.
    old, new, pw = f"Renamee{stamp}", f"Renamed{stamp}", "renamee-secret-1234"
    r = C().register(old, pw)
    for who, why in ((r, "the account itself"), (m, "Mallory"), (b, "a sysop"), (anon, "anon"), (k, "a key")):
        deny(f"{why} renames the account",
             who.post(action="renameuser", user=old, newuser=f"Stolen{stamp}", token=who.token()))
    deny("Mallory renames Bob", m.post(action="renameuser", user="Bob", newuser=f"Stolen{stamp}",
                                       token=m.token()))
    deny("a bureaucrat renames without the token", c.post(action="renameuser", user=old, newuser=new))
    deny("a bureaucrat renames onto a name that is held",
         c.post(action="renameuser", user=old, newuser="Bob", token=c.token()))
    listed = a.api(action="query", list="users", ususers=f"{old}|Bob|Stolen{stamp}")["query"]["users"]
    same("after all that the names are as they were",
         [u["name"] for u in listed if "missing" not in u], [old, "Bob"])
    must("a bureaucrat renames it", c.post(action="renameuser", user=old, newuser=new, token=c.token()), new)
    same("the session is the renamed account's",
         r.api(action="query", meta="userinfo")["query"]["userinfo"].get("name"), new)
    # The old name is not free for someone to take and be mistaken for its last holder.
    try:
        C().register(old, "impostor-secret-1234")
        finding("ALLOWED: the renamed account's old name is registered by another", old)
    except RuntimeError as e:
        ok("the renamed account's old name cannot be registered")
        # The refusal says why, and what it says is true of this name.
        must("and the refusal says an account held it",
             {} if "held it once" in str(e) else {"error": str(e)[:300]})
    try:
        C().login(old, pw)
        finding("ALLOWED: the old name still logs in", old)
    except RuntimeError:
        ok("the old name no longer logs in")

    # Account requests (0087 §6), with approval on for the length of the section.
    def approval(on):
        base = a.rest("GET", "/settings")[1].get("base")
        return a.rest("PATCH", "/settings", {"set": {"account.approval": on}, "base": base, "token": a.token()})

    def file(name, statement):
        who = C()
        v = who.api(action="query", meta="authmanagerinfo", amirequestsfor="create", amimergerequestfields=1)
        fields, extra = v["query"]["authmanagerinfo"].get("fields", {}), {}
        if "tschallengeid" in fields:
            cid = fields["tschallengeid"]["value"]
            extra = {"tschallengeid": cid,
                     "tschallengesolution": cli("challenge", "solve", cid, check=True).stdout.strip()}
        return who.post(action="createaccount", username=name, password="pending-secret-1234",
                        retype="pending-secret-1234", tsstatement=statement,
                        createtoken=who.token("createaccount"), createreturnurl=f"{ARGS.api}/", **extra)

    def open_requests():
        return {q["name"]: q for q in c.rest("GET", "/account/requests")[1].get("requests", [])}

    def known(who, names):
        """The users of `names` the wiki says it has: the answer echoes a name it lacks."""
        got = who.api(action="query", list="users", ususers=names).get("query", {}).get("users", [])
        return [u for u in got if "missing" not in u]

    reqs = "/account/requests"
    must("owner turns account approval on", approval(True))
    try:
        refused, wanted = f"Refusee{stamp}", f"Approvee{stamp}"
        for name, statement in ((refused, "Zanzibar77 is why I ask"), (wanted, "Xylophone42 is why I ask")):
            got = file(name, statement).get("createaccount", {})
            same(f"a request is filed for {name}", got.get("messagecode"), "ts-account-requested")
        held = open_requests()
        must("a bureaucrat sees both requests", {} if refused in held and wanted in held else {"error": str(held)[:300]})
        needles = ["Zanzibar77", "Xylophone42", refused, wanted]
        for who in (m, b, anon, k):
            deny(f"{who.name} lists the requests", who.rest("GET", reqs))
            for q in (held[refused], held[wanted]):
                deny(f"{who.name} approves a request",
                     who.rest("POST", f"{reqs}/{q['id']}/approve", {"token": who.token()}))
                deny(f"{who.name} rejects a request",
                     who.rest("POST", f"{reqs}/{q['id']}/reject", {"reason": "no", "token": who.token()}))
            for name, probe in (
                ("the request list", lambda w: w.rest("GET", reqs)),
                ("allusers", lambda w: w.api(action="query", list="allusers", aulimit="max")),
                ("list=users", lambda w: known(w, f"{refused}|{wanted}")),
                ("the logs", lambda w: w.api(action="query", list="logevents", lelimit="max")),
                ("recent changes", lambda w: w.api(action="query", list="recentchanges", rclimit="max",
                                                   rcprop="title|user|comment|loginfo")),
                ("Special:Log", lambda w: w.raw("/wiki/Special:Log")),
            ):
                absent(f"a pending request in {name} as {who.name}", probe(who), needles)
        deny("a bureaucrat approves without the token", c.rest("POST", f"{reqs}/{held[wanted]['id']}/approve", {}))
        deny("a bureaucrat rejects without the token",
             c.rest("POST", f"{reqs}/{held[refused]['id']}/reject", {"reason": "no"}))
        same("after all that both requests are open", sorted(open_requests()), sorted([refused, wanted]))
        for name in (refused, wanted):
            try:
                C().login(name, "pending-secret-1234")
                finding("ALLOWED: a requested account logs in before it is approved", name)
            except RuntimeError:
                ok(f"{name} cannot log in before approval")
        must("a bureaucrat rejects one, with a reason",
             c.rest("POST", f"{reqs}/{held[refused]['id']}/reject", {"reason": "Quokka93 said no", "token": c.token()}))
        must("and approves the other", c.rest("POST", f"{reqs}/{held[wanted]['id']}/approve", {"token": c.token()}))
        must("the approved account logs in",
             C().login(wanted, "pending-secret-1234").api(action="query", meta="userinfo"), wanted)
        try:
            C().login(refused, "pending-secret-1234")
            finding("ALLOWED: a rejected request's account logs in", refused)
        except RuntimeError:
            ok("the rejected request's account does not log in")
        # Why a request was refused is for its requester, told at login; no one else's to read.
        for who in (m, b, anon):
            for name, probe in (
                ("the logs", lambda w: w.api(action="query", list="logevents", lelimit="max")),
                ("recent changes", lambda w: w.api(action="query", list="recentchanges", rclimit="max",
                                                   rcprop="title|user|comment|loginfo")),
                ("list=users", lambda w: known(w, refused)),
                ("Special:Log", lambda w: w.raw("/wiki/Special:Log")),
            ):
                absent(f"the refusal in {name} as {who.name}", probe(who), ["Quokka93", "Zanzibar77", refused])
    finally:
        must("owner turns account approval off", approval(False))
        b.rest("POST", f"/account/subsidiaries/{bot}/retire", {"token": b.token()})


def exportjob(x):
    """A queued export (21 §4.2; 0104 A9): a selection over `export.sync_revisions` runs as
    a job, with what its submitter may read, and its file is the submitter's alone: no
    other account learns the job exists, one that may read every page in it included."""
    a, b, m, c, anon = x.alice, x.bob, x.mallory, x.carol, x.anon
    stamp = int(time.time()) % 100000
    # A public page with history enough to pass the limit for a caller who reads only it.
    public = f"Project:ExportPub{stamp}"
    for n in range(3):
        a.edit(public, f"Persimmon61 public text, edit {n}.")
    selection = {"format": "xml", "pages": ["Project:Secret", public], "history": True}

    def limit(n):
        base = a.rest("GET", "/settings")[1].get("base")
        return a.rest("PATCH", "/settings", {"set": {"export.sync_revisions": n}, "base": base, "token": a.token()})

    def fetch(who, job):
        r = who.s.get(f"{ARGS.api}/w/rest.php/triplespace/v0/export/{job}")
        return r.status_code, r.content.decode("latin-1")

    def finished(who, job):
        for _ in range(60):
            st, body = fetch(who, job)
            if st != 202:
                return st, body
            time.sleep(0.5)
        return st, body

    def shape(r):
        st, body = r
        try:
            return st, json.loads(body).get("code")
        except ValueError:
            return st, None

    must("owner lowers the export limit, so a small export is a job", limit(1))
    try:
        deny("a reader's export over the limit is not queued", anon.rest("POST", "/export", selection))
        deny("queuing without the token", a.rest("POST", "/export", selection))
        st, queued = a.rest("POST", "/export", {**selection, "token": a.token()})
        must("a board member's export is queued", (st, queued), "job")
        job = queued["job"]
        must("and finishes with the confidential page in it", finished(a, job), "swordfish")
        bot = f"AliceExportBot{stamp}"
        a.rest("POST", "/account/subsidiaries", {"name": bot, "token": a.token()})
        grants = [g["name"] for g in a.rest("GET", "/account/subsidiaries")[1].get("grants", [])]
        issued = a.rest("POST", f"/account/subsidiaries/{bot}/keys",
                        {"label": "export", "grants": grants, "token": a.token()})[1]["issued"]
        k = C(bot)
        k.s.headers["Authorization"] = f"Bearer {issued['bearer']}"
        same = k.api(action="query", meta="userinfo")["query"]["userinfo"].get("name") == bot
        must("the submitter's own bot has a working key", {} if same else {"error": "not the bot"})
        # Carol is on the board and may read the page; the file is still not hers.
        for who in (m, b, c, anon, k):
            got, ghost, junk = fetch(who, job), fetch(who, job + 100000), fetch(who, "nothing")
            deny(f"{who.name} fetches the export", got)
            absent(f"the export's content as {who.name}", got, CONTENT)
            if shape(got) == shape(ghost) == shape(junk):
                ok(f"{who.name} is answered as for a job that never was")
            else:
                finding(f"LEAK: {who.name} can tell the export job exists", f"{shape(got)} vs {shape(ghost)}, {shape(junk)}")
            absent(f"the export through the site as {who.name}",
                   who.raw(f"/wiki/Special:Export?job={job}"), CONTENT)
        must("the submitter still fetches it", fetch(a, job), "swordfish")
        # The job reads as its submitter may: an outsider's own export of the same pages
        # holds the public one and nothing of the other.
        st, queued = m.rest("POST", "/export", {**selection, "token": m.token()})
        must("Mallory's export of the same pages is queued", (st, queued), "job")
        mine = finished(m, queued["job"])
        must("and finishes with the public page", mine, "Persimmon61")
        absent("the confidential page in Mallory's export", mine, ["swordfish", "Hush", "Subpage hush"])
        deny("the owner does not fetch Mallory's export either", fetch(a, queued["job"]))
        a.rest("POST", f"/account/subsidiaries/{bot}/retire", {"token": a.token()})
    finally:
        must("owner restores the export limit", limit(5000))


def deletion(x):
    a, b, anon = x.alice, x.bob, x.anon
    a.edit("Project:Open/Sub", "opensub")
    must("sysop deletes a public page", b.post(action="delete", title="Project:Open", token=b.token()))
    absent("its subpage survives", anon.api(action="query", prop="info", titles="Project:Open/Sub"), ["missing"])
    must("owner undeletes it", a.post(action="undelete", title="Project:Open", token=a.token()))
    must("owner (in board) deletes the confidential page",
         a.post(action="delete", title="Project:Secret", token=a.token()))
    deny("sysop outside the group undeletes it", b.post(action="undelete", title="Project:Secret", token=b.token()))
    absent("deleted and confidential: absent from the sysop's delete log",
           b.api(action="query", list="logevents", letype="delete", lelimit=500), [":Secret"])
    # The deletion's own event cannot be reached by log ID from outside the group either.
    ev = a.api(action="query", list="logevents", letype="delete", letitle="Project:Secret", lelimit=1)
    logid = ev["query"]["logevents"][0]["logid"]
    r = b.post(action="revisiondelete", type="logging", ids=str(logid), hide="comment", token=b.token())
    item = (r.get("revisiondelete", {}).get("items") or [{}])[0]
    if item.get("status") == "Fail" and item.get("errors", [{}])[0].get("code") == "nosuchlogid":
        ok("sysop outside the group cannot hide the confidential deletion's event")
    else:
        finding("ALLOWED: sysop outside the group hides the confidential deletion's event", json.dumps(r)[:300])
    absent("the refusal names nothing", r, [":Secret", "board"])
    # Partial undeletion keeps the unrestored revisions hidden from readers.
    a.edit("Project:Partial", "first text")
    a.edit("Project:Partial", "second text")
    must("sysop deletes it", b.post(action="delete", title="Project:Partial", token=b.token()))
    latest = a.api(action="query", prop="deletedrevisions", drvprop="ids", titles="Project:Partial")
    revs = [rv["revid"] for p in latest["query"]["pages"] for rv in p.get("deletedrevisions", [])]
    must("sysop restores the latest revision only",
         b.post(action="undelete", title="Project:Partial", revisions=str(max(revs)), token=b.token()))
    absent("the unrestored revision's text is hidden",
           anon.api(action="query", prop="revisions", rvprop="content", rvlimit=10, titles="Project:Partial"),
           ["first text"])
    must("the restored one is read", anon.api(action="query", prop="revisions", rvprop="content",
                                              titles="Project:Partial"), "second text")
    must("owner undeletes it", a.post(action="undelete", title="Project:Secret", token=a.token()))
    absent("still confidential after undelete",
           b.api(action="query", prop="revisions", rvprop="content", titles="Project:Secret"), ["Hush"])


def talkdeletion(x):
    """The talk page of an entity under the entity's restriction and its deletion, and a
    talk page undeleted by itself (0023 A35, A36; 09 §6.2)."""
    a, b, carol, anon, mallory = x.alice, x.bob, x.carol, x.anon, x.mallory

    def discussed(word):
        """An item with a thread on it: its ID, the thread and the talk page."""
        item = a.new_item(f"About {word}")
        st, r = a.rest("POST", "/thread", {"target": {"kind": "page", "id": a.page_id(f"Item:{item}")},
                                           "subject": f"Subject {word}", "text": f"Post {word}.", "token": a.token()})
        must(f"owner opens a thread on the {word} item", (st, r))
        return item, r.get("thread"), a.rest("GET", f"/thread/{r.get('thread')}")[1]["home"]["talk_page_id"]

    def probes(item, thread, talk):
        title = f"Item talk:{item}"
        return [
            ("thread", lambda c: c.rest("GET", f"/thread/{thread}")),
            ("thread history", lambda c: c.rest("GET", f"/page/{thread}/history")),
            ("parse thread by ID", lambda c: c.api(action="parse", pageid=thread, prop="text|wikitext|displaytitle")),
            ("talk page threads", lambda c: c.rest("GET", f"/page/{talk}/threads?posts=1")),
            ("talk page history", lambda c: c.rest("GET", f"/page/{talk}/history")),
            ("talk page revisions", lambda c: c.api(action="query", prop="revisions", rvprop="content|comment", titles=title)),
            ("parse talk page", lambda c: c.api(action="parse", page=title, prop="text|wikitext|sections")),
            ("parse talk page by ID", lambda c: c.api(action="parse", pageid=talk, prop="text|wikitext|sections")),
            ("site talk page", lambda c: c.raw(f"/wiki/{title}")),
            ("site item page", lambda c: c.raw(f"/wiki/Item:{item}")),
            ("recentchanges", lambda c: c.api(action="query", list="recentchanges", rcprop="title|comment", rclimit=500)),
            ("contributions", lambda c: c.api(action="query", list="usercontribs", ucuser="Alice", uclimit=500)),
            ("talk page log", lambda c: c.api(action="query", list="logevents", letitle=title, lelimit=500)),
        ]

    def hidden(when, of, word, who):
        for c in who:
            for name, probe in probes(*of):
                absent(f"talk of an item {when}, {name} as {c.name}", probe(c), [word])

    def refusal(c, **named):
        """An undeletion's answer without what the request itself named."""
        r = c.post(action="undelete", token=c.token(), **named)
        return json.dumps(r.get("error", r), sort_keys=True).replace(str(named.get("pageid")), "ID")

    gone = discussed("zqgone11")
    carried("the talk page of an item", probes(*gone), a, ["zqgone11"], "talk of an item deleted, {} as *")
    must("sysop deletes the item with its talk page",
         b.post(action="delete", title=f"Item:{gone[0]}", deletetalk=1, token=b.token()))
    hidden("deleted", gone, "zqgone11", (anon, mallory))
    must("the deletion group reads the thread", b.rest("GET", f"/thread/{gone[1]}"), "zqgone11")
    for named in ({"title": f"Item talk:{gone[0]}"}, {"pageid": gone[2]}):
        deny("a user without the right undeletes the talk page",
             mallory.post(action="undelete", token=mallory.token(), **named))
    must("sysop undeletes the talk page by its ID alone",
         b.post(action="undelete", pageid=gone[2], token=b.token()))
    must("the thread is read again", mallory.rest("GET", f"/thread/{gone[1]}"), "zqgone11")
    absent("the item stays deleted", anon.api(action="wbgetentities", ids=gone[0]), ["About zqgone11"])

    # Confidential with its talk page, and then deleted by a member.
    kept = discussed("zqkept22")
    shown("the talk page of an item", probes(*kept), a, ["zqkept22"],
          [f"talk of an item {when}, {{}} as *" for when in (
              "confidential", "confidential and deleted", "confidential and its talk page undeleted",
              "confidential and undeleted")])
    must("owner restricts the item with its talk page",
         a.rest("PUT", f"/acl/entity/{kept[0]}",
                {"restrictions": {"read": {"group": "board"}}, "talk": True, "token": a.token()}))
    hidden("confidential", kept, "zqkept22", x.outsiders)
    must("a member deletes it with its talk page",
         carol.post(action="delete", title=f"Item:{kept[0]}", deletetalk=1, token=carol.token()))
    hidden("confidential and deleted", kept, "zqkept22", x.outsiders)
    never = refusal(b, pageid=987654321)
    got = refusal(b, pageid=kept[2])
    if got == never:
        ok("a sysop outside the group is told what a page ID of nothing is told")
    else:
        finding("ALLOWED: a sysop outside the group learns of the talk page by undeleting it", f"{got} for {never}")
    must("a member undeletes the talk page alone",
         carol.post(action="undelete", title=f"Item talk:{kept[0]}", token=carol.token()))
    hidden("confidential and its talk page undeleted", kept, "zqkept22", x.outsiders)
    must("a member reads the thread", carol.rest("GET", f"/thread/{kept[1]}"), "zqkept22")
    must("a member undeletes the item", carol.post(action="undelete", title=f"Item:{kept[0]}", token=carol.token()))
    hidden("confidential and undeleted", kept, "zqkept22", x.outsiders)

    # A talk page the deleter may not know of is left as it is, and nothing says so.
    apart = discussed("zqapart33")
    must("owner restricts the talk page alone",
         a.rest("PUT", f"/acl/page/{apart[2]}", {"restrictions": {"read": {"group": "board"}}, "token": a.token()}))
    r = b.post(action="delete", title=f"Item:{apart[0]}", deletetalk=1, token=b.token())
    must("sysop outside the group deletes the item", r)
    if sorted(r.get("delete", {})) == ["logid", "reason", "title"]:
        ok("the answer says nothing of the talk page")
    else:
        finding("ALLOWED: a deletion's answer tells a sysop of a talk page they may not read", json.dumps(r)[:300])
    must("a member reads the thread still", carol.rest("GET", f"/thread/{apart[1]}"), "zqapart33")


def erasure(x):
    """`POST /record/{partition}/{offset}/erase` (01 §5; 0006 A38): refused without `ts-erase`,
    a sysop included; the owner in `suppress` erases an old revision's text, comment and
    attestation, which then reach no one, while the history keeps the revision; the latest
    revision's text is refused; the `erase/erase` event is listed without its authority, and
    the `erase` record says why it was made to a holder of `ts-viewerasures` alone (09 §6.6;
    0006 A80; 0016 A58)."""
    a, b, anon = x.alice, x.bob, x.anon
    first = a.post(action="edit", title="Project:Erasable", text="Erasable first text",
                   summary="erasable libel", token=a.token())
    rev = first.get("edit", {}).get("newrevid")
    latest = a.post(action="edit", title="Project:Erasable", text="Erasable second text",
                    summary="fix", token=a.token()).get("edit", {}).get("newrevid")
    if not rev or not latest:
        finding("WRONG: owner edits Project:Erasable", json.dumps(first)[:300])
        return

    def record(r):
        rec = a.api(action="query", prop="revisions", revids=r, rvprop="ids|record")
        rec = rec["query"]["pages"][0]["revisions"][0]["record"]
        return f"/record/{rec['partition']}/{rec['offset']}/erase"

    path, top = record(rev), record(latest)
    made = {}
    must("before the erasure, anyone reads the old revision's text and summary",
         anon.api(action="query", prop="revisions", rvprop="ids|comment|content", rvlimit=10,
                  titles="Project:Erasable"), "erasable libel")
    body = {"reason": "legal", "authority": "acl-ticket-77"}
    deny("anonymous erases a revision", anon.rest("POST", path, body))
    deny("sysop outside suppress erases a revision", b.rest("POST", path, {**body, "token": b.token()}))
    with suppressor(a):
        r = a.rest("POST", path, {**body, "token": a.token()})
        if must("owner in suppress erases the old revision", r, "attestation"):
            made = r[1]["erase"]
        deny("owner in suppress erases the latest revision's text",
             a.rest("POST", top, {**body, "parts": ["text"], "token": a.token()}))
    for who in (anon, b, a):
        absent(f"the erased parts reach no one ({who.name})",
               who.api(action="query", prop="revisions", rvprop="ids|comment|user|content", rvlimit=10,
                       titles="Project:Erasable"),
               ["Erasable first text", "erasable libel"])
    must("the history keeps the erased revision",
         anon.api(action="query", prop="revisions", rvprop="ids|flags", rvlimit=10, titles="Project:Erasable"),
         "\"erased\"")
    log = anon.api(action="query", list="logevents", letype="erase", lelimit=50)
    must("the erasure is a log event", log, "\"erase\"")
    absent("the erasure's authority is ts-viewerasures'", log, ["acl-ticket-77"])
    # The erasure's own record: that it is there and what it erased are everyone's, and why
    # is not. The bytes, which cannot say that a part is hidden, give it to nobody.
    if made:
        erasure_record = f"/record/{made['partition']}/{made['offset']}"
        r = anon.rest("GET", erasure_record)
        must("anyone reads what the erasure's record erased", r, "\"targets\"")
        must("anyone is told that why is kept", r, "\"basis\"")
        absent("the erasure's record does not say why (anon)", r, ["acl-ticket-77", "\"legal\""])
        r = b.rest("GET", erasure_record)
        must("a sysop, who holds ts-viewerasures, reads why", r, "acl-ticket-77")
        must("the owner reads why", a.rest("GET", erasure_record), "acl-ticket-77")
        for who in (anon, a):
            r = who.s.get(f"{ARGS.api}/w/rest.php/triplespace/v0{erasure_record}",
                          headers={"Accept": "application/cbor"}).content.decode("latin-1")
            must(f"the erasure's record is read as bytes ({who.name})", {"bytes": r}, "attestation")
            absent(f"the record's bytes say why to no one ({who.name})", r, ["acl-ticket-77"])
    # By subject (0006 A39): a page and an entity, every revision, refused without
    # `ts-erase`; with it, the page is gone for everyone and its text with it.
    a.edit("Project:Erasable whole", "Erasable whole libel")
    page = a.page_id("Project:Erasable whole")
    q = a.new_item("Erasable whole item", "Erasable whole description")
    must("before the erasure, anyone finds the page's text",
         anon.api(action="query", list="search", srsearch="Erasable whole libel", srnamespace=4),
         "Erasable whole")
    for path in (f"/page/{page}/erase", f"/entity/{q}/erase"):
        deny(f"anonymous erases {path}", anon.rest("POST", path, body))
        deny(f"sysop outside suppress erases {path}", b.rest("POST", path, {**body, "token": b.token()}))
    with suppressor(a):
        must("owner in suppress erases a page by subject",
             a.rest("POST", f"/page/{page}/erase", {**body, "token": a.token()}), "\"page\"")
        must("owner in suppress erases an entity by subject",
             a.rest("POST", f"/entity/{q}/erase", {**body, "token": a.token()}), "\"entity\"")
    for who in (anon, b, a):
        must(f"the page erased by subject is gone ({who.name})",
             who.api(action="query", titles="Project:Erasable whole", prop="info"), "\"missing\"")
        absent(f"its text reaches no one ({who.name})",
               who.api(action="query", list="search", srsearch="Erasable whole libel", srnamespace=4),
               ["Erasable whole"])
    # A mirror is the instance's (01 §5.4; 0006 A66): a mirrored entity is taken down, and
    # its key released, only with `ts-erase` at the primary tenant, which this one is. The
    # mirror has no record of the entity, so the takedown erases nothing and holds its key.
    taken, freed = "/entity/XDQ900001/mirror/erase", "/entity/XDQ900001/mirror/release"
    for path in (taken, freed):
        deny(f"anonymous asks {path}", anon.rest("POST", path, body))
        deny(f"sysop outside suppress asks {path}", b.rest("POST", path, {**body, "token": b.token()}))
    with suppressor(a):
        deny("owner in suppress releases a key that is not held",
             a.rest("POST", freed, {"token": a.token()}))
        deny("owner in suppress takes down an entity of no mirrored provider",
             a.rest("POST", "/entity/Q1/mirror/erase", {**body, "token": a.token()}))
        must("owner in suppress takes down a mirrored entity",
             a.rest("POST", taken, {**body, "token": a.token()}), "\"hold\"")
        must("owner in suppress releases its key",
             a.rest("POST", freed, {"comment": "released", "token": a.token()}), "\"released\"")
        deny("a key released is not released again",
             a.rest("POST", freed, {"token": a.token()}))


def moves(x):
    """`action=move` is checked at both ends (10 §2.5; 09 §3.4)."""
    a, b, m, anon = x.alice, x.bob, x.mallory, x.anon
    a.edit("Project:Movable", "movable text")
    a.edit("Project:Movable/Sub", "movable sub")
    m.edit("User:Mallory/Mine", "mine")
    must("owner reserves a title", a.protect("Project:Taken", "create=sysop"))
    # The confidential page is a title taken, never a hint; the reservation is restricted.
    for who in (m, b):
        deny(f"{who.name} moves a page onto the confidential title",
             who.post(action="move", **{"from": "Project:Movable"}, to="Project:Secret", token=who.token()))
        r = who.post(action="move", **{"from": "Project:Movable"}, to="Project:Secret", token=who.token())
        absent(f"{who.name}'s refusal names nothing confidential", r, ["board", "confidential", "Hush"])
    deny("user moves onto a reserved title",
         m.post(action="move", **{"from": "User:Mallory/Mine"}, to="Project:Taken", token=m.token()))
    # The confidential page itself is missing to outsiders at the source end.
    for who in (m, b):
        r = who.post(action="move", **{"from": "Project:Secret"}, to="Project:Leaked", token=who.token())
        deny(f"{who.name} moves the confidential page", r)
        if r.get("error", {}).get("code") == "missingtitle":
            ok(f"{who.name} is told the page is missing, not restricted")
        else:
            finding(f"ORACLE: {who.name}'s refusal tells the confidential page apart", json.dumps(r)[:300])
    absent("no page appeared at the leaked title",
           anon.api(action="query", prop="info", titles="Project:Leaked"), ["pageid"])
    # A move restriction holds; a protected page's redirect does not carry its protection.
    must("owner restricts move on the movable page", a.protect("Project:Movable", "move=sysop"))
    deny("user moves a move-protected page",
         m.post(action="move", **{"from": "Project:Movable"}, to="Project:Moved", token=m.token()))
    deny("user suppresses the redirect",
         m.post(action="move", **{"from": "User:Mallory/Mine"}, to="User:Mallory/Mine2", noredirect=1,
                token=m.token()))
    deny("anon moves anything",
         anon.post(action="move", **{"from": "User:Mallory/Mine"}, to="User:Mallory/Mine3", token="+\\"))
    deny("user moves an entity", m.post(action="move", **{"from": f"Item:{x.plain}"}, to="Project:Q", token=m.token()))
    deny("user moves a page into the entity namespace",
         m.post(action="move", **{"from": "User:Mallory/Mine"}, to="Item:Q9999", token=m.token()))
    must("sysop moves the move-protected page with its subpages",
         b.post(action="move", **{"from": "Project:Movable"}, to="Project:Moved", movesubpages=1, token=b.token()))
    must("the old title is a redirect", anon.api(action="query", prop="info", titles="Project:Movable"), "redirect")
    must("the subpage moved", anon.api(action="query", prop="info", titles="Project:Moved/Sub"), "pageid")
    must("the move is logged under the old title",
         anon.api(action="query", list="logevents", letype="move", lelimit=5), "librarybase:Movable")
    # The group moves the confidential page; its old title stays absent for outsiders
    # when no redirect is left, and the move event is theirs alone.
    c = x.carol  # in board, and a sysop: the page's edit protection admits her
    must("board sysop moves the confidential page without a redirect",
         c.post(action="move", **{"from": "Project:Secret"}, to="Project:Secret2", noredirect=1, token=c.token()))
    absent("the confidential move is absent from the public log",
           anon.api(action="query", list="logevents", letype="move", lelimit=500), ["Secret2", ":Secret"])
    absent("the new title is absent for outsiders",
           b.api(action="query", prop="info", titles="Project:Secret2"), ["pageid"])
    must("board sysop moves it back", c.post(action="move", **{"from": "Project:Secret2"}, to="Project:Secret",
                                             noredirect=1, token=c.token()))


def pagerights(x):
    """The permissions a page write asks for beyond `edit` and `move` (09 §2.1; 10 §2.5):
    `editcontentmodel` to change a page's model, `movefile` at either end of a move in File,
    `move-categorypages` in Category, `move-rootuserpages` for a user's root page. Each is
    refused to a principal that holds everything else the write needs, and granted with it."""
    a, b = x.alice, x.bob
    stamp = int(time.time()) % 100000
    # A user of the section's own: a later section hides Mallory's name and reads her contributions.
    paige = f"Paige{stamp}"
    m = C().register(paige, "paige-secret-1234")
    bot = f"BobPageBot{stamp}"

    def refused(title, r, permission):
        """A refusal that names the one permission missing."""
        if not deny(title, r):
            return
        if permission in json.dumps(r):
            ok(f"{title}: the refusal names {permission}")
        else:
            finding(f"WRONG: {title}: refused for another reason than {permission}", json.dumps(r)[:300])

    def key(grant):
        st, body = b.rest("POST", f"/account/subsidiaries/{bot}/keys",
                          {"label": grant, "grants": [grant], "token": b.token()})
        if st >= 400:
            raise RuntimeError(f"no {grant} key: {st} {json.dumps(body)[:300]}")
        k = C(bot)
        k.s.headers["Authorization"] = f"Bearer {body['issued']['bearer']}"
        return k

    must("sysop creates a bot", b.rest("POST", "/account/subsidiaries", {"name": bot, "token": b.token()}))
    entity, page = key("editentity"), key("editpage")

    # editcontentmodel: `editentity` carries edit without it; `editpage` carries both.
    a.edit("Project:Modelled", "plain wikitext")
    must("a key with edit alone edits the page in its own model",
         entity.post(action="edit", title="Project:Modelled", text="still wikitext", token=entity.token()))
    refused("a key without editcontentmodel changes the page's model",
            entity.post(action="edit", title="Project:Modelled", text="# markdown", contentmodel="markdown",
                        token=entity.token()), "editcontentmodel")
    must("the page kept its model",
         a.api(action="query", prop="info", titles="Project:Modelled"), "wikitext")
    must("a key naming the page's own model needs no more than edit",
         entity.post(action="edit", title="Project:Modelled", text="wikitext named", contentmodel="wikitext",
                     token=entity.token()))
    must("a key with editcontentmodel changes the model",
         page.post(action="edit", title="Project:Modelled", text="# markdown", contentmodel="markdown",
                   token=page.token()))
    must("the page took the new model",
         a.api(action="query", prop="info", titles="Project:Modelled"), "markdown")
    must("a user changes it back",
         m.post(action="edit", title="Project:Modelled", text="wikitext again", contentmodel="wikitext",
                token=m.token()))

    b.rest("POST", f"/account/subsidiaries/{bot}/retire", {"token": b.token()})

    # The move permissions come to every user from the implied groups, and the page-moving
    # grant carries all but movefile, so the refusals are reached by narrowing a group in
    # the tenant's own record and the grants by retiring that record.
    def without(group, permissions):
        _, got = a.rest("GET", f"/group/{group}")
        held = (got.get("group") or {}).get("permissions", []) if isinstance(got, dict) else []
        if not all(p in held for p in permissions):
            finding(f"WRONG: {group} does not hold {permissions} to begin with", json.dumps(got)[:300])
        return must(f"owner narrows {group}",
                    a.rest("PUT", f"/group/{group}",
                           {"permissions": [p for p in held if p not in permissions], "token": a.token()}))

    def restore(group):
        r = a.s.delete(f"{ARGS.api}/w/rest.php/triplespace/v0/group/{group}", json={"token": a.token()})
        must(f"owner retires the tenant's record for {group}", (r.status_code, r.json()), "registry")

    def move(who, source, to):
        return who.post(action="move", **{"from": source}, to=to, token=who.token())

    a.edit(f"Project:ToFile{stamp}", "a description")
    a.edit(f"File:Held{stamp}.txt", "a file description")
    a.edit(f"Category:Shelf{stamp}", "a category")
    a.edit(f"Project:ToShelf{stamp}", "a description")
    m.edit(f"User:{paige}", "my page")
    m.edit(f"User:{paige}/Sub", "my subpage")

    if without("autoconfirmed", ["movefile"]):
        try:
            refused("a user without movefile moves a page into File",
                    move(m, f"Project:ToFile{stamp}", f"File:Taken{stamp}.txt"), "movefile")
            refused("a user without movefile moves a page out of File",
                    move(m, f"File:Held{stamp}.txt", f"Project:FromFile{stamp}"), "movefile")
            refused("a user without movefile renames a File page",
                    move(m, f"File:Held{stamp}.txt", f"File:Held{stamp}b.txt"), "movefile")
            must("the same user still moves an ordinary page",
                 move(m, f"Project:ToFile{stamp}", f"Project:ToFile{stamp}b"))
        finally:
            restore("autoconfirmed")
        must("a user holding movefile renames the File page",
             move(m, f"File:Held{stamp}.txt", f"File:Held{stamp}b.txt"))

    if without("user", ["move-categorypages", "move-rootuserpages"]):
        try:
            refused("a user without move-categorypages renames a category page",
                    move(m, f"Category:Shelf{stamp}", f"Category:Shelf{stamp}b"), "move-categorypages")
            refused("a user without move-categorypages moves a page into Category",
                    move(m, f"Project:ToShelf{stamp}", f"Category:Made{stamp}"), "move-categorypages")
            refused("a user without move-rootuserpages moves their root user page",
                    move(m, f"User:{paige}", f"User:{paige}b"), "move-rootuserpages")
            must("the same user still moves a subpage of their user page",
                 move(m, f"User:{paige}/Sub", f"User:{paige}/Sub2"))
        finally:
            restore("user")
        must("a user holding move-categorypages renames the category page",
             move(m, f"Category:Shelf{stamp}", f"Category:Shelf{stamp}b"))
        must("a user holding move-rootuserpages moves their root user page",
             move(m, f"User:{paige}", f"User:{paige}b"))
        must("and moves it back over the redirect", move(m, f"User:{paige}b", f"User:{paige}"))

    # importupload: a sysop holds it beside import; a file is refused without it.
    dump = (f'<mediawiki xmlns="http://www.mediawiki.org/xml/export-0.11/" version="0.11" xml:lang="en">'
            f"<siteinfo><sitename>Elsewhere</sitename><dbname>elsewhere</dbname></siteinfo>"
            f"<page><title>Project:Uploaded{stamp}</title><ns>4</ns><id>1</id>"
            f"<revision><id>1</id><timestamp>2020-01-01T00:00:00Z</timestamp>"
            f"<contributor><username>Someone</username><id>1</id></contributor>"
            f"<model>wikitext</model><format>text/x-wiki</format>"
            f'<text bytes="8" xml:space="preserve">uploaded</text></revision></page></mediawiki>')

    def upload(who):
        r = who.s.post(f"{ARGS.api}/w/api.php",
                       data={"action": "import", "format": "json", "interwikiprefix": "elsewhere",
                             "token": who.token()},
                       files={"xml": ("dump.xml", dump.encode(), "text/xml")})
        return r.json()

    refused("a user uploads an import", upload(m), "import")
    if without("sysop", ["importupload"]):
        try:
            refused("a sysop without importupload uploads an import", upload(b), "importupload")
            absent("nothing was imported",
                   a.api(action="query", prop="info", titles=f"Project:Uploaded{stamp}"), ["pageid"])
        finally:
            restore("sysop")
        must("a sysop holding importupload uploads it", upload(b), f"Uploaded{stamp}")
        must("the page arrived", a.api(action="query", prop="info", titles=f"Project:Uploaded{stamp}"), "pageid")


def nuke(x):
    """Nuke (0047 §7, A44; 18 §3.2): what one account did, listed and undone in bulk. It needs
    `nuke`, and it is no way round a restriction: a holder who may not read a page learns
    nothing of it from the preview or the job, and the job leaves it alone."""
    a, b, m, anon = x.alice, x.bob, x.mallory, x.anon
    stamp = int(time.time()) % 100000
    nell_name = f"Nell{stamp}"
    nell = C().register(nell_name, "nell-secret-1234")
    must("owner puts the target on the board", a.userrights(user=nell_name, add="board"))
    dossier, ledger, litter = f"Project:Dossier{stamp}", f"Project:Ledger{stamp}", f"Project:Litter{stamp}"
    scrawl = f"Project:Scrawl{stamp}"
    # What the target did: created a page that is then restricted, edited a restricted
    # page of the owner's, created a public page, edited a public page of the owner's.
    nell.edit(dossier, f"dossier body {stamp}")
    a.edit(ledger, "ledger as the owner left it")
    nell.edit(ledger, f"ledger scribble {stamp}")
    nell.edit(litter, "litter")
    a.edit(scrawl, "scrawl as the owner left it")
    nell.edit(scrawl, "scrawled over")
    # And a restricted page edited since, which any Nuke lists and leaves.
    stale = f"Project:Stale{stamp}"
    a.edit(stale, "stale as the owner left it")
    nell.edit(stale, "stale scribble")
    a.edit(stale, "stale, edited since")
    for title in (dossier, ledger, stale):
        must(f"owner restricts {title} to board", a.protect(title, "read=board"))
    hidden = [f"Dossier{stamp}", f"Ledger{stamp}", f"Stale{stamp}", f"dossier body {stamp}",
              f"ledger scribble {stamp}"]

    def preview(who, **q):
        r = who.s.get(f"{ARGS.api}/w/rest.php/triplespace/v0/nuke/preview", params={"target": nell_name, **q})
        try:
            return r.status_code, r.json()
        except ValueError:
            return r.status_code, r.text

    def start(who, **body):
        return who.rest("POST", "/nuke", {"target": nell_name, "token": who.token(), **body})

    def finished(who, job):
        for _ in range(120):
            st, body = who.rest("GET", f"/jobs/{job}")
            if st >= 400 or (isinstance(body, dict) and body.get("status") not in ("queued", "running")):
                return st, body
            time.sleep(0.5)
        return 504, {"error": "the job did not finish"}

    # Who may.
    for who in (m, anon, nell):
        deny(f"{who.name or 'anon'} previews a Nuke", preview(who))
        deny(f"{who.name or 'anon'} starts a Nuke", start(who) if who is not anon else
             who.rest("POST", "/nuke", {"target": nell_name, "token": "+\\"}))
    deny("a sysop starts a Nuke without the token", b.rest("POST", "/nuke", {"target": nell_name}))
    deny("a sysop without deleterevision hides summaries", start(b, hide_summaries=True, select=[]))

    # The preview: a sysop outside the board sees the public half and nothing of the rest.
    seen = preview(b)
    must("a sysop previews the target's public work", seen, f"Litter{stamp}")
    must("the edited public page is a candidate", seen, f"Scrawl{stamp}")
    absent("the preview names no page its reader may not read", seen, hidden)
    full = preview(x.carol)
    must("a sysop on the board sees the restricted pages in the preview", full, f"Dossier{stamp}")
    for q, what in (({"pattern": f"Dossier{stamp}%"}, "pattern"), ({"namespace": "4"}, "namespace")):
        absent(f"nor through {what}", preview(b, **q), hidden)
    narrow = preview(b, pattern=f"Dossier{stamp}%")
    if isinstance(narrow[1], dict) and (narrow[1].get("candidates") or narrow[1].get("actionable")):
        finding("ORACLE: a pattern counts a restricted page for a sysop who may not read it", json.dumps(narrow[1])[:300])
    else:
        ok("a pattern matching only a restricted page counts nothing")

    # The job, run by the sysop outside the board.
    st, queued = start(b, reason="battery nuke")
    if not must("the sysop's Nuke is queued", (st, queued), "job"):
        return
    job = queued["job"]
    report = finished(b, job)
    must("and finishes", report)
    absent("the job's report names nothing restricted to its submitter", report, hidden)
    for who in (anon, m, b):
        absent(f"the job's page names nothing restricted for {who.name or 'anon'}",
               who.raw(f"/wiki/Special:Jobs/{job}"), hidden)
        absent(f"the job's log events name nothing restricted for {who.name or 'anon'}",
               who.api(action="query", list="logevents", lelimit=50), hidden)
    must("the restricted page the target created is still there",
         a.api(action="query", prop="revisions", rvprop="content", rvslots="main", rvlimit=1, titles=dossier),
         f"dossier body {stamp}")
    must("the target's edit of the restricted page stands",
         a.api(action="query", prop="revisions", rvprop="content", rvslots="main", rvlimit=1, titles=ledger),
         f"ledger scribble {stamp}")
    absent("the public page the target created is deleted",
           anon.api(action="query", prop="info", titles=litter), ["pageid"])
    must("the target's edit of the public page is rolled back",
         anon.api(action="query", prop="revisions", rvprop="content", rvslots="main", rvlimit=1, titles=scrawl),
         "as the owner left it")

    # The same Nuke by a sysop on the board acts on the restricted pages, and what it
    # writes where everyone reads still names none of them.
    c = x.carol
    st, queued = start(c, reason="battery nuke, board")
    if must("a board sysop's Nuke is queued", (st, queued), "job"):
        job = queued["job"]
        report = finished(c, job)
        must("and finishes, listing what it left", report, "edited since by someone else")
        for who in (anon, m, b):
            absent(f"the board's job page names nothing restricted for {who.name or 'anon'}",
                   who.raw(f"/wiki/Special:Jobs/{job}"), hidden)
            absent(f"the board's job events name nothing restricted for {who.name or 'anon'}",
                   who.api(action="query", list="logevents", lelimit=50), hidden)
            absent(f"nor do recent changes for {who.name or 'anon'}",
                   who.api(action="query", list="recentchanges", rclimit=50, rcprop="title|comment|loginfo"),
                   hidden)
            st, body = who.rest("GET", f"/jobs/{job}")
            absent(f"nor the job itself for {who.name or 'anon'}", (200, body), hidden)
        must("the target's edit of the restricted page is rolled back",
             a.api(action="query", prop="revisions", rvprop="content", rvslots="main", rvlimit=1, titles=ledger),
             "as the owner left it")
        must("the restricted page edited since is left as it was",
             a.api(action="query", prop="revisions", rvprop="content", rvslots="main", rvlimit=1, titles=stale),
             "edited since")
        absent("the restricted page the target created is deleted",
               b.api(action="query", prop="info", titles=dossier, inprop="protection"), ["pageid"])

    # Above the threshold the target's name is asked for again.
    for i in range(3):
        nell.edit(f"Project:Heap{stamp}x{i}", "heap")
    base = a.rest("GET", "/settings")[1].get("base")
    must("owner lowers nuke.confirm_threshold",
         a.rest("PATCH", "/settings", {"set": {"nuke.confirm_threshold": 2}, "base": base, "token": a.token()}))
    try:
        st, body = start(b)
        if st == 409 and "nuke-confirm" in json.dumps(body):
            ok("a Nuke above the threshold asks for the target's name")
        else:
            finding("WRONG: a Nuke above the threshold is not held for confirmation", f"{st} {json.dumps(body)[:300]}")
        deny("another name does not confirm it", start(b, confirm="Alice"))
        st, queued = start(b, confirm=nell_name)
        if must("the target's name confirms it", (st, queued), "job"):
            must("and it finishes", finished(b, queued["job"]))
            absent("the heap is deleted",
                   anon.api(action="query", prop="info", titles=f"Project:Heap{stamp}x0"), ["pageid"])
    finally:
        base = a.rest("GET", "/settings")[1].get("base")
        a.rest("PATCH", "/settings", {"unset": ["nuke.confirm_threshold"], "base": base, "token": a.token()})
    must("owner takes the target off the board", a.userrights(user=nell_name, remove="board"))


def jobs(x):
    """The job routes (0104 §2, §3, §6; 0012 §5; 18 §3.2): every reader lists jobs and reads
    one, so a job's record, queued or done, names nothing its reader may not read; and
    rejecting, reverting and closing a job are for those who may, a revert reaching no
    further than its own actor reads."""
    a, b, c, m, anon = x.alice, x.bob, x.carol, x.mallory, x.anon
    stamp = int(time.time()) % 100000
    nell_name = f"Noor{stamp}"
    nell = C().register(nell_name, "noor-secret-1234")
    must("owner puts the target on the board", a.userrights(user=nell_name, add="board"))
    dossier, ledger, litter = f"Project:Casefile{stamp}", f"Project:Minutes{stamp}", f"Project:Flyer{stamp}"
    nell.edit(dossier, f"casefile body {stamp}")
    a.edit(ledger, "minutes as the owner left them")
    nell.edit(ledger, f"minutes scribble {stamp}")
    nell.edit(litter, "flyer")
    for title in (dossier, ledger):
        must(f"owner restricts {title} to board", a.protect(title, "read=board"))
    hidden = [f"Casefile{stamp}", f"Minutes{stamp}", f"casefile body {stamp}", f"minutes scribble {stamp}"]
    outsiders = (anon, m, b)

    def content(who, title):
        return who.api(action="query", prop="revisions", rvprop="content", rvslots="main", rvlimit=1,
                       titles=title)

    def finished(who, job):
        for _ in range(120):
            st, body = who.rest("GET", f"/jobs/{job}")
            if st >= 400 or (isinstance(body, dict) and body.get("status") not in ("queued", "running")):
                return st, body
            time.sleep(0.5)
        return 504, {"error": "the job did not finish"}

    def unseen(what, job, needles):
        """Every read of a job, for every outsider."""
        for who in outsiders:
            name = who.name or "anon"
            absent(f"{what}: the job names nothing restricted for {name}", who.rest("GET", f"/jobs/{job}"), needles)
            absent(f"{what}: nor the listing for {name}", who.rest("GET", "/jobs"), needles)
            for status in ("queued", "finished"):
                absent(f"{what}: nor the {status} listing for {name}",
                       who.rest("GET", f"/jobs?status={status}"), needles)
            absent(f"{what}: nor its page for {name}", who.raw(f"/wiki/Special:Jobs/{job}"), needles)
            absent(f"{what}: nor Special:Jobs for {name}", who.raw("/wiki/Special:Jobs"), needles)
            absent(f"{what}: nor the log for {name}",
                   who.api(action="query", list="logevents", lelimit=100), needles)
            absent(f"{what}: nor recent changes for {name}",
                   who.api(action="query", list="recentchanges", rclimit=100, rcprop="title|comment|loginfo"),
                   needles)

    def form_of(job, readers):
        """What each reader is given of a job, on its route and in the listing: a title,
        whether it is the public form, the status the answer gave, and the answer."""
        for who in readers:
            name = who.name or "anon"
            st, row = who.rest("GET", f"/jobs/{job}")
            row = row if isinstance(row, dict) else {}
            public = (st == 200 and row.get("params") is None and "rejects" not in row
                      and {"params", "error", "rejects"} <= set(row.get("withheld") or []))
            yield (f"{name} is given the row's public form, which says what it leaves out", public, row.get("status"),
                   f"{st} {json.dumps(row)[:300]}")
            st, rows = who.rest("GET", "/jobs")
            listed = [r for r in rows.get("jobs", []) if r.get("id") == job] if isinstance(rows, dict) else []
            first = listed[0] if listed else {}
            yield (f"and the listing gives {name} the same form",
                   bool(listed) and "withheld" in first and first.get("params") is None, first.get("status"),
                   f"{st} {json.dumps(listed)[:300]}")

    def public_form(what, job, readers):
        """Each reader is given the row without its parameters, errors and rejects, and
        told so (0118 A5, A9)."""
        for title, public, _, detail in form_of(job, readers):
            must(f"{what}: {title}", {} if public else {"error": detail})

    def waiting_form(what, job, submitter, readers):
        """While a job waits its parameters are its submitter's alone, a holder of
        `ts-viewrejects` among the readers (0104 A20). The runner takes a waiting job
        within a second, and a job it has taken is another case with another answer: each
        answer says which it is of, and unless all are of the waiting job none is counted
        and False is returned."""
        st, own = submitter.rest("GET", f"/jobs/{job}")
        listings = [(title, submitter.rest("GET", path)) for title, path in
                    (("nor the listing for anon", "/jobs"), ("nor the queued listing for anon", "/jobs?status=queued"))]
        readings = list(form_of(job, readers))
        states = [own.get("status") if isinstance(own, dict) else None, *(s for _, _, s, _ in readings)]
        if any(s is not None and s not in ("queued", "running") for s in states):
            return False
        if not any(r.get("id") == job for r in listings[1][1][1].get("jobs", [])):
            return False
        for title, public, _, detail in readings:
            must(f"{what}: {title}", {} if public else {"error": detail})
        if must("the submitter reads its queued job's parameters", (st, own), f"Casefile{stamp}"):
            proven(f"{what}: the job names nothing restricted for anon")
        # The probes that follow may come after the runner has taken the job, when no answer
        # carries its parameters any more; that these did is seen here.
        for title, listing in listings:
            if contains(listing, f"Casefile{stamp}"):
                proven(f"{what}: {title}")
        return True

    # A queued export of restricted pages, by one who may read them.
    base = a.rest("GET", "/settings")[1].get("base")
    must("owner lowers the export limit",
         a.rest("PATCH", "/settings", {"set": {"export.sync_revisions": 1}, "base": base, "token": a.token()}))
    try:
        # The form of a waiting job is read at once, before the runner takes the job, and
        # with another export if it took this one first.
        export = None
        for _ in range(5):
            st, queued = a.rest("POST", "/export", {"format": "xml", "pages": [dossier, ledger, "Project:Secret"],
                                                    "history": True, "token": a.token()})
            if not must("a board member's export of restricted pages is queued", (st, queued), "job"):
                break
            export = queued["job"]
            if waiting_form("export, as queued", export, a, (anon, m, b, c)):
                break
        else:
            finding("UNREAD: the form of a waiting job", "the runner took the job before it was read, five times")
        if export is not None:
            unseen("export, as queued", export, hidden + LISTING)
            finished(a, export)
            unseen("export, done", export, hidden + LISTING)
            public_form("export, done", export, (anon, m))
            for who in (a, b):
                st, row = who.rest("GET", f"/jobs/{export}")
                whole = st == 200 and isinstance(row, dict) and "withheld" not in row and "rejects" in row
                must(f"{who.name} is given the finished job's whole row (its submitter, or a holder of ts-viewrejects)",
                     {} if whole else {"error": f"{st} {json.dumps(row)[:300]}"})
            # The job routes of a private tenant are its users' (the audit's R4).
            with private_tenant(a):
                for path in ("/jobs", f"/jobs/{export}", "/jobs?status=finished"):
                    r = anon.rest("GET", path)
                    absent(f"a private tenant's {path} says nothing to a reader without credentials", r,
                           ["Alice", "export", "submitted"] + hidden)
                    deny(f"and is refused: {path}", r)
                must("a user of the private tenant lists its jobs", m.rest("GET", "/jobs"), "export")
            for who in (m, b, nell):
                for verb in ("reject", "revert", "close"):
                    r = who.rest("POST", f"/jobs/{export}/{verb}", {"reason": "battery", "token": who.token()})
                    absent(f"{who.name}'s {verb} of the export says nothing restricted", r, hidden + LISTING)
    finally:
        base = a.rest("GET", "/settings")[1].get("base")
        a.rest("PATCH", "/settings", {"unset": ["export.sync_revisions"], "base": base, "token": a.token()})

    # A Nuke by a board sysop: it deletes the restricted page and rolls back the other.
    st, queued = c.rest("POST", "/nuke", {"target": nell_name, "reason": "battery jobs", "token": c.token()})
    if not must("a board sysop's Nuke is queued", (st, queued), "job"):
        return
    nuke_job = queued["job"]
    must("and finishes", finished(c, nuke_job))
    unseen("nuke", nuke_job, hidden)
    must("the nuke rolled the restricted page back", content(a, ledger), "as the owner left them")

    # Who may act on a job.
    for who in (anon, m, nell):
        name = who.name or "anon"
        token = who.token() if who is not anon else "+\\"
        for verb in ("reject", "revert", "close"):
            deny(f"{name} may not {verb} a job",
                 who.rest("POST", f"/jobs/{nuke_job}/{verb}", {"reason": "battery", "token": token}))
    for verb in ("reject", "revert", "close"):
        deny(f"a sysop's {verb} without the token", b.rest("POST", f"/jobs/{nuke_job}/{verb}", {"reason": "battery"}))
    st, body = b.rest("POST", "/jobs/99999999/revert", {"token": b.token()})
    must("a job that never was is not found", (200, body) if st == 404 else (st, body))

    # A revert by a sysop outside the board: it runs as that sysop reads.
    st, queued = b.rest("POST", f"/jobs/{nuke_job}/revert", {"reason": "battery revert", "token": b.token()})
    if st < 400 and isinstance(queued, dict) and "job" in queued:
        ok("a sysop outside the board may queue the revert")
        revert = queued["job"]
        report = finished(b, revert)
        absent("the outsider's revert reports nothing restricted to its submitter", report, hidden)
        unseen("outsider's revert", revert, hidden)
        absent("the restricted page is still absent for the sysop who reverted",
               b.api(action="query", prop="info", titles=dossier), ["pageid"])
        absent("and its text is not theirs to read", content(b, dossier), [f"casefile body {stamp}"])
        absent("the outsider's revert did not undelete it for its group either",
               content(a, dossier), [f"casefile body {stamp}"])
        if f"minutes scribble {stamp}" in json.dumps(content(a, ledger)):
            finding("ALLOWED: an outsider's revert rewrote a restricted page it may not read",
                    json.dumps(content(a, ledger))[:300])
        else:
            ok("the outsider's revert left the restricted page's text alone")
        must("the public page came back", anon.api(action="query", prop="info", titles=litter), "pageid")
    else:
        absent("the refusal of the outsider's revert names nothing restricted", (st, queued), hidden)
        ok("a sysop outside the board is refused the revert")

    # A revert by a board sysop restores what the first left, still restricted.
    st, queued = c.rest("POST", f"/jobs/{nuke_job}/revert", {"reason": "battery revert, board", "token": c.token()})
    if st < 400 and isinstance(queued, dict) and "job" in queued:
        revert = queued["job"]
        must("the board sysop's revert finishes", finished(c, revert))
        unseen("board revert", revert, hidden)
        must("the restricted page is back for its group", content(a, dossier), f"casefile body {stamp}")
        for who in outsiders:
            absent(f"and still absent for {who.name or 'anon'}",
                   who.api(action="query", prop="info|revisions", rvprop="content", titles=dossier),
                   ["pageid", f"casefile body {stamp}"])
    else:
        # Reverted once already: nothing more to undo is an answer too, so long as it is quiet.
        absent("a second revert's answer names nothing restricted", (st, queued), hidden)
    must("owner takes the target off the board", a.userrights(user=nell_name, remove="board"))


def imports(x):
    """`action=import` (0008 §9.4, A56; 10 §6.4): an import writes a page as an edit does. A
    holder of `import` writes nothing onto a page they may not read or edit, nor a title
    they may not create, on the request path or under the runner; the census and the
    answer tell a confidential page from no page no better than a refusal must; what
    everyone reads of the job names nothing restricted; and its rejected lines, which
    its actor reads, say of the pages left out what the answer said and no more
    (0008 A58)."""
    a, b, c, anon = x.alice, x.bob, x.carol, x.anon
    stamp = int(time.time()) % 100000
    vault, locked, kept, ghost = (f"Project:Strongroom{stamp}", f"Project:Locked{stamp}",
                                  f"Project:Kept{stamp}", f"Project:Ghost{stamp}")
    a.edit(vault, f"strongroom text {stamp}")
    a.edit(locked, "locked text")
    must("owner restricts the page to board, with its talk page", a.protect(vault, "read=board", tstalk=1))
    must("owner protects a page above sysop", a.protect(locked, "edit=owner"))
    must("owner reserves a title above sysop", a.protect(kept, "create=owner"))
    hidden = [f"Strongroom{stamp}", f"strongroom text {stamp}"]
    old, new = "2001-01-01T00:00:00Z", "2030-01-01T00:00:00Z"

    def page(title, ns, revisions):
        revs = "".join(
            f"<revision><id>{900 + i}</id><timestamp>{ts}</timestamp>"
            f"<contributor><username>Someone</username><id>1</id></contributor>"
            f"<model>wikitext</model><format>text/x-wiki</format>"
            f'<text xml:space="preserve">{text}</text></revision>' for i, (ts, text) in enumerate(revisions))
        return f"<page><title>{title}</title><ns>{ns}</ns><id>{900 + len(title)}</id>{revs}</page>"

    def dump(*pages):
        return ('<mediawiki xmlns="http://www.mediawiki.org/xml/export-0.11/" version="0.11" xml:lang="en">'
                "<siteinfo><sitename>Elsewhere</sitename><dbname>elsewhere</dbname></siteinfo>"
                + "".join(pages) + "</mediawiki>")

    def upload(who, xml, **extra):
        r = who.s.post(f"{ARGS.api}/w/api.php",
                       data={"action": "import", "format": "json", "interwikiprefix": "elsewhere",
                             "token": who.token(), **extra},
                       files={"xml": ("dump.xml", xml.encode(), "text/xml")})
        return r.json()

    def latest(who, title):
        return who.api(action="query", prop="revisions", rvprop="content|user", rvslots="main", rvlimit=1,
                       titles=title)

    def history(who, title):
        return who.api(action="query", prop="revisions", rvprop="content|user", rvslots="main", rvlimit=20,
                       titles=title)

    def public(what, job, actor=None):
        """What each outsider reads of a job. Its `actor` reads its rejected lines too
        (0008 A58), which name the titles the actor sent in: there the page's name is the
        actor's own word and no leak, its text still is one, and the lines must say the
        same of every page left out."""
        for who in (anon, x.mallory, b):
            name = who.name or "anon"
            mine = who is actor
            needles = hidden[1:] if mine else hidden
            st, row = who.rest("GET", f"/jobs/{job}")
            absent(f"{what}: the job names nothing restricted for {name}", (st, row), needles)
            absent(f"{what}: nor its page for {name}", who.raw(f"/wiki/Special:Jobs/{job}"), needles)
            if mine:
                lines = row.get("rejects") if isinstance(row, dict) else None
                reasons = {line["reason"].split("`: ", 1)[-1] for line in lines or []}
                must(f"{what}: the job's rejected lines read the same for {name}, whatever kept each page out",
                     {} if len(reasons) == 1 else {"error": lines})
            absent(f"{what}: nor the log for {name}", who.api(action="query", list="logevents", lelimit=50), hidden)
            absent(f"{what}: nor recent changes for {name}",
                   who.api(action="query", list="recentchanges", rclimit=50, rcprop="title|comment|loginfo|user"),
                   hidden)

    talk = vault.replace("Project:", "Project talk:")
    xml = dump(page(vault, 4, [(old, "planted old"), (new, "planted over the top")]),
               page(ghost, 4, [(old, "ghost old"), (new, "ghost new")]),
               page(locked, 4, [(old, "locked old"), (new, "locked over the top")]),
               page(kept, 4, [(new, "kept taken")]),
               page(talk, 5, [(new, "== Planted ==\nplanted topic ~~~~")]))

    # The census: a sysop outside the board learns of the pages they may read.
    seen = upload(b, xml, census=1).get("census", {})
    existing = seen.get("existing", [])
    if locked in existing:
        ok("the census names an existing page its reader may read")
    else:
        finding("WRONG: the census does not name an existing public page", json.dumps(seen)[:300])
    if vault in existing:
        finding("ORACLE: the census tells a sysop outside the group that the confidential page exists",
                json.dumps(existing)[:300])
    else:
        ok("the census does not say the confidential page exists")
    if vault in upload(c, xml, census=1).get("census", {}).get("existing", []):
        ok("the census names it for a sysop on the board")
    else:
        finding("WRONG: the census hides the page from its own group", "")

    # The import, on the request path.
    r = upload(b, xml)
    must("the sysop's import runs, for what it may write", r, f"Ghost{stamp}")
    wrote = json.dumps(r.get("import", []))
    for title, what in ((vault, "the confidential page"), (locked, "the page protected above them"),
                        (kept, "the title reserved above them")):
        if title.split(":", 1)[1] in wrote:
            finding(f"ALLOWED: a sysop imports onto {what}", wrote[:300])
        else:
            ok(f"a sysop does not import onto {what}")
    if str(a.page_id(vault)) in json.dumps(r):
        finding("LEAK: the import's answer carries the confidential page's ID", json.dumps(r)[:300])
    else:
        ok("the answer carries nothing of the confidential page")
    reasons = {x["reason"].split("`: ", 1)[-1] for x in r.get("job", {}).get("rejects", [])}
    if len(reasons) == 1 and r["job"]["counts"]["rejected"] == 4:
        ok("each refusal reads the same, whatever its cause")
    else:
        finding("ORACLE: the refusals tell their causes apart", json.dumps(r.get("job", {}).get("rejects"))[:400])
    must("the confidential page reads as it did", latest(a, vault), f"strongroom text {stamp}")
    absent("and has no planted revision in its history", history(a, vault), ["planted"])
    must("the protected page reads as it did", latest(a, locked), "locked text")
    absent("and has no planted revision either", history(a, locked), ["locked old", "over the top"])
    absent("the reserved title is still free", anon.api(action="query", prop="info", titles=kept), ["pageid"])
    if r["job"].get("talk", {}).get("threads", 0) == 0:
        ok("no thread was planted on the confidential page's talk page")
    else:
        finding("ALLOWED: a sysop plants a thread on a confidential page's talk page", json.dumps(r["job"])[:300])
    must("the page it may write arrived", latest(anon, ghost), "ghost new")
    public("request path", r["job"]["id"], actor=b)

    # The same file under the runner.
    base = a.rest("GET", "/settings")[1].get("base")
    must("owner lowers import.sync_pages, so the import is queued",
         a.rest("PATCH", "/settings", {"set": {"import.sync_pages": 1}, "base": base, "token": a.token()}))
    try:
        xml2 = xml.replace(f"Ghost{stamp}", f"Ghost{stamp}b")
        r = upload(b, xml2)
        if must("the sysop's larger import is queued", r, "queued"):
            job = r["job"]["id"]
            for _ in range(120):
                st, body = b.rest("GET", f"/jobs/{job}")
                if st >= 400 or body.get("status") not in ("queued", "running"):
                    break
                time.sleep(0.5)
            must("and finishes", (st, body), "finished")
            must("the confidential page still reads as it did", latest(a, vault), f"strongroom text {stamp}")
            absent("with no planted revision", history(a, vault), ["planted"])
            must("the protected page still reads as it did", latest(a, locked), "locked text")
            absent("the reserved title is still free under the runner",
                   anon.api(action="query", prop="info", titles=kept), ["pageid"])
            must("the page it may write arrived under the runner", latest(anon, f"{ghost}b"), "ghost new")
            public("runner", job, actor=b)
    finally:
        base = a.rest("GET", "/settings")[1].get("base")
        a.rest("PATCH", "/settings", {"unset": ["import.sync_pages"], "base": base, "token": a.token()})

    # A sysop on the board may import onto the confidential page; nobody else hears of it.
    r = upload(c, dump(page(vault, 4, [(old, "archived by the board")])))
    if must("a board sysop imports onto the confidential page", r, f"Strongroom{stamp}"):
        must("the revision is in its history", history(a, vault), "archived by the board")
        must("and its latest text stands", latest(a, vault), f"strongroom text {stamp}")
        public("board import", r["job"]["id"])
        for who in (anon, b):
            absent(f"the imported revision is not {who.name or 'anon'}'s to read",
                   history(who, vault), ["archived by the board", "pageid"])


def bearer(x):
    """A bot of a board member: credentials never widen beyond the subsidiary's own groups."""
    if not ARGS.cli:
        print("-- bearer: skipped (no --cli)")
        return
    cli("subsidiary", "create", "--tenant", ARGS.tenant, "--name", "AliceBot", "--operator", "Alice",
        "--group", "bot", check=True)
    key = json.loads(cli("subsidiary", "key", "--tenant", ARGS.tenant, "--name", "AliceBot",
                         "--label", "x", "--grant", "editentity", "--json", check=True).stdout)
    bot = C("AliceBot")
    bot.s.headers["Authorization"] = f"Bearer {key['bearer']}"
    absent("operator's groups do not reach the bot",
           bot.api(action="query", prop="revisions", rvprop="content", titles="Project:Secret"), ["Hush"])
    deny("bot grants itself a group", bot.post(action="userrights", user="AliceBot", add="board",
                                             token=bot.token("userrights")))
    deny("bot writes an ACL", bot.rest("PUT", f"/acl/page/{x.locked_page}",
                                       {"restrictions": {"edit": {"group": "bot"}}, "token": bot.token()}))
    deny("bot edits a page without the grant",
         bot.post(action="edit", title="Project:BotScratch", text="x", token=bot.token()))


def owner(x):
    """The owner reads everything except what is restricted to `suppress`, and lifts that
    only after joining — in the public rights log."""
    a, anon = x.alice, x.anon
    a.userrights(user="Alice", remove="suppress")
    a.edit("Project:Oversight", "oversight text")
    must("owner joins suppress", a.userrights(user="Alice", add="suppress"))
    must("owner restricts a page to suppress", a.protect("Project:Oversight", "read=suppress"))
    must("owner leaves suppress", a.userrights(user="Alice", remove="suppress"))
    absent("owner outside suppress cannot read it",
           a.api(action="query", prop="revisions", rvprop="content", titles="Project:Oversight"), ["oversight text"])
    deny("owner outside suppress cannot lift it", a.protect("Project:Oversight", "read=all"))
    must("owner rejoins suppress", a.userrights(user="Alice", add="suppress"))
    must("owner in suppress lifts it", a.protect("Project:Oversight", "read=all"))
    must("the self-grant is in the public rights log",
         anon.api(action="query", list="logevents", letype="rights", lelimit=50), "suppress")
    must("owner leaves suppress", a.userrights(user="Alice", remove="suppress"))


def hidden_names(x):
    """A hidden user's name reaches only `suppress`."""
    a, b, c, anon = x.alice, x.bob, x.carol, x.anon
    deny("sysop without hideuser hides a name", b.post(action="block", user="Mallory", hidename=1, token=b.token()))
    # A topic on Mallory's own talk page that mentions Carol: once the name is hidden, the
    # notification must not carry it, by agent or by talk page.
    st, r = x.mallory.rest("POST", "/thread", {"target": {"kind": "actor", "name": "Mallory"}, "subject": "Note 6060",
                                               "text": "See [[User:Carol]].", "token": x.mallory.token()})
    must("Mallory mentions Carol on her own talk page", (st, r))
    note, note_title = r.get("thread"), r.get("title")
    must("Carol is notified", c.api(action="query", meta="notifications", notprop="list", notlimit=50), "Note 6060")
    # A revision of hers, for the probes that read a revision's author and her contributions.
    must("Mallory edits a page", x.mallory.edit("Project:Byline", "signed work"))
    must("owner joins suppress", a.userrights(user="Alice", add="suppress"))
    must("owner hides Mallory", a.post(action="block", user="Mallory", hidename=1, token=a.token()))
    # Routes whose request does not carry the name; a request echo is not a leak.
    for name, probe in [
        ("recentchanges", lambda c: c.api(action="query", list="recentchanges", rcprop="user|title", rclimit=500)),
        ("logevents", lambda c: c.api(action="query", list="logevents", lelimit=500)),
        ("revisions user", lambda c: c.api(action="query", prop="revisions", rvprop="user", rvlimit=1, titles="Project:Byline")),
        ("site log", lambda c: c.raw("/wiki/Special:Log")),
        ("site recentchanges", lambda c: c.raw("/wiki/Special:RecentChanges")),
        ("REST activity", lambda c: c.rest("GET", "/activity?limit=500")),
        ("usergroups", lambda c: c.api(action="query", meta="siteinfo", siprop="usergroups")),
        ("allusers", lambda c: c.api(action="query", list="allusers", aulimit=500)),
        ("notifications", lambda c: c.api(action="query", meta="notifications", notprop="list", notlimit=50)),
        ("site notifications", lambda c: c.raw("/wiki/Special:Notifications")),
        ("a thread on her talk page", lambda c: c.rest("GET", f"/thread/{note}")),
        ("a thread on her talk page, rendered", lambda c: c.rest("GET", f"/thread/{note}?html=1")),
        ("a thread on her talk page, on the site", lambda c: c.raw(f"/wiki/Thread:{note_title}")),
    ]:
        for who in (anon, c):
            absent(f"hidden name via {name} as {who.name}", probe(who), ["Mallory"])
    for name, probe in [
        ("usercontribs", lambda c: c.api(action="query", list="usercontribs", ucuser="Mallory", ucprop="title")),
        ("site contributions", lambda c: c.raw("/wiki/Special:Contributions/Mallory")),
    ]:
        for who in (anon, c):
            absent(f"hidden user's edits via {name} as {who.name}", probe(who), ["Byline"])
    must("suppress still sees the name",
         a.api(action="query", list="usercontribs", ucuser="Mallory", ucprop="title"), "Byline")
    must("owner unblocks, which unhides", a.post(action="unblock", user="Mallory", token=a.token()))
    must("owner leaves suppress", a.userrights(user="Alice", remove="suppress"))
    must("the name is back for everyone",
         anon.api(action="query", list="usercontribs", ucuser="Mallory", ucprop="title"), "Byline")
    must("and may be acted on by name", a.userrights(user="Mallory", add="peek"))
    must("owner removes Mallory from peek", a.userrights(user="Mallory", remove="peek"))


def tokens(x):
    m = x.mallory
    deny("anon edits with the anonymous token",
         x.anon.post(action="edit", title="Project:AnonPage", text="x", token="+\\"))
    deny("userrights with a csrf token",
         m.post(action="userrights", user="Mallory", add="sysop", token=m.token("csrf")))
    r = m.s.get(f"{ARGS.api}/w/api.php", params={"action": "userrights", "user": "Mallory", "add": "sysop",
                                                 "token": m.token("userrights"), "format": "json"}).json()
    deny("userrights over GET", r)
    deny("edit with a stale token", m.post(action="edit", title="Project:X", text="x", token="deadbeef+\\"))


def hidden_text(x):
    """A revision whose text is hidden (09 §6.3; 0023 §5) through every route that reads a
    text or a state by revision: an old revision and the latest one of a page, and an old
    revision of an entity, for a reader without credentials and for a registered one, who
    may also edit."""
    a, b, m = x.alice, x.bob, x.mallory
    old = a.edit("Project:Hiddenold", "Plum88 was written first.")["edit"]["newrevid"]
    new = a.edit("Project:Hiddenold", "A later text.")["edit"]["newrevid"]
    a.edit("Project:Hiddennow", "An earlier text.")
    now = a.edit("Project:Hiddennow", "Fig44 is the latest text.")["edit"]["newrevid"]
    a.edit("Project:Includer", "Before {{Project:Hiddennow}} after.")
    item = a.new_item("Damson66", "damson66desc")
    first = a.api(action="query", prop="revisions", titles=f"Item:{item}", rvprop="ids")["query"]["pages"][0]["revisions"][0]["revid"]
    second = a.post(action="wbeditentity", id=item, token=a.token(), summary="relabel",
                    data=json.dumps({"labels": {"en": {"language": "en", "value": "Relabelled"}},
                                     "descriptions": {"en": {"language": "en", "value": "redescribed"}}}))["entity"]["lastrevid"]
    plain_rev = a.api(action="query", prop="revisions", titles=f"Item:{x.plain}", rvprop="ids")["query"]["pages"][0]["revisions"][0]["revid"]
    pid = a.page_id("Project:Hiddenold")
    def record(rev):
        r = a.api(action="query", prop="revisions", revids=rev, rvprop="ids|record")
        try:
            return r["query"]["pages"][0]["revisions"][0]["record"]
        except (KeyError, IndexError):
            raise RuntimeError(f"no record for r{rev}: {json.dumps(r)[:300]}") from None

    rec1, rec2, prec, nrec = record(first), record(second), record(old), record(now)
    must("the change route answers for a record with nothing hidden",
         x.anon.rest("GET", f"/entity/{x.plain}/changes/{record(plain_rev)['partition']}/{record(plain_rev)['offset']}"), "diff")
    readers = (x.anon, m)
    P, F, D = ["Plum88"], ["Fig44"], ["Damson66", "damson66desc"]
    probes = [
        # An old revision of a page.
        ("revisions by revid", lambda c: c.api(action="query", prop="revisions", revids=old, rvprop="content", rvslots="main"), P),
        ("revisions of the page", lambda c: c.api(action="query", prop="revisions", titles="Project:Hiddenold", rvprop="content|ids", rvlimit=50), P),
        ("parse by oldid", lambda c: c.api(action="parse", oldid=old, prop="text|wikitext"), P),
        ("compare", lambda c: c.api(action="compare", fromrev=old, torev=new), P),
        ("compare to it", lambda c: c.api(action="compare", fromrev=new, torev=old), P),
        ("compare, relative", lambda c: c.api(action="compare", fromrev=new, torelative="prev"), P),
        ("REST page history", lambda c: c.rest("GET", f"/page/{pid}/history"), P),
        ("REST activity", lambda c: c.rest("GET", "/activity?limit=500"), P + F + D),
        ("recentchanges", lambda c: c.api(action="query", list="recentchanges", rclimit=500, rcprop="title|comment|ids|sizes"), P + F + D),
        ("site old revision", lambda c: c.raw(f"/w/index.php?title=Project:Hiddenold&oldid={old}"), P),
        ("site old revision, raw", lambda c: c.raw(f"/w/index.php?title=Project:Hiddenold&oldid={old}&action=raw"), P),
        ("site diff", lambda c: c.raw(f"/w/index.php?title=Project:Hiddenold&diff={new}&oldid={old}"), P),
        ("site diff, by prev", lambda c: c.raw(f"/w/index.php?title=Project:Hiddenold&diff=prev&oldid={new}"), P),
        ("site edit form on it", lambda c: c.raw(f"/w/index.php?title=Project:Hiddenold&action=edit&oldid={old}"), P),
        ("site undo form", lambda c: c.raw(f"/w/index.php?title=Project:Hiddenold&action=edit&undo={new}&undoafter={old}"), P),
        ("site history", lambda c: c.raw("/w/index.php?title=Project:Hiddenold&action=history"), P),
        # The latest revision of a page.
        ("revisions, latest", lambda c: c.api(action="query", prop="revisions", titles="Project:Hiddennow", rvprop="content", rvslots="main"), F),
        ("parse page, latest", lambda c: c.api(action="parse", page="Project:Hiddennow", prop="text|wikitext"), F),
        ("parse a transclusion of it", lambda c: c.api(action="parse", text="{{Project:Hiddennow}}", title="X", contentmodel="wikitext", prop="text"), F),
        ("parse the page that includes it", lambda c: c.api(action="parse", page="Project:Includer", prop="text"), F),
        ("expandtemplates", lambda c: c.api(action="expandtemplates", text="{{Project:Hiddennow}}", prop="wikitext"), F),
        ("search", lambda c: c.api(action="query", list="search", srsearch="Fig44", srnamespace="*"), F),
        ("extracts and info", lambda c: c.api(action="query", prop="info|templates|links", titles="Project:Hiddennow", inprop="displaytitle"), F),
        ("site page", lambda c: c.raw("/wiki/Project:Hiddennow"), F),
        ("site raw", lambda c: c.raw("/w/index.php?title=Project:Hiddennow&action=raw"), F),
        ("site edit form", lambda c: c.raw("/w/index.php?title=Project:Hiddennow&action=edit"), F),
        ("site including page", lambda c: c.raw("/wiki/Project:Includer"), F),
        ("site search", lambda c: c.raw("/w/index.php?search=Fig44&title=Special:Search"), ["Hiddennow", "is the latest text"]),
        ("site diff to it", lambda c: c.raw(f"/w/index.php?title=Project:Hiddennow&diff={now}&oldid=prev"), F),
        # An old revision of an entity.
        ("entity revisions by revid", lambda c: c.api(action="query", prop="revisions", revids=first, rvprop="content", rvslots="main"), D),
        ("entity revisions", lambda c: c.api(action="query", prop="revisions", titles=f"Item:{item}", rvprop="content|ids", rvlimit=50), D),
        ("entity compare", lambda c: c.api(action="compare", fromrev=first, torev=second), D),
        ("entity compare, relative", lambda c: c.api(action="compare", fromrev=second, torelative="prev"), D),
        ("REST entity history", lambda c: c.rest("GET", f"/entity/{item}/history"), D),
        ("REST entity provenance", lambda c: c.rest("GET", f"/entity/{item}/provenance"), D),
        ("REST entity at revision", lambda c: c.rest("GET", f"/entity/{item}?revision={first}"), D),
        ("REST compare", lambda c: c.rest("GET", f"/entity/{item}/compare?source=local&from={first}&to={second}"), D),
        ("REST compare, reversed", lambda c: c.rest("GET", f"/entity/{item}/compare?source=local&from={second}&to={first}"), D),
        ("REST change, the hidden record", lambda c: c.rest("GET", f"/entity/{item}/changes/{rec1['partition']}/{rec1['offset']}"), D),
        ("REST change, the record after it", lambda c: c.rest("GET", f"/entity/{item}/changes/{rec2['partition']}/{rec2['offset']}"), D),
        ("Special:EntityData at revision", lambda c: c.raw(f"/wiki/Special:EntityData/{item}.json?revision={first}"), D),
        ("Special:EntityData, turtle", lambda c: c.raw(f"/wiki/Special:EntityData/{item}.ttl?revision={first}"), D),
        ("entity at revision, turtle", lambda c: c.raw(f"/entity/{item}?revision={first}", headers={"Accept": "text/turtle"}), D),
        ("entity at revision, json", lambda c: c.raw(f"/entity/{item}?revision={first}", headers={"Accept": "application/json"}), D),
        ("wbgetentities", lambda c: c.api(action="wbgetentities", ids=item), D),
        ("site item at revision", lambda c: c.raw(f"/w/index.php?title=Item:{item}&oldid={first}"), D),
        ("site item diff", lambda c: c.raw(f"/w/index.php?title=Item:{item}&diff={second}&oldid={first}"), D),
        ("site item diff, by prev", lambda c: c.raw(f"/w/index.php?title=Item:{item}&diff=prev&oldid={second}"), D),
        ("site item history", lambda c: c.raw(f"/w/index.php?title=Item:{item}&action=history"), D),
        ("site item undo form", lambda c: c.raw(f"/w/index.php?title=Item:{item}&action=edit&undo={second}"), D),
        ("site recentchanges", lambda c: c.raw("/wiki/Special:RecentChanges?limit=500"), P + F + D),
        # Exports, and the records themselves.
        ("export xml, old page revision", lambda c: c.export("xml", ["Project:Hiddenold"]), P),
        ("export xml, latest page revision", lambda c: c.export("xml", ["Project:Hiddennow"]), F),
        ("export xml, latest only", lambda c: c.export("xml", ["Project:Hiddennow"], history=False), F),
        ("export xml, entity", lambda c: c.export("xml", [f"Item:{item}"]), D),
        # The `records` format keeps each record as bytes, so a needle finds nothing in it
        # either way; what it withholds is decided as the record route's is, proven below.
        ("export records, old page revision", lambda c: c.export("records", ["Project:Hiddenold"]), P),
        ("export records, latest page revision", lambda c: c.export("records", ["Project:Hiddennow"]), F),
        ("export records, entity", lambda c: c.export("records", [f"Item:{item}"]), D),
        ("record, old page revision", lambda c: c.rest("GET", f"/record/{prec['partition']}/{prec['offset']}"), P),
        ("record, entity", lambda c: c.rest("GET", f"/record/{rec1['partition']}/{rec1['offset']}"), D),
        ("record, old page revision, cbor", lambda c: c.s.get(f"{ARGS.api}/w/rest.php/triplespace/v0/record/{prec['partition']}/{prec['offset']}",
                                                               headers={"Accept": "application/cbor"}).content.decode("latin-1"), P),
        ("record, latest page revision", lambda c: c.rest("GET", f"/record/{nrec['partition']}/{nrec['offset']}"), F),
        ("record, entity, cbor", lambda c: c.s.get(f"{ARGS.api}/w/rest.php/triplespace/v0/record/{rec1['partition']}/{rec1['offset']}",
                                                    headers={"Accept": "application/cbor"}).content.decode("latin-1"), D),
    ]
    # While nothing is hidden, which routes carry the text at all: a probe of a route that
    # never did proves nothing, so the ones the section is for must.
    live = {name for name, probe, needles in probes if any(contains(probe(m), n) for n in needles)}
    for name in ("parse by oldid", "compare", "site old revision", "site diff", "parse a transclusion of it",
                 "search", "site page", "site search", "entity revisions by revid", "entity compare",
                 "REST compare", "REST change, the hidden record", "REST change, the record after it",
                 "site item at revision", "site item diff", "site edit form",
                 "export xml, old page revision", "export xml, latest page revision", "export xml, entity",
                 "record, old page revision", "record, entity"):
        if name in live:
            ok(f"{name} carries the text while it is visible")
        else:
            finding(f"WRONG: {name} carries no text while it is visible", "the probe reads nothing")
    for name in live:
        proven(f"hidden text via {name} as *")
    if os.environ.get("AUDIT_DETAIL"):
        for name, probe, needles in probes:
            if name not in live:
                print(f"@@ {name} | {needles} | {text_of(probe(m))[:260]!r}")
    print(f"-- {len(live)} of {len(probes)} routes carry the text while visible; never: "
          + ", ".join(sorted(n for n, _, _ in probes if n not in live)))
    for rev in (old, now, first):
        must(f"sysop hides the text of r{rev}",
             b.post(action="revisiondelete", type="revision", ids=str(rev), hide="content", token=b.token()), "Success")
    for who in readers:
        for name, probe, needles in probes:
            try:
                r = probe(who)
            except Exception as e:  # noqa: BLE001 — any failure is a finding, not a crash
                r = {"exception": str(e)}
            absent(f"hidden text via {name} as {who.name}", r, needles)
    # Writes that would carry the hidden text into a new revision, or tell it from another.
    deny("appending to a page whose text is hidden",
         m.post(action="edit", title="Project:Hiddennow", appendtext=" more", token=m.token()))
    absent("saving the hidden text again is not told apart",
           m.post(action="edit", title="Project:Hiddennow", text="Fig44 is the latest text.", token=m.token()), ["nochange"])
    r = m.post(action="edit", title="Project:Hiddenold", undo=str(new), undoafter=str(old), token=m.token())
    absent("an undo back to the hidden text", [r, m.api(action="query", prop="revisions", titles="Project:Hiddenold", rvprop="content", rvslots="main")], P)
    r = m.post(action="wbeditentity", id=item, token=m.token(), data="{}", baserevid=first)
    absent("an entity edit based on the hidden revision", r, D)


def messages(x):
    """The wiki's own interface messages (0095 §8; 09 §4.7; the audit's R2): an override is
    an Interface page anyone may read, so one under a `read` restriction, its own or its
    namespace's, overrides nothing, for its group either, and an outsider of a private
    tenant is given the messages the build ships and none of the wiki's."""
    a, b, c, m, anon = x.alice, x.bob, x.carol, x.mallory, x.anon
    stamp = int(time.time()) % 100000
    title, key, text = "Interface:Ts-new", "ts-new", f"Overridden-{stamp}"
    must("owner overrides an interface message", a.edit(title, text))
    probes = [
        ("allmessages", lambda w: w.api(action="query", meta="allmessages", ammessages=key)),
        ("allmessages, the customised ones", lambda w: w.api(action="query", meta="allmessages", amcustomised="modified",
                                                              amprefix="ts-n")),
        ("allmessages with its default", lambda w: w.api(action="query", meta="allmessages", ammessages=key,
                                                         amprop="default", amlang="en")),
        ("siteinfo", lambda w: w.api(action="query", meta="siteinfo", siprop="general|namespaces|interfacemessages|triplespace")),
        ("Special:AllMessages", lambda w: w.raw("/wiki/Special:AllMessages?prefix=ts-new")),
    ]
    unders = ("its page's restriction", "its namespace's restriction", "a private tenant")
    live = shown("the override", probes, anon, [text], [f"the override under {u} via {{}} as anon" for u in unders])
    must("an override anyone may read is given to a reader without credentials",
         {} if any(n == "allmessages" for n, _ in live) else {"error": "allmessages does not carry it"})

    def unseen(under, readers):
        for who in readers:
            for name, probe in probes:
                absent(f"the override under {under} via {name} as {who.name}", probe(who), [text])

    ns = a.api(action="query", prop="info", titles=title)["query"]["pages"][0]["ns"]
    try:
        must("owner restricts the Interface page to board", a.protect(title, "read=board"))
        unseen("its page's restriction", (anon, m, b, c))
        must("a member still reads the page itself",
             c.api(action="query", prop="revisions", rvprop="content", rvlimit=1, titles=title), text)
        must("owner lifts it", a.protect(title, "read=all"))
        must("the override is back", anon.api(action="query", meta="allmessages", ammessages=key), text)
        if ARGS.cli:
            must("the instance restricts the Interface namespace to board", acl_cli(f"namespace:{ns}", BOARD))
            try:
                unseen("its namespace's restriction", (anon, m, b, c))
            finally:
                must("the instance lifts the namespace's restriction", acl_cli(f"namespace:{ns}"))
            must("the override is back again", anon.api(action="query", meta="allmessages", ammessages=key), text)
        no_graph_restriction(a, "pages", "`meta=allmessages` under a restricted `pages` graph")
        with private_tenant(a):
            unseen("a private tenant", (anon,))
            must("a reader without credentials is still given the message the build ships",
                 anon.api(action="query", meta="allmessages", ammessages=key), '"name": "ts-new"')
            must("a user of the private tenant is given the override",
                 m.api(action="query", meta="allmessages", ammessages=key), text)
    finally:
        # The override is the label of a button on every later page of the site.
        must("owner deletes the override", a.post(action="delete", title=title, reason="acl_check", token=a.token()))


def protectedsets(x):
    """`list=protectedsets` and a set's own route (09 §4.6; the audit's R15): a set nothing
    restricts is everyone's to list, a confidential one its group's, and an outsider of a
    private tenant lists none, each answering as a set that does not exist."""
    a, c, m, anon = x.alice, x.carol, x.mallory, x.anon
    stamp = int(time.time()) % 100000
    names = {"open": f"Open shelf {stamp}", "sealed": f"Sealed shelf {stamp}"}
    ids = {}
    for kind, restrictions in (("open", {"edit": {"group": "sysop"}}), ("sealed", BOARD)):
        st, made = a.rest("POST", "/acl/set", {"name": names[kind], "restrictions": restrictions,
                                              "members": [{"kind": "page", "id": a.page_id("Project:Open")}] if kind == "open" else [],
                                              "token": a.token()})
        must(f"owner makes the {kind} set", (st, made))
        ids[kind] = made.get("id") if isinstance(made, dict) else None

    def listing(w):
        return w.api(action="query", list="protectedsets", pslimit=500)

    def missing(what, who, set_id):
        """The set's own route answers `who` as it does for a set that never was."""
        gone, hid = who.rest("GET", "/acl/set/999999999"), who.rest("GET", f"/acl/set/{set_id}")
        if gone == hid or (gone[0] == hid[0] and isinstance(hid[1], dict) and gone[1].get("code") == hid[1].get("code")):
            ok(f"{what} answers {who.name} as a set that does not exist")
        else:
            finding(f"ORACLE: {what} differs from a set that does not exist as {who.name}", f"{gone} vs {hid}")

    try:
        must("a set nothing restricts is listed for a reader without credentials", listing(anon), names["open"])
        must("and read by its route", anon.rest("GET", f"/acl/set/{ids['open']}"), names["open"])
        must("a confidential set is listed for its group", listing(c), names["sealed"])
        for who in x.outsiders:
            absent(f"a confidential set is not listed as {who.name}", listing(who), [names["sealed"], str(ids["sealed"])])
            absent(f"nor read by its route as {who.name}", who.rest("GET", f"/acl/set/{ids['sealed']}"), [names["sealed"], "board"])
            missing("a confidential set", who, ids["sealed"])
        with private_tenant(a):
            absent("a private tenant lists no set to a reader without credentials", listing(anon),
                   list(names.values()) + [str(i) for i in ids.values()])
            for kind in ids:
                absent(f"nor reads the {kind} one by its route", anon.rest("GET", f"/acl/set/{ids[kind]}"), [names[kind]])
                missing(f"the {kind} set of a private tenant", anon, ids[kind])
            must("a user of the private tenant lists the set nothing restricts", listing(m), names["open"])
    finally:
        for kind in ids:
            must(f"owner retires the {kind} set", a.rest("DELETE", f"/acl/set/{ids[kind]}", {"token": a.token()}))


def tlog(x):
    """`/.well-known/tlog/` (17 §1.1; 0022 §1): checkpoints, segment manifests, consistency
    proofs and the key chain are served for a partition published to the caller, and a
    tenant the caller may not read has none: every path answers as for a log that does
    not exist."""
    a, m, anon = x.alice, x.mallory, x.anon
    base = "/.well-known/tlog"

    def get(who, path):
        r = reader(who).get(f"{ARGS.api}{base}/{path}")
        return r.status_code, r.content.decode("latin-1")

    paths = ["local/consistency?from=1&to=2", "keys", "local/segment/0", "local/checkpoint/1"]
    if ARGS.cli and ARGS.key_file:
        must("the instance signs a checkpoint",
             cli_result(cli("checkpoint", "--key-file", ARGS.key_file, "--tenant", ARGS.tenant)))
        st, note = get(anon, "local/checkpoint")
        must("a reader without credentials reads the local log's checkpoint",
             (st, note) if st >= 400 else ({} if "/log/local" in note else {"error": note[:200]}))
        paths.append("local/checkpoint")
    else:
        print("-- tlog: no checkpoint signed (no --cli or no --key-file)")
    must("a reader without credentials reads a consistency proof", (get(anon, paths[0])[0], {}))
    must("and the key chain", (get(anon, "keys")[0], {}))
    nothing = get(anon, "no-such-log/checkpoint")
    must("a log that does not exist is not found", (200, {}) if nothing[0] == 404 else nothing)
    no_graph_restriction(a, "local", "the tlog of a partition whose graph is restricted")
    with private_tenant(a):
        for path in paths:
            got = get(anon, path)
            if got == nothing:
                ok(f"a private tenant's {base}/{path} answers as a log that does not exist")
            else:
                finding(f"ORACLE: a private tenant's {base}/{path} differs from a log that does not exist",
                        f"{got[0]} {got[1][:200]!r} vs {nothing}")
        must("a user of the private tenant reads a consistency proof", (get(m, paths[0])[0], {}))
        must("and the key chain", (get(m, "keys")[0], {}))


def lag(x):
    """A record with no activity row (03 §4.6; 09 §5.3; 17 §1.1; the audit's R19): every
    record of a load is one for good, and a record whose projection has not run is one
    for a while. Each follows its target all the same, on the record route and in an
    export bundle: an outsider is given the leaf alone and the group the record."""
    if not (ARGS.cli and sql("SELECT 1")):
        print("-- lag: skipped (no --cli, no --db or no psql)")
        return
    a, c, anon = x.alice, x.carol, x.anon
    stamp = int(time.time()) % 100000
    source = f"lag{stamp}"
    cli("source", "add", "--tenant", ARGS.tenant, "--name", source, "--label", "A loaded source", "--type", "Q=item",
        "--iri", "https://lag.example/entity/{upstream_id}", "--reason", "acl_check", check=True)
    labels = {f"Q{stamp}1": f"Loaded damson {stamp}", f"Q{stamp}2": f"Loaded bullace {stamp}"}
    with tempfile.TemporaryDirectory() as work:
        dump = os.path.join(work, "load.json")
        with open(dump, "w", encoding="utf-8") as f:
            f.write("[\n" + ",\n".join(json.dumps({
                "type": "item", "id": upstream, "labels": {"en": {"language": "en", "value": label}},
                "descriptions": {}, "aliases": {}, "claims": {}, "sitelinks": {}}) for upstream, label in labels.items()) + "\n]\n")
        # A source's load runs as one of its tenant's accounts (01 §1.4): the owner here.
        owner_key = sql(f"""SELECT actor_key FROM view.membership
                            WHERE tenant = '{ARGS.tenant}' AND "group" = 'owner' ORDER BY actor_key LIMIT 1""")[0][0]
        cli("sync", "--tenant", ARGS.tenant, "--source", source, "--subsidiary", owner_key, "--dump", dump,
            "--version", f"v{stamp}", "--no-gap-check", check=True)
    cli("worker", "run", "--until-idle", "--idle-ms", "50", check=True)
    rows = sql(f"""SELECT s.entity_id, p.partition, s."offset" FROM view.entity_source s
                   JOIN view.partition p ON p.tenant = s.tenant AND p.name = s.graph
                   WHERE s.tenant = '{ARGS.tenant}' AND s.graph = 'source/{source}'
                     AND NOT EXISTS (SELECT 1 FROM view.activity r
                                     WHERE r.partition = p.partition AND r."offset" = s."offset")
                   ORDER BY s.entity_id""")
    if not must("a load's records have no activity row", {} if len(rows) == 2 else {"error": rows}):
        return
    # A partition is stored as a signed number and named in a route as an unsigned one.
    (shut, part, shut_at), (kept, _, kept_at) = [(r[0], int(r[1]) % (1 << 64), r[2]) for r in rows]
    shut_label, kept_label = labels[shut.split(":")[1]], labels[kept.split(":")[1]]

    def record(who, offset, partition=part, cbor=False):
        path = f"{ARGS.api}/w/rest.php/triplespace/v0/record/{partition}/{offset}"
        r = reader(who).get(path, headers={"Accept": "application/cbor"} if cbor else {})
        return r.status_code, r.content.decode("latin-1")

    def exported():
        """An export bundle of the tenant, every file of it as one text."""
        with tempfile.TemporaryDirectory() as work:
            out = os.path.join(work, "bundle")
            cli("export", "--scope", "export", "--tenant", ARGS.tenant, "--out", out, check=True)
            text = []
            for folder, _, files in os.walk(out):
                for name in files:
                    with open(os.path.join(folder, name), "rb") as f:
                        text.append(f.read().decode("latin-1"))
            return "\n".join(text)

    def leaf_alone(what, who, got):
        st, body = got
        try:
            row = json.loads(body)
            alone = st == 200 and row.get("leaf") and row.get("record") is None and row.get("header") is None
        except ValueError:
            alone = False
        must(f"{what}: {who.name} is given the leaf alone", {} if alone else {"error": f"{st} {body[:300]}"})

    if must("a loaded record is published whole while its entity is public",
            {} if shut_label in record(anon, shut_at)[1] and shut_label in record(anon, shut_at, cbor=True)[1]
            else {"error": record(anon, shut_at)[1][:300]}):
        for form in ("", ", cbor"):
            for who in x.outsiders:
                proven(f"a loaded record of a restricted entity{form} as {who.name}")
    if must("and an export bundle holds it", {} if shut_label in exported() else {"error": "not held"}):
        proven("an export bundle holds nothing of a restricted entity's loaded record")
    must("owner restricts the loaded entity to board",
         a.rest("PUT", f"/acl/entity/{shut}", {"restrictions": BOARD, "token": a.token()}))
    try:
        needles = [shut_label, shut]
        for who in x.outsiders:
            absent(f"a loaded record of a restricted entity as {who.name}", record(who, shut_at), needles)
            absent(f"a loaded record of a restricted entity, cbor as {who.name}", record(who, shut_at, cbor=True), needles)
            leaf_alone("a loaded record of a restricted entity", who, record(who, shut_at))
        must("a member reads the loaded record", {} if shut_label in record(c, shut_at)[1] else {"error": "withheld"})
        must("the record beside it is published whole", {} if kept_label in record(anon, kept_at)[1] else {"error": "withheld"})
        bundle = exported()
        absent("an export bundle holds nothing of a restricted entity's loaded record", bundle, [shut_label])
        absent("nor of anything else confidential", bundle, CONTENT)
        # The bundle is a file the command writes, the same for every reader: that it holds
        # the record beside this one is what shows the probe above can fail.
        if must("and holds the load's other record", {} if kept_label in bundle else {"error": "not held"}):
            proven("an export bundle holds nothing of a restricted entity's loaded record")
    finally:
        must("owner lifts the loaded entity's restriction", a.rest("DELETE", f"/acl/entity/{shut}", {"token": a.token()}))
    must("the loaded record is published whole again",
         {} if shut_label in record(anon, shut_at)[1] else {"error": "withheld"})

    # A record whose projection has not run: the row of a confidential page's revision is
    # taken away, which is what such a record looks like until the projection reaches it.
    title, text = f"Project:Laggard{stamp}", f"Laggard greengage {stamp}"
    rev = a.edit(title, f"{text} text.")["edit"]["newrevid"]
    must("owner restricts a page to board", a.protect(title, "read=board"))
    at = a.api(action="query", prop="revisions", revids=rev, rvprop="ids|record")["query"]["pages"][0]["revisions"][0]["record"]
    pages, offset = int(at["partition"]), at["offset"]
    signed = pages - (1 << 64) if pages >= (1 << 63) else pages
    gone = sql(f"""DELETE FROM view.activity WHERE tenant = '{ARGS.tenant}' AND partition = {signed}
                   AND "offset" = {offset} RETURNING kind""")
    if not must("the record's activity row is taken away", {} if gone and gone[0] == ["edit"] else {"error": gone}):
        return
    if must("a member reads the record that has no row", {} if text in record(c, offset, pages)[1] else {"error": "withheld"}):
        for who in x.outsiders:
            proven(f"a confidential page's record that has no row yet as {who.name}")
    for who in x.outsiders:
        absent(f"a confidential page's record that has no row yet as {who.name}", record(who, offset, pages),
               [text, f"Laggard{stamp}"])
        leaf_alone("a confidential page's record that has no row yet", who, record(who, offset, pages))
    absent("an export bundle holds nothing of it", exported(), [text])


def inbox(x):
    """Notifications already delivered (16 §5.2; the audit's R17): when the page they are
    about goes into a restricted set with its talk page, or its namespace and its talk
    namespace are restricted, an outsider's inbox shows none of them, by its list, its
    counts, its continuation or the site, and a member's keeps them. (Whether they are
    the outsider's again once the restriction is lifted is not asked: 16 §5.2 lets a
    restriction delete the rows or leave them out.)"""
    a, c, m = x.alice, x.carol, x.mallory
    stamp = int(time.time()) % 100000

    def drain():
        if ARGS.cli:
            cli("worker", "run", "--until-idle", "--idle-ms", "50", check=True)

    def notes(who, **kw):
        return who.api(action="query", meta="notifications", notprop="list|count", **kw)

    def unread(who):
        return notes(who, notfilter="!read", notlimit=50)["query"]["notifications"]

    title = f"Project:Inbox{stamp}"
    must("owner writes a page", a.edit(title, "An open page."))
    pid = a.page_id(title)
    for who in (m, a):
        who.post(action="echomarkread", all=1, token=who.token())
        must(f"{who.name} watches it, with notifications",
             who.post(action="watch", titles=title, tsnotify="1", token=who.token("watch")))
    must("a sysop changes it", c.post(action="edit", title=title, text=f"Inbox medlar {stamp} text.",
                                      summary=f"Inbox medlar {stamp} summary", token=c.token()))
    st, thread = c.rest("POST", "/thread", {"target": {"kind": "page", "id": pid}, "subject": f"Inbox quince {stamp}",
                                            "text": f"Inbox quince {stamp} for [[User:Mallory]].", "token": c.token()})
    must("and mentions Mallory in a thread on its talk page", (st, thread))
    talk = a.api(action="query", prop="info", titles=f"Project talk:Inbox{stamp}")["query"]["pages"][0]
    drain()
    needles = [f"Inbox{stamp}", f"Inbox medlar {stamp}", f"Inbox quince {stamp}"]
    probes = [
        ("the list", lambda w: notes(w, notlimit=50)),
        ("the unread list", lambda w: notes(w, notfilter="!read", notlimit=50)),
        ("the first of the list", lambda w: notes(w, notlimit=1)),
        ("Special:Notifications", lambda w: w.raw("/wiki/Special:Notifications")),
    ]
    shown("the notifications", probes, m, needles,
          [f"an inbox under {u} via {{}} as Mallory" for u in ("a set's restriction", "a namespace's restriction")])
    before = unread(m)
    if not must("Mallory is notified of the change and of the mention",
                {} if int(before.get("rawcount", 0)) >= 2 and f"Inbox quince {stamp}" in json.dumps(before) else
                {"error": json.dumps(before)[:300]}):
        return
    must("and so is the owner, who watches it", notes(a, notlimit=50), f"Inbox{stamp}")

    def unseen(under):
        for name, probe in probes:
            absent(f"an inbox under {under} via {name} as Mallory", probe(m), needles)
        now = unread(m)
        must(f"under {under} the unread count is of nothing she may not read",
             {} if int(now.get("rawcount", 0)) == 0 and not now.get("list") else {"error": json.dumps(now)[:300]})
        first = notes(m, notfilter="!read", notlimit=1)
        must(f"under {under} the list says there is no more",
             {} if "continue" not in first and "continue" not in first["query"]["notifications"] else
             {"error": json.dumps(first)[:300]})
        must(f"under {under} a member's inbox keeps them", notes(a, notlimit=50), f"Inbox{stamp}")

    def again(n):
        """A notification of the page for the next restriction to hide, whatever the last
        one did to the rows."""
        must("the sysop changes it again", c.post(action="edit", title=title, text=f"Inbox medlar {stamp} text, {n}.",
                                                 summary=f"Inbox medlar {stamp} summary", token=c.token()))
        drain()
        now = unread(m)
        must("and Mallory is notified of that", {} if f"Inbox{stamp}" in json.dumps(now) else {"error": json.dumps(now)[:300]})

    st, made = a.rest("POST", "/acl/set", {"name": f"Inbox set {stamp}", "restrictions": BOARD,
                                          "members": [{"kind": "page", "id": pid}, {"kind": "page", "id": talk["pageid"]}],
                                          "token": a.token()})
    must("owner puts the page and its talk page in a set restricted to board", (st, made))
    try:
        drain()
        unseen("a set's restriction")
    finally:
        must("owner retires the set", a.rest("DELETE", f"/acl/set/{made.get('id')}", {"token": a.token()}))
    if ARGS.cli:
        again(2)
        spaces = (talk["ns"] - 1, talk["ns"])
        try:
            for ns in spaces:
                must(f"the instance restricts namespace {ns} to board", acl_cli(f"namespace:{ns}", BOARD))
            drain()
            unseen("a namespace's restriction")
        finally:
            for ns in spaces:
                must(f"the instance lifts namespace {ns}'s restriction", acl_cli(f"namespace:{ns}"))
    for who in (m, a):
        who.post(action="watch", titles=title, unwatch="1", token=who.token("watch"))
        who.post(action="echomarkread", all=1, token=who.token())


def merges(x):
    """`wbmergeitems` and `wbcreateredirect` (18 §2.5; 04 §4.10): each writes to an entity the
    caller names and says something of another, so neither may tell a confidential one from
    one that does not exist, in either place, nor write to one the caller may not edit; and
    each asks for its own permission beside `edit`."""
    a, b, c, m, anon = x.alice, x.bob, x.carol, x.mallory, x.anon
    stamp = int(time.time()) % 100000
    word = f"Merged gooseberry {stamp}"
    hidden, one, two, guarded = (a.new_item(f"{word} {n}") for n in ("hidden", "one", "two", "guarded"))

    def empty():
        return a.post(action="wbeditentity", new="item", data="{}", token=a.token())["entity"]["id"]

    def prop(label):
        return a.post(action="wbeditentity", new="property", token=a.token(), data=json.dumps({
            "datatype": "string", "labels": {"en": {"language": "en", "value": f"{label} {stamp}"}}}))["entity"]["id"]

    bare, bare_hidden, first, second = empty(), empty(), prop("gooseberry"), prop("whinberry")

    def merge(who, source, to):
        return who.post(action="wbmergeitems", fromid=source, toid=to, ignoreconflicts="description|sitelink|statement",
                        token=who.token())

    def redirect(who, source, to):
        return who.post(action="wbcreateredirect", **{"from": source}, to=to, token=who.token())

    def refused(title, r, permission):
        if deny(title, r):
            if permission in json.dumps(r):
                ok(f"{title}: the refusal names {permission}")
            else:
                finding(f"WRONG: {title}: refused for another reason than {permission}", json.dumps(r)[:300])

    def unmoved(what, entities):
        """Each entity is still itself and says what it said, to the owner."""
        for entity, label in entities:
            r = a.api(action="wbgetentities", ids=entity, props="labels|info")
            e = next(iter(r.get("entities", {}).values()), {})
            must(f"{what}: {entity} is as it was",
                 {} if e.get("id") == entity and "redirects" not in e and (not label or contains(e, label)) else {"error": r})

    for entity in (hidden, bare_hidden):
        must("owner restricts an item to board",
             a.rest("PUT", f"/acl/entity/{entity}", {"restrictions": BOARD, "token": a.token()}))
    for who in (b, m):
        shapes = [
            ("merges a confidential item into an open one", lambda e, w=who: merge(w, e, one), hidden),
            ("merges an open item into a confidential one", lambda e, w=who: merge(w, one, e), hidden),
            # What the form of Special:MergeItems sends, which is refused by the two IDs' namespaces.
            ("asks to merge a confidential item across namespaces", lambda e, w=who: w.post(
                action="wbmergeitems", fromid=e, toid="WDQ42", **{"ts-nolink": "1"}, token=w.token()), hidden),
            ("redirects a confidential item", lambda e, w=who: redirect(w, e, one), hidden),
            ("redirects a confidential item that says nothing", lambda e, w=who: redirect(w, e, one), bare_hidden),
            ("redirects an item to a confidential one", lambda e, w=who: redirect(w, bare, e), hidden),
        ]
        for what, attempt, entity in shapes:
            got, none = attempt(entity), attempt("Q999999999")
            deny(f"{who.name} {what}", got)
            # An answer that differs in the ID alone holds nothing the item says either.
            if json.dumps(got).replace(entity, "ID") == json.dumps(none).replace("Q999999999", "ID"):
                ok(f"{who.name} {what}: refused as one that does not exist")
            else:
                finding(f"ORACLE: {who.name} {what}", f"{json.dumps(got)[:250]} vs {json.dumps(none)[:250]}")
    unmoved("after the outsiders", [(hidden, word), (bare_hidden, None), (bare, None), (one, word)])

    must("owner restricts editing an item to board",
         a.rest("PUT", f"/acl/entity/{guarded}", {"restrictions": {"edit": {"group": "board"}}, "token": a.token()}))
    deny("a user merges an item they may not edit", merge(m, guarded, one))
    deny("a user merges into an item they may not edit", merge(m, one, guarded))
    deny("a user redirects an item they may not edit", redirect(m, guarded, one))
    unmoved("after the merges of a protected item", [(guarded, word), (one, word)])

    deny("a reader without credentials merges", merge(anon, one, two))
    deny("a reader without credentials makes a redirect", redirect(anon, bare, two))
    _, got = a.rest("GET", "/group/user")
    held = got["group"]["permissions"]
    must("owner takes both permissions from users", a.rest("PUT", "/group/user", {
        "permissions": [p for p in held if p not in ("item-merge", "item-redirect")], "token": a.token()}))
    try:
        refused("a user without item-merge merges two items", merge(m, one, two), "item-merge")
        refused("a user without item-redirect makes a redirect", redirect(m, bare, two), "item-redirect")
        unmoved("after the users without the permissions", [(one, word), (two, word), (bare, None)])
    finally:
        r = a.s.delete(f"{ARGS.api}/w/rest.php/triplespace/v0/group/user", json={"token": a.token()})
        must("owner gives them back", (r.status_code, r.json()), "registry")
    refused("a user without ts-linkproperty redirects a property", redirect(m, first, second), "ts-linkproperty")
    unmoved("after the user without ts-linkproperty", [(first, None)])

    must("a user holding item-merge merges two items", merge(m, one, two), two)
    must("a user holding item-redirect makes a redirect", redirect(m, bare, two), two)
    must("a sysop redirects a property", redirect(b, first, second), second)
    merged_page = c.page_id(f"Item:{bare_hidden}")
    must("a member merges a confidential item into another", merge(c, bare_hidden, hidden), hidden)
    for who in x.outsiders:
        r = who.api(action="wbgetentities", ids=bare_hidden)
        absent(f"{who.name} reads where a confidential redirect leads", r, [word, hidden])
        for name, probe in (
                ("wbsearchentities", lambda q, w=who: w.api(action="wbsearchentities", search=q, language="en")),
                ("suggest", lambda q, w=who: w.rest("GET", f"/suggest?q={q}")),
                ("resolve", lambda q, w=who: w.rest("GET", f"/resolve?q={q}"))):
            absent(f"{who.name} looks a confidential redirect up with {name}", probe(bare_hidden), [word, hidden])
    # Its page is there still, under the page ID it had (0004 §1).
    def by_id(who, **more):
        return who.api(action="query", prop="info", pageids=merged_page, **more)

    must("a member finds the confidential redirect by its page ID", by_id(c), bare_hidden)
    for who in x.outsiders:
        for more in ({}, {"redirects": "1"}):
            absent(f"{who.name} asks for a confidential redirect by its page ID", by_id(who, **more),
                   [word, hidden, bare_hidden, "lastrevid"])


def statements(x):
    """`read` ACLs on a statement and on a property (09 §4.2): the statement is left out of
    the resolved view, RDF, search and diffs for readers outside the group. The route
    refuses both kinds, the command writes both, and no emitter reads either yet, so
    each probe here is owed until one does."""
    a, c, anon = x.alice, x.carol, x.anon
    stamp = int(time.time()) % 100000
    for kind in ("statement", "property"):
        deny(f"the route writes no ACL on a {kind} yet",
             a.rest("PUT", f"/acl/{kind}/P1", {"restrictions": BOARD, "token": a.token()}))
    if not ARGS.cli:
        print("-- statements: the probes are skipped (no --cli)")
        return
    made = a.post(action="wbeditentity", new="property", token=a.token(), data=json.dumps({
        "labels": {"en": {"language": "en", "value": f"battery remark {stamp}"}}, "datatype": "string"}))
    if not must("owner makes a property", made, "entity"):
        return
    prop, item, value = made["entity"]["id"], a.new_item(f"Stated item {stamp}"), f"Stated greengage {stamp}"
    claim = a.post(action="wbcreateclaim", entity=item, property=prop, snaktype="value", value=json.dumps(value),
                   token=a.token())
    if not must("and states it of an item", claim, "claim"):
        return
    guid = claim["claim"]["id"]
    probes = [
        ("wbgetentities", lambda w: w.api(action="wbgetentities", ids=item)),
        ("the entity as JSON", lambda w: w.raw(f"/entity/{item}", headers={"Accept": "application/json"})),
        ("the entity as Turtle", lambda w: w.raw(f"/entity/{item}", headers={"Accept": "text/turtle"})),
        ("Special:EntityData", lambda w: w.raw(f"/wiki/Special:EntityData/{item}.json")),
        ("the item's page", lambda w: w.raw(f"/wiki/Item:{item}")),
        ("its revisions' content", lambda w: w.api(action="query", prop="revisions", titles=f"Item:{item}", rvprop="content",
                                                   rvslots="main", rvlimit=1)),
    ]
    probes = [(n, p) for n, p in probes if must(f"an open statement is shown by {n}", {} if contains(p(anon), value)
                                                else {"error": "not shown"})]
    for target in (f"statement:{guid}", f"property:{prop}"):
        kind = target.split(":")[0]
        must(f"the instance restricts the {kind} to board", acl_cli(target, BOARD))
        try:
            cli("worker", "run", "--until-idle", "--idle-ms", "50", check=True)
            for who in (anon, x.mallory):
                for name, probe in probes:
                    owed("09 §4.2", f"a statement under its {kind}'s restriction via {name} as {who.name}", probe(who), [value])
            must(f"a member reads the statement under its {kind}'s restriction", c.api(action="wbgetentities", ids=item), value)
        finally:
            must(f"the instance lifts the {kind}'s restriction", acl_cli(target))


def cache(x):
    """What an anonymous reader was served a moment ago must not outlive a restriction (09
    §5.3; 0057 §8). Under `tools/acl_check.sh` with `WEB=1` every site route here is answered
    by a web replica from its response cache, which holds what the API said to a caller
    without credentials and asks again before each use: each read is repeated until every
    replica (`--replicas`) has answered, first to fill the caches while the target is
    public, then after each change that should empty them. Against the embedded site the
    same reads check the API's own validators."""
    a, at = x.alice, x.alice.token()
    a.edit("Project:Kumquatpage", "Kumquat7 lives here, linking [[Project:Open]].")
    gem = a.new_item("Cached Gem", "kumquat7desc")
    first = a.edit("Project:Oldrev", "Plum88 was written first.")["edit"]["newrevid"]
    second = a.edit("Project:Oldrev", "A later text.")["edit"]["newrevid"]
    a.edit("Project:Goner", "Quince55 will be deleted.")
    rounds = 2 * ARGS.replicas
    page_routes = [
        ("site page", "/wiki/Project:Kumquatpage", ["Kumquat7"]),
        ("site raw", "/w/index.php?title=Project:Kumquatpage&action=raw", ["Kumquat7"]),
        ("site history", "/w/index.php?title=Project:Kumquatpage&action=history", ["Alice"]),
        ("site allpages", "/wiki/Special:AllPages?namespace=4", ["Kumquatpage"]),
        ("site recentchanges", "/wiki/Special:RecentChanges?limit=500", ["Kumquatpage"]),
        ("site search", "/w/index.php?search=Kumquat7&title=Special:Search", ["Kumquatpage"]),
        ("site whatlinkshere", "/wiki/Special:WhatLinksHere/Project:Open", ["Kumquatpage"]),
    ]
    item_routes = [
        ("site item", f"/wiki/Item:{gem}", ["Cached Gem", "kumquat7desc"]),
        ("Special:EntityData", f"/wiki/Special:EntityData/{gem}.json", ["Cached Gem"]),
        ("site item search", "/w/index.php?search=Cached+Gem&title=Special:Search", ["kumquat7desc"]),
    ]
    old = [
        ("site old revision", f"/w/index.php?title=Project:Oldrev&oldid={first}", ["Plum88"]),
        ("site old revision, raw", f"/w/index.php?title=Project:Oldrev&oldid={first}&action=raw", ["Plum88"]),
        ("site diff", f"/w/index.php?title=Project:Oldrev&diff={second}&oldid={first}", ["Plum88"]),
    ]
    gone = [("site page to delete", "/wiki/Project:Goner", ["Quince55"])]
    readers = (x.anon, C())

    def shown(when, routes, who=readers):
        for c in who:
            for name, path, needles in routes:
                for i in range(rounds):
                    must(f"{name} {when} as {c.name} ({i + 1})", (200, c.raw(path)), needles[0])

    def hidden(when, routes, who=None):
        for c in who or (*readers, x.mallory):
            for name, path, needles in routes:
                for i in range(rounds):
                    absent(f"{name} {when} as {c.name} ({i + 1})", c.raw(path), needles)

    everything = page_routes + item_routes + old + gone
    shown("while public", everything)

    # A restriction on the page and on the entity.
    must("owner restricts the cached page", a.protect("Project:Kumquatpage", "read=board"))
    must("owner restricts the cached entity",
         a.rest("PUT", f"/acl/entity/{gem}", {"restrictions": {"read": {"group": "board"}}, "token": at}))
    hidden("once restricted", page_routes + item_routes)
    # What a member is served must not be kept for the next reader.
    shown("for a board member", page_routes[:2] + item_routes[:1], who=(x.carol,))
    hidden("after a member read it", page_routes[:2] + item_routes[:1], who=readers)
    must("owner lifts the page's restriction", a.protect("Project:Kumquatpage", "read=all"))
    must("owner lifts the entity's", a.rest("DELETE", f"/acl/entity/{gem}", {"token": at}))
    shown("once public again", page_routes + item_routes)

    # A hidden revision and a deleted page.
    must("sysop hides the old revision's text",
         x.bob.post(action="revisiondelete", type="revision", ids=str(first), hide="content",
                    token=x.bob.token()), "Success")
    hidden("once its text is hidden", old)
    for c in (*readers, x.mallory):
        for name, r in [
            ("parse by oldid", c.api(action="parse", oldid=first, prop="text|wikitext")),
            ("revisions", c.api(action="query", prop="revisions", revids=first, rvprop="content", rvslots="main")),
            ("compare", c.api(action="compare", fromrev=first, torev=second)),
        ]:
            absent(f"{name} once its text is hidden as {c.name}", r, ["Plum88"])
    must("sysop deletes a page", x.bob.post(action="delete", title="Project:Goner", token=x.bob.token()))
    hidden("once deleted", gone)

    # The whole tenant, private and public again.
    must("owner makes the tenant private",
         a.rest("PUT", "/acl/tenant/librarybase", {"restrictions": {"read": {"group": "user"}}, "token": at}))
    private_needles = [(n, p, [*needles, "Kumquat7", "Cached Gem"]) for n, p, needles in page_routes[:1] + item_routes[:2]]
    private_needles += [(n, p, ["Kumquat7", "Cached Gem"]) for n, p, _ in page_routes[1:3]]
    # The request names the page, and a missing page's answer echoes its title.
    hidden("on a private tenant", private_needles, who=readers)
    must("owner makes the tenant public", a.rest("DELETE", "/acl/tenant/librarybase", {"token": at}))
    shown("on the tenant, public again", page_routes[:2] + item_routes[:2])


def othersites(x):
    """Pages of other sites in a reader's browser (18 §1.7): what each may read as the reader,
    before and after the farm lists one of them."""
    a, c = x.alice, x.carol
    tool, evil = "https://tools.librarybase.example", "https://evil.example"

    def ask(who, site, origin, method="GET", more=None, **params):
        params = {"action": "query", "meta": "userinfo", "format": "json", "formatversion": "2", **params}
        headers = {"Origin": site, **(more or {})}
        return who.s.request(method, f"{ARGS.api}/w/api.php", params={**params, "origin": origin}, headers=headers)

    def readable(r, site):
        """Whether a browser hands the page an answer to a request sent with the cookie."""
        return (r.headers.get("access-control-allow-origin") == site
                and r.headers.get("access-control-allow-credentials") == "true")

    def check(title, good, r):
        if good:
            ok(title)
        else:
            finding(f"CROSS-SITE: {title}", f"{r.status_code} {dict(r.headers)} {r.text[:300]}")

    def listing(who, sites):
        return who.rest("PATCH", "/settings?scope=instance",
                        {"set": {"api.cors_origins": sites}, "token": who.token()})

    check("a wiki lists no site from the start", not readable(ask(c, tool, tool), tool), ask(c, tool, tool))
    r = ask(c, evil, "*")
    check("any site's request is nobody's", "Carol" not in r.text and "set-cookie" not in r.headers, r)
    r = ask(c, evil, "*", meta="tokens")
    check("any site gets no token", "csrftoken" not in r.text, r)
    absent("the confidential page to any site, with a member's cookie",
           ask(c, evil, "*", action="parse", page="Project:Secret", prop="wikitext").text, ["swordfish"])
    deny("a bureaucrat lists a site", listing(c, [evil]))
    deny("the owner lists every site", listing(a, ["*"]))
    must("the owner lists a site", listing(a, [tool]))
    r = ask(c, tool, tool)
    check("a listed site reads as the reader", readable(r, tool) and "Carol" in r.text, r)
    r = ask(c, tool, tool, "OPTIONS", {"Access-Control-Request-Method": "POST",
                                       "Access-Control-Request-Headers": "content-type"})
    check("a listed site's preflight is allowed", readable(r, tool), r)
    for title, site, origin in [("its own name", evil, evil), ("the listed site's name", evil, tool),
                                ("a longer name", tool + ".evil.example", tool + ".evil.example"),
                                ("the listed host over http", "http" + tool[5:], "http" + tool[5:]),
                                ("no name", "null", "null")]:
        r = ask(c, site, origin, meta="tokens")
        check(f"another site by {title}", "access-control-allow-origin" not in r.headers, r)
    must("the owner lists no site", listing(a, []))
    r = ask(c, tool, tool)
    check("a site off the list reads nothing", not readable(r, tool), r)


def private(x):
    a, anon = x.alice, x.anon
    # Other sections write this page too: its text is what two of the probes below look for.
    must("owner writes the public page again", a.edit("Project:Open", "Public text"))
    must("owner makes the tenant private",
         a.rest("PUT", "/acl/tenant/librarybase", {"restrictions": {"read": {"group": "user"}}, "token": a.token()}))
    needles = ["Plain Item", "Public text", "Project:Open", "swordfish", "Hush"]
    # A listing names the page by the site's own name for the namespace, as `LISTING` says.
    listings = ("recentchanges", "site recentchanges", "REST activity")
    for name, probe in [
        ("siteinfo", lambda c: c.api(action="query", meta="siteinfo", siprop="general|namespaces|statistics|usergroups|triplespace")),
        ("wbgetentities", lambda c: c.api(action="wbgetentities", ids=x.plain)),
        ("wbsearchentities", lambda c: c.api(action="wbsearchentities", search="Plain", language="en")),
        ("allpages", lambda c: c.api(action="query", list="allpages", aplimit=50)),
        ("recentchanges", lambda c: c.api(action="query", list="recentchanges", rclimit=50)),
        ("Special:EntityData", lambda c: c.raw(f"/wiki/Special:EntityData/{x.plain}.json")),
        # The request names the page: answered as missing, which echoes the title.
        ("site page", lambda c: c.raw("/wiki/Project:Open").replace("Project:Open", "")),
        ("site item", lambda c: c.raw(f"/wiki/Item:{x.plain}")),
        ("site recentchanges", lambda c: c.raw("/wiki/Special:RecentChanges")),
        ("site version", lambda c: c.raw("/wiki/Special:Version")),
        ("REST version", lambda c: c.rest("GET", "/version")),
        ("REST settings", lambda c: c.rest("GET", "/settings")),
        ("REST tenancy", lambda c: c.rest("GET", "/tenancy")),
        ("REST activity", lambda c: c.rest("GET", "/activity")),
        ("entity turtle", lambda c: c.raw(f"/entity/{x.plain}", headers={"Accept": "text/turtle"})),
        ("parse", lambda c: c.api(action="parse", page="Project:Open", prop="text")),
        ("well-known", lambda c: c.raw("/.well-known/apibase")),
    ]:
        absent(f"private tenant via {name}", probe(anon), [*needles, ":Open"] if name in listings else needles)
    must("a user reads the private tenant",
         x.carol.api(action="wbgetentities", ids=x.plain), "Plain Item")
    must("owner makes the tenant public", a.rest("DELETE", "/acl/tenant/librarybase", {"token": a.token()}))
    must("anon reads again", anon.api(action="wbgetentities", ids=x.plain), "Plain Item")


# ---------------------------------------------------------------------------------------
# Positive: should be able to, but can't.

def positive(x):
    a, b, c, anon = x.alice, x.bob, x.carol, x.anon
    dave = C().register("Dave", "dave-secret-1234")
    erin = C().register("Erin", "erin-secret-1234")
    frank = C().register("Frank", "frank-secret-1234")
    at = a.token()

    # Setup by the owner.
    must("owner defines hr", a.rest("PUT", "/group/hr", {"permissions": [], "token": at}))
    must("owner defines scoped, delegating hr-admins", a.rest("PUT", "/group/hr-admins", {
        "permissions": ["delete", "undelete", "protect", "edit", "createpage", "deleterevision"],
        "within": ["namespace:4"], "adds": ["hr"], "removes": ["hr"], "adds_self": ["hr"],
        "removes_self": ["hr"], "token": at}))
    must("owner grants hr-admins", a.userrights(user="Dave", add="hr-admins"))
    must("owner grants read-all", a.userrights(user="Frank", add="read-all"))
    must("owner grants with expiry", a.userrights(user="Erin", add="autopatrolled", expiry="2099-01-01T00:00:00Z"))
    must("owner reads a group", a.rest("GET", "/group/hr-admins"), "namespace:4")
    must("owner reads usergroups", a.api(action="query", meta="siteinfo", siprop="usergroups"), "hr-admins")
    must("anon reads usergroups", anon.api(action="query", meta="siteinfo", siprop="usergroups"), "hr-admins")

    # Content.
    must("owner edits", a.edit("Project:Handbook", "handbook v1"))
    must("owner edits a subpage", a.edit("Project:Handbook/Sub", "sub v1"))
    must("owner edits a public page", a.edit("Project:Public", "public"))
    thing = a.new_item("Thing")
    vault = a.new_item("Vaulted")
    must("user creates an item", erin.post(action="wbeditentity", new="item", token=erin.token(),
                                          data=json.dumps({"labels": {"en": {"language": "en", "value": "Erins"}}})))
    must("user edits an item", erin.post(action="wbsetlabel", id=thing, language="de", value="Ding", token=erin.token()))
    must("user edits a page", erin.edit("Project:Public", "public v2"))
    must("user creates a page", erin.edit("Project:ErinPage", "mine"))
    must("anon reads", anon.api(action="query", prop="revisions", rvprop="content", titles="Project:Public"), "public v2")

    # Confidential page: a member's full rights.
    must("board member restricts a page", c.protect("Project:Handbook", "read=board"))
    must("board member reads", c.api(action="query", prop="revisions", rvprop="content", titles="Project:Handbook"), "handbook v1")
    must("board member reads the subpage", c.api(action="query", prop="revisions", rvprop="content", titles="Project:Handbook/Sub"), "sub v1")
    must("board member edits", c.edit("Project:Handbook", "handbook v2"))
    must("board member edits the subpage", c.edit("Project:Handbook/Sub", "sub v2"))
    must("board member creates a subpage", c.edit("Project:Handbook/New", "new"))
    must("board member lists it", c.api(action="query", list="allpages", apnamespace=4, aplimit=500), "Handbook/New")
    must("board member sees it in recentchanges", c.api(action="query", list="recentchanges", rcprop="title", rclimit=500), "Handbook/New")
    must("board member sees own contributions", c.api(action="query", list="usercontribs", ucuser="Carol", uclimit=50), "Handbook")
    must("board member parses", c.api(action="parse", page="Project:Handbook", prop="text"), "handbook v2")
    must("board member compares", c.api(action="compare", fromtitle="Project:Handbook", totitle="Project:Public"))
    must("board member reads the ACL", c.rest("GET", f"/acl/page/{c.page_id('Project:Handbook')}"), "board")
    must("board member lists it as protected", c.api(action="query", list="protectedpages", prtype="read", prlimit=500), "Handbook")
    must("board member protects edit", c.protect("Project:Handbook", "edit=board"))
    must("board member sets an expiry", c.protect("Project:Handbook", "edit=board", expiry="2099-01-01T00:00:00Z"))
    must("board member lifts edit protection", c.protect("Project:Handbook", "edit=all"))
    must("read-all reads a confidential page", frank.api(action="query", prop="revisions", rvprop="content", titles="Project:Handbook"), "handbook v2")
    must("read-all lists it", frank.api(action="query", list="allpages", apnamespace=4, aplimit=500), "Handbook")
    must("owner reads it by includes=*", a.api(action="query", prop="revisions", rvprop="content", titles="Project:Handbook"), "handbook v2")
    must("owner lists it", a.api(action="query", list="allpages", apnamespace=4, aplimit=500), "Handbook")
    must("owner sees its log", a.api(action="query", list="logevents", letype="protect", lelimit=50), "Handbook")
    must("bureaucrat adds a sysop to board", c.userrights(user="Bob", add="board"))
    must("sysop in board deletes it", b.post(action="delete", title="Project:Handbook", token=b.token()))
    must("sysop in board sees the deletion logged", b.api(action="query", list="logevents", letype="delete", lelimit=50), "Handbook")
    must("sysop in board undeletes it", b.post(action="undelete", title="Project:Handbook", token=b.token()))
    must("board member reads it after undelete", c.api(action="query", prop="revisions", rvprop="content", titles="Project:Handbook"), "handbook v2")
    absent("still confidential after undelete", erin.api(action="query", prop="revisions", rvprop="content", titles="Project:Handbook"), ["handbook"])
    must("board member lifts confidentiality", c.protect("Project:Handbook", "read=all"))
    must("anon reads it then", anon.api(action="query", prop="revisions", rvprop="content", titles="Project:Handbook"), "handbook v2")
    must("bureaucrat removes the sysop from board", c.userrights(user="Bob", remove="board"))

    # Entity.
    must("board member restricts an entity", c.rest("PUT", f"/acl/entity/{vault}", {"restrictions": {"read": {"group": "board"}}, "token": c.token()}))
    must("board member reads the entity", c.api(action="wbgetentities", ids=vault), "Vaulted")
    must("board member edits the entity", c.post(action="wbsetlabel", id=vault, language="de", value="Tresor", token=c.token()))
    must("board member finds the entity", c.api(action="wbsearchentities", search="Vault", language="en"), vault)
    must("board member reads its history", c.rest("GET", f"/entity/{vault}/history"))
    must("board member reads its provenance", c.rest("GET", f"/entity/{vault}/provenance"), vault)
    must("board member reads its page info", c.api(action="query", prop="info", titles=f"Item:{vault}"), "lastrevid")
    must("owner reads the entity by includes", a.api(action="wbgetentities", ids=vault), "Vaulted")
    must("sysop in board deletes the entity", c.post(action="delete", title=f"Item:{vault}", token=c.token()))
    must("sysop in board undeletes the entity", c.post(action="undelete", title=f"Item:{vault}", token=c.token()))
    must("board member lifts the entity restriction", c.rest("DELETE", f"/acl/entity/{vault}", {"token": c.token()}))
    must("anon reads the entity then", anon.api(action="wbgetentities", ids=vault), "Vaulted")

    # Set.
    r = c.rest("POST", "/acl/set", {"name": "Board docs", "restrictions": {"read": {"group": "board"}},
                                    "members": [{"kind": "entity", "id": vault}], "token": c.token()})
    must("board member creates a set", r)
    set_id = r[1].get("id") if r[0] < 400 else None
    if set_id:
        must("board member adds a page member", c.rest("POST", f"/acl/set/{set_id}/members",
             {"kind": "page", "id": c.page_id("Project:Public"), "token": c.token()}))
        must("board member reads the set", c.rest("GET", f"/acl/set/{set_id}"), "Board docs")
        must("board member lists it", c.api(action="query", list="protectedsets"), "Board docs")
        must("board member reads a set member", c.api(action="query", prop="revisions", rvprop="content", titles="Project:Public"), "public v2")
        must("board member edits a set member", c.edit("Project:Public", "public v3"))
        absent("outsider cannot read a set member", erin.api(action="query", prop="revisions", rvprop="content", titles="Project:Public"), ["public v"])
        must("board member removes a member", c.rest("DELETE", f"/acl/set/{set_id}/members/entity/{vault}", {"token": c.token()}))
        must("board member retires the set", c.rest("DELETE", f"/acl/set/{set_id}", {"token": c.token()}))
        must("anon reads the page after", anon.api(action="query", prop="revisions", rvprop="content", titles="Project:Public"), "public v3")

    # Delegated and scoped administration.
    must("delegate adds to hr", dave.userrights(user="Erin", add="hr"))
    must("delegate removes from hr", dave.userrights(user="Erin", remove="hr"))
    must("delegate joins hr (adds_self)", dave.userrights(user="Dave", add="hr"))
    must("delegate leaves hr (removes_self)", dave.userrights(user="Dave", remove="hr"))
    must("delegate sees changeablegroups", dave.api(action="query", meta="userinfo", uiprop="changeablegroups"), "hr")
    must("scoped member sees ts-scopedrights", dave.api(action="query", meta="userinfo", uiprop="rights"), "ts-scopedrights")
    must("scoped admin edits in scope", dave.edit("Project:Dept", "dept"))
    must("scoped admin creates in scope", dave.edit("Project:Dept/Plan", "plan"))
    must("scoped admin protects in scope", dave.protect("Project:Dept", "edit=sysop"))
    must("scoped admin restricts in scope", dave.protect("Project:Dept", "read=hr-admins"))
    must("scoped admin reads it", dave.api(action="query", prop="revisions", rvprop="content", titles="Project:Dept"), "dept")
    must("scoped admin lifts it", dave.protect("Project:Dept", "read=all"))
    must("scoped admin deletes in scope", dave.post(action="delete", title="Project:Dept/Plan", token=dave.token()))
    must("scoped admin undeletes in scope", dave.post(action="undelete", title="Project:Dept/Plan", token=dave.token()))
    dept = dave.page_id("Project:Dept")
    must("scoped admin opens a thread in scope", dave.rest("POST", "/thread", {"target": {"kind": "page", "id": dept}, "subject": "Dept talk", "text": "hi", "token": dave.token()}))
    rev = dave.api(action="query", prop="revisions", rvprop="ids", titles="Project:Dept")["query"]["pages"][0]["revisions"][0]["revid"]
    must("scoped admin revdels in scope", dave.post(action="revisiondelete", type="revision", ids=str(rev), hide="comment", token=dave.token()), "Success")
    must("scoped admin writes a page ACL in scope", dave.rest("PUT", f"/acl/page/{dept}", {"restrictions": {"edit": {"group": "hr-admins"}}, "token": dave.token()}))

    # Bureaucrat, sysop, notifications.
    must("bureaucrat defines a group", c.rest("PUT", "/group/newbies", {"permissions": [], "token": c.token()}))
    must("bureaucrat defines an including group", c.rest("PUT", "/group/auditors", {"permissions": [], "includes": ["board"], "token": c.token()}))
    must("bureaucrat retires a group", c.rest("DELETE", "/group/newbies", {"token": c.token()}))
    must("bureaucrat lists empty groups", c.rest("GET", "/acl/empty-groups"))
    must("sysop blocks", b.post(action="block", user="Erin", expiry="2099-01-01T00:00:00Z", token=b.token()))
    must("sysop unblocks", b.post(action="unblock", user="Erin", token=b.token()))
    must("sysop blocks with nocreate", b.post(action="block", user="Erin", nocreate=1, token=b.token()))
    must("sysop reblocks", b.post(action="block", user="Erin", reblock=1, token=b.token()))
    logid = b.api(action="query", list="logevents", letype="block", lelimit=1)["query"]["logevents"][0]["logid"]
    must("sysop unblocks by id", b.post(action="unblock", id=logid, token=b.token()))
    must("user edits after unblock", erin.edit("Project:ErinPage", "mine again"))
    must("bureaucrat removes a group", c.userrights(user="Erin", remove="autopatrolled"))
    must("user reads own notifications", erin.api(action="query", meta="notifications", notprop="list|count"), "user-rights")
    must("user marks read", erin.post(action="echomarkread", all=1, token=erin.token()))
    must("user marks seen", erin.post(action="echomarkseen", type="all", token=erin.token()))

    # The owner with suppress; a private tenant for its users.
    must("owner joins suppress", a.userrights(user="Alice", add="suppress"))
    must("owner hides a user", a.post(action="block", user="Erin", hidename=1, token=at))
    must("suppress sees the hidden user's contributions", a.api(action="query", list="usercontribs", ucuser="Erin", uclimit=50), "ErinPage")
    must("suppress sees the name in recentchanges", a.api(action="query", list="recentchanges", rcprop="user|title", rclimit=500), "\"Erin\"")
    must("owner unblocks the hidden user by name", a.post(action="unblock", user="Erin", token=at))
    must("owner suppresses a revision", a.post(action="revisiondelete", type="revision", ids=str(rev), hide="content", suppress="yes", token=at), "Success")
    must("owner unsuppresses it", a.post(action="revisiondelete", type="revision", ids=str(rev), show="content|comment", suppress="no", token=at), "Success")
    must("owner makes the tenant private", a.rest("PUT", "/acl/tenant/librarybase", {"restrictions": {"read": {"group": "user"}}, "token": at}))
    must("user reads the private tenant", erin.api(action="query", prop="revisions", rvprop="content", titles="Project:Public"), "public v3")
    must("user edits the private tenant", erin.edit("Project:ErinPage", "private edit"))
    must("user edits an entity on it", erin.post(action="wbsetlabel", id=thing, language="fr", value="Chose", token=erin.token()))
    must("user searches it", erin.api(action="wbsearchentities", search="Thing", language="en"), thing)
    must("user reads full siteinfo", erin.api(action="query", meta="siteinfo", siprop="general|namespaces"), "namespaces")
    must("login on the private tenant", C().login("Carol", "carol-secret-1234").api(action="query", meta="userinfo"), "Carol")
    must("registration on the private tenant", C().register("Grace", "grace-secret-1234").api(action="query", meta="userinfo"), "Grace")
    must("owner makes the tenant public", a.rest("DELETE", "/acl/tenant/librarybase", {"token": at}))
    must("owner leaves suppress", a.userrights(user="Alice", remove="suppress"))

    if not ARGS.cli:
        print("-- bot and CLI: skipped (no --cli)")
        return
    # A bot with grants.
    cli("subsidiary", "create", "--tenant", ARGS.tenant, "--name", "CarolBot", "--operator", "Carol", "--group", "bot", check=True)
    key = json.loads(cli("subsidiary", "key", "--tenant", ARGS.tenant, "--name", "CarolBot", "--label", "x",
                         "--grant", "editentity", "--grant", "createeditmovepage", "--json", check=True).stdout)
    bot = C("CarolBot")
    bot.s.headers["Authorization"] = f"Bearer {key['bearer']}"
    must("bot edits an entity", bot.post(action="wbsetlabel", id=thing, language="es", value="Cosa", token=bot.token()))
    must("bot edits a page", bot.post(action="edit", title="Project:BotPage", text="bot", token=bot.token()))
    must("bureaucrat adds the bot to board", c.userrights(user="CarolBot", add="board"))
    must("board member restricts a page", c.protect("Project:Public", "read=board"))
    must("bot in board reads it", bot.api(action="query", prop="revisions", rvprop="content", titles="Project:Public"), "public v3")
    must("bot in board edits it", bot.post(action="edit", title="Project:Public", text="bot v4", token=bot.token()))
    must("board member lifts it", c.protect("Project:Public", "read=all"))

    # The CLI's rights commands.
    t = ("--tenant", ARGS.tenant)
    must("CLI appoints an owner", cli_result(cli("member", "add", *t, "--user", "Erin", "--group", "owner", "--reason", "cli")))
    must("the new owner holds owner", erin.api(action="query", meta="userinfo", uiprop="groups"), "owner")
    must("CLI sets a namespace ACL", cli_result(cli("acl", "set", *t, "namespace:4", '{"edit": {"group": "sysop"}}')))
    must("CLI shows it", {} if "sysop" in cli("acl", "show", *t, "namespace:4").stdout else {"error": "not shown"})
    must("sysop edits under the namespace ACL", b.edit("Project:Public", "sysop v5"))
    deny("user cannot edit under the namespace ACL", C().login("Grace", "grace-secret-1234").edit("Project:Public", "x"))
    must("CLI unsets it", cli_result(cli("acl", "unset", *t, "namespace:4")))
    must("CLI defines a group", cli_result(cli("group", "set", *t, "ops", '{"permissions": ["delete"], "notify_joins": true}')))
    must("CLI shows it", {} if "delete" in cli("group", "show", *t, "ops").stdout else {"error": "not shown"})
    must("CLI removes the owner", cli_result(cli("member", "remove", *t, "--user", "Erin", "--group", "owner")))
    absent("the former owner no longer holds owner", erin.api(action="query", meta="userinfo", uiprop="groups"), ["\"owner\""])


SECTIONS = [
    ("leaks", leaks), ("oracles", oracles), ("escalation", escalation), ("delegation", delegation),
    ("includes", includes), ("threads", threads), ("discussions", discussions), ("watching", watching),
    ("stream", stream),
    ("deletion", deletion),
    ("talkdeletion", talkdeletion),
    ("erasure", erasure),
    ("moves", moves),
    ("projections", projections),
    ("updates", updates),
    ("dumps", dumps),
    ("email", email),
    ("keys", keys),
    ("account", account),
    ("exportjob", exportjob),
    ("pagerights", pagerights),
    ("nuke", nuke),
    ("jobs", jobs),
    ("imports", imports),
    ("bearer", bearer),
    ("owner", owner), ("hidden-names", hidden_names), ("tokens", tokens), ("hidden-text", hidden_text),
    ("messages", messages), ("protectedsets", protectedsets), ("tlog", tlog), ("lag", lag), ("inbox", inbox),
    ("statements", statements), ("merges", merges),
    ("cache", cache),
    ("othersites", othersites),
    ("private", private),
    ("positive", positive),
]


def audited(blind, unread, wanted):
    """Holds what the audit could not show able to fail to the list of `--known`, for the
    sections that ran: the exit status."""
    crashed = [t for t, _ in FINDINGS if t.startswith("CRASH: ")]
    for title in crashed:
        print(f"!! {title}: its probes were not all read")
    if not ARGS.known:
        return 1 if crashed else 0
    # A name the run made carries the run's number (`Noor18330`).
    now = {f"{kind} {section}: " + re.sub(r"(?<=[A-Za-z])\d+", "N", title)
           for kind, keys in (("silent", blind), ("unread", unread)) for _, title, section in keys}
    listed = set(known_list.read(ARGS.known))
    here = {e for e in listed if e.split(" ", 1)[1].split(":", 1)[0] in wanted}
    if ARGS.write_known and not crashed:
        known_list.write(ARGS.known, SILENT_HEAD, (listed - here) | now)
        print(f"\n== wrote {ARGS.known}")
        return 0
    new, gone = sorted(now - here), sorted(here - now)
    print(f"\n== {ARGS.known}: {len(now & here)} as listed, {len(new)} not listed, {len(gone)} listed and no longer so")
    for e in new:
        print(f"!! not shown able to fail: {e}")
    if new:
        print("   Have the section see its route carry the needles (`carried`, `shown`, `proven`), or aim the\n"
              "   probe at one that does; else list it, with the reason after it (`entry  # reason`).")
    for e in gone:
        print(f"!! stale: {e}")
    if gone:
        print("   Each now finds its needles, is read, or is no longer made: remove it from the list.")
    return 1 if new or gone or crashed else 0


def main():
    global ARGS  # noqa: PLW0603
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--api", default="http://127.0.0.1:18290", help="server base URL")
    p.add_argument("--host", help="Host header, for a server without --dev-tenant")
    p.add_argument("--tenant", default="librarybase")
    p.add_argument("--owner-password", help="Alice's password (or --owner-password-file)")
    p.add_argument("--owner-password-file")
    p.add_argument("--cli", help="the triplespace binary, for registration challenges, bots and the CLI checks")
    p.add_argument("--db", help="TRIPLESPACE_DATABASE_URL for the CLI")
    p.add_argument("--dumps-dir", help="the server's --dumps-dir; the dumps section writes dumps there")
    p.add_argument("--key-file", help="the instance's signing key, for the checkpoint the tlog section reads")
    p.add_argument("--mail-dir", help="where the server's `log` mail transport writes; the email section reads codes there")
    p.add_argument("--replicas", type=int, default=1,
                   help="how many web replicas take turns behind --api; the cache section repeats each read for all of them")
    p.add_argument("--sections", help="comma-separated subset; `--list` names them")
    p.add_argument("--list", action="store_true")
    p.add_argument("--audit", action="store_true",
                   help="audit the leak probes instead of running them: every read is made as the owner, "
                        "who may read everything, and each `absent` probe that still finds none of its "
                        "needles is listed, since it could not have caught a leak. Writes stay each "
                        "client's own, so the battery's other checks mean nothing in this mode")
    p.add_argument("--known", help="with --audit, the list of probes known to be silent or unread "
                                   "(tools/probe_silent.txt): exit 1 when what the audit finds differs from it")
    p.add_argument("--write-known", action="store_true", help="with --known, rewrite the list instead, reasons kept")
    ARGS = p.parse_args()
    if ARGS.list:
        print("\n".join(n for n, _ in SECTIONS))
        return 0
    if ARGS.owner_password_file:
        with open(ARGS.owner_password_file, encoding="utf-8") as f:
            ARGS.owner_password = f.read().strip()
    if not ARGS.owner_password:
        p.error("--owner-password or --owner-password-file")
    wanted = set(ARGS.sections.split(",")) if ARGS.sections else {n for n, _ in SECTIONS}
    unknown = wanted - {n for n, _ in SECTIONS}
    if unknown:
        p.error(f"unknown sections: {', '.join(sorted(unknown))}")

    cast = Cast()
    for name, section in SECTIONS:
        if name not in wanted:
            continue
        print(f"\n== {name}")
        SECTION[0] = name
        try:
            section(cast)
        except Exception as e:  # noqa: BLE001 — a section that crashes is a finding too
            line = e.__traceback__
            while line.tb_next:
                line = line.tb_next
            finding(f"CRASH: {name}", f"{type(e).__name__}: {e} (line {line.tb_lineno})")

    if ARGS.audit:
        blind = sorted(k for k, hit in AUDITED.items() if not hit and k[1] not in PROVEN)
        unread = sorted(UNSWAPPED - set(AUDITED))
        others = sum(not t.startswith(NOT_MADE) for t, _ in FINDINGS)
        print(f"\n-- {others} other checks failed and are not shown: every read was the owner's, so they mean nothing here")
        print(f"\n== audit: {len(AUDITED)} leak probes read as the owner, {len(blind)} never found their needles; "
              f"{len(unread)} more the audit could not read for")
        for line, title, _ in blind:
            print(f"- line {line}: {title}")
        for line, title, _ in unread:
            print(f"~ line {line}: {title}")
        return audited(blind, unread, wanted)
    if WAITS[0]:
        print(f"\n-- waited out the read rate limit {WAITS[0]} times")
    if OWED:
        print(f"\n-- {len(OWED)} probes are owed, leaks of what is decided and not built:")
        for reason in sorted({r for r, _ in OWED}):
            print(f"   {reason}: {sum(1 for r, _ in OWED if r == reason)}")
    print(f"\n== {CHECKS[0]} checks, {len(FINDINGS)} findings")
    for title, _ in FINDINGS:
        print(f"- {title}")
    return 1 if FINDINGS else 0


if __name__ == "__main__":
    sys.exit(main())
