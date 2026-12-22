#!/usr/bin/env python3
"""Set up the FamilySearch demo (SCA-639) in one command: on a fresh local instance, or on a
tenant that exists already.

  setup.py --dir DIR --slice SLICE.xml [--db fsdemo] [--port 8090] [--bin target/release]
  setup.py --dir DIR --slice SLICE.xml --api https://wiki.example --user NAME@LABEL

**A fresh local instance.** In DIR, a working folder of its own: creates the Postgres
database, a test owner password (`owner-test.pw`, mode 600, generated), `.env`, and the
instance (`triplespace instance create`, owner "Demo", tenant = the database's name); starts
`triplespace-server` in the background (its log `server.log`, its PID `server.pid`); mirrors
every Wikidata entity tools/fs_demo/vocabulary.toml names, with `triplespace follow --once`,
retrying while Wikidata's replication lag refuses it; creates the local properties and items
the vocabulary uses (P1-P9 and Q1-Q6 there); writes the stand-in templates; and imports the
slice's pages. The database must not exist yet. Stop the server with
`kill $(cat DIR/server.pid)`.

**A tenant that exists (`--api`).** Everything goes through the tenant's API at that address,
and nothing is created or started on this machine. NAME@LABEL is a bot password's name
(`action=login`); a name without `@` logs in as that account (`action=clientlogin`). The
password is read from the environment variable FS_DEMO_PASSWORD, or from `--password-file`;
it is never an argument. The account needs to create properties, edit templates and import.
The tenant must list Wikidata as a provider, and its follower has to run on the server:
asking for the entities queues them, and the script waits up to `--wait` minutes for them,
saying what to run there (`triplespace follow --provider wikidata --once`).

In both, a property, item or template that exists already (by its English label, or its
title) is kept and not created again, so a second run completes a first. A property is kept
only when its data type is the vocabulary's too: where every property of that label has
another type, the script names them and stops before it creates or queues anything. Where the
tenant gives the local entities other IDs than the vocabulary's, DIR/vocabulary.toml is
written with those, to pass to extract.py and smw.py, and the IDs are printed. Prints how
long each step took.
"""

from __future__ import annotations

import argparse
import http.cookiejar
import json
import os
import re
import secrets
import subprocess
import sys
import time
import urllib.parse
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent

# The tenant's own properties, in the order that gives them P1-P9: label, datatype,
# description, formatter URL, URL match pattern.
PROPERTIES = [
    ("FamilySearch collection ID", "external-id", "identifier of a historical record collection on FamilySearch",
     "https://www.familysearch.org/search/collection/$1", r"^https?://(?:www\.)?familysearch\.org/(?:en/)?search/collection/(\d+)"),
    ("stated in line", "string", "the line of the source page a statement was read from", None, None),
    ("FamilySearch Catalog ID", "external-id", "identifier of a title or item in the FamilySearch Catalog",
     "https://www.familysearch.org/search/catalog/$1", r"^https?://(?:www\.)?familysearch\.org/(?:en/)?search/catalog/(\d+)"),
    ("FamilySearch Library call number", "external-id", "call number of a book or film in the FamilySearch Library", None, None),
    ("Ancestry collection ID", "external-id", "identifier of a record collection (database) on Ancestry",
     "https://www.ancestry.com/search/collections/$1/",
     r"^https?://(?:www\.|search\.)?ancestry\.[a-z.]+/(?:search/collections/([^/?#]+)|.*[?&]dbid=(\d+))"),
    ("MyHeritage collection ID", "external-id", "identifier of a record collection on MyHeritage",
     "https://www.myheritage.com/research/collection-$1", r"^https?://(?:www\.)?myheritage\.[a-z.]+/research/collection-(\d+)"),
    ("Findmypast dataset", "external-id", "name of a record set on Findmypast, as its search address gives it",
     "https://www.findmypast.com/search-world-records/$1",
     r"^https?://(?:www\.|search\.)?findmypast\.[a-z.]+/search-world-records/([a-z0-9-]+)"),
    ("record type", "wikibase-item", "kind of records a collection holds, such as baptisms, censuses or land records", None, None),
    ("colonial administration", "wikibase-item", "colonial power under which the records were created", None, None),
]

# Record types Wikidata has no general item for: Q1-Q6.
ITEMS = [
    ("land records", "records of the ownership, transfer and occupation of land"),
    ("military records", "records of service in armed forces"),
    ("confirmation records", "church records of confirmations"),
    ("wills and testaments", "records of a person's wishes for their estate after death"),
    ("naturalization records", "records of the grant of citizenship to immigrants"),
    ("immigration records", "records of arrivals of immigrants"),
]

# Mirrored entities the vocabulary does not name but the setup and the reference use.
EXTRA_MIRRORS = ["WDP1630", "WDP8966", "WDP854", "WDP248"]


class Api:
    def __init__(self, base: str):
        self.base = base
        self.jar = http.cookiejar.CookieJar()
        self.opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(self.jar))
        self.opener.addheaders = [("User-Agent", "triplespace-fs-demo-setup/1")]

    def call(self, **params):
        params.setdefault("format", "json")
        data = urllib.parse.urlencode(params).encode()
        return json.loads(self.opener.open(self.base + "/w/api.php", data).read())

    def upload(self, field: str, name: str, content: bytes, **params):
        """A call with one file, as `multipart/form-data`."""
        params.setdefault("format", "json")
        boundary = "----fsdemo" + secrets.token_hex(12)
        body = b""
        for k, v in params.items():
            body += f'--{boundary}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode()
        body += (f'--{boundary}\r\nContent-Disposition: form-data; name="{field}"; filename="{name}"\r\n'
                 "Content-Type: application/xml\r\n\r\n").encode() + content + f"\r\n--{boundary}--\r\n".encode()
        request = urllib.request.Request(self.base + "/w/api.php", body,
                                         {"Content-Type": f"multipart/form-data; boundary={boundary}"})
        return json.loads(self.opener.open(request).read())

    def token(self, kind: str = "csrf") -> str:
        return self.call(action="query", meta="tokens", type=kind)["query"]["tokens"][kind + "token"]

    def login(self, user: str, password: str) -> None:
        """A bot password (`name@label`) with `action=login`, an account with `action=clientlogin`."""
        if "@" in user:
            r = self.call(action="login", lgname=user, lgpassword=password, lgtoken=self.token("login")).get("login", {})
            if r.get("result") != "Success":
                sys.exit(f"login failed: {r.get('reason', r)}")
            return
        r = self.call(action="clientlogin", username=user, password=password,
                      loginreturnurl=self.base + "/", logintoken=self.token("login"))
        if r.get("clientlogin", {}).get("status") != "PASS":
            sys.exit(f"login failed: {r.get('clientlogin', r).get('message', r)}")


def step(name: str, started: list) -> None:
    now = time.monotonic()
    if started:
        print(f"  {now - started[-1]:6.1f}s")
    print(f"- {name}", flush=True)
    started.append(now)


def run(*cmd, cwd: Path, env=None) -> str:
    r = subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, text=True)
    if r.returncode:
        sys.exit(f"{' '.join(map(str, cmd))} failed:\n{r.stdout}{r.stderr}")
    return r.stdout + r.stderr


def wanted_mirrors() -> list:
    text = (HERE / "vocabulary.toml").read_text(encoding="utf-8")
    ids = sorted(set(re.findall(r"\bWD[PQ]\d+\b", text)) | set(EXTRA_MIRRORS))
    return ids


def missing(api: Api, ids: list) -> list:
    out = []
    for i in range(0, len(ids), 50):
        r = api.call(action="wbgetentities", ids="|".join(ids[i:i + 50]), props="info")
        out += [k for k, v in r.get("entities", {}).items() if "missing" in v]
    return out


def local_ids(api: Api, kind: str, label: str) -> list:
    """The tenant's own properties or items whose English label is `label`."""
    r = api.call(action="wbsearchentities", search=label, language="en", type=kind, limit=50)
    return [hit["id"] for hit in r.get("search", [])
            if re.fullmatch(r"[PQ]\d+", hit.get("id", "")) and hit.get("label", "").lower() == label.lower()]


def kept_properties(api: Api) -> dict:
    """The tenant's own property for each label of PROPERTIES it has one for, of the data type
    the vocabulary needs. Stops, naming them all, where a label's only properties have another."""
    kept, wrong = {}, []
    for label, datatype, *_ in PROPERTIES:
        ids = local_ids(api, "property", label)
        if not ids:
            continue
        entities = api.call(action="wbgetentities", ids="|".join(ids), props="datatype").get("entities", {})
        types = {pid: entities.get(pid, {}).get("datatype") for pid in ids}
        fits = [pid for pid in ids if types[pid] == datatype]
        if fits:
            kept[label] = fits[0]
        else:
            wrong.append(f'  "{label}" has to be {datatype}: ' + ", ".join(f"{pid} is {t}" for pid, t in types.items()))
    if wrong:
        sys.exit("this tenant has properties with the vocabulary's labels but other data types:\n" + "\n".join(wrong)
                 + "\nGive them other English labels and run this again; nothing was created")
    return kept


def renumbered(text: str, ids: dict) -> str:
    """The vocabulary with its local IDs replaced by the tenant's; `WD…` IDs are not local."""
    return re.sub(r"(?<![A-Za-z0-9])[PQ]\d+(?![0-9A-Za-z])", lambda m: ids.get(m.group(0), m.group(0)), text)


def existing(api: Api, titles: list) -> set:
    out = set()
    for i in range(0, len(titles), 50):
        r = api.call(action="query", titles="|".join(titles[i:i + 50]), prop="info", formatversion=2)
        out |= {page["title"] for page in r.get("query", {}).get("pages", []) if not page.get("missing")}
    return out


def templates(path: Path) -> list:
    """The stand-in templates: (title, text) for each `=== Template:Name ===` section."""
    pages, title, lines = [], None, []
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.startswith("=== ") and line.endswith(" ==="):
            if title:
                pages.append((title, "\n".join(lines).strip()))
            title, lines = line[4:-4].strip(), []
        elif title:
            lines.append(line)
    if title:
        pages.append((title, "\n".join(lines).strip()))
    return pages


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--dir", required=True, help="a working folder for this instance")
    p.add_argument("--slice", required=True, help="the export of pages to import (tools/fs_slice.py cut)")
    p.add_argument("--db", default="fsdemo", help="the database and tenant name (default fsdemo)")
    p.add_argument("--db-user", default=os.environ.get("USER", "postgres"))
    p.add_argument("--port", type=int, default=8090)
    p.add_argument("--bin", default=str(ROOT / "target" / "release"), help="where triplespace and triplespace-server are")
    p.add_argument("--api", help="the address of a tenant that exists, such as https://wiki.example: set the demo up there")
    p.add_argument("--user", help="with --api: a bot password's name (NAME@LABEL), or an account's")
    p.add_argument("--password-file", help="with --api: a file holding the password, instead of FS_DEMO_PASSWORD")
    p.add_argument("--wait", type=int, default=30, help="with --api: minutes to wait for the server's follower (default 30)")
    args = p.parse_args()

    folder = Path(args.dir).resolve()
    folder.mkdir(parents=True, exist_ok=True)
    binaries = Path(args.bin)
    hosted = bool(args.api)
    started: list = []
    t0 = time.monotonic()

    if hosted:
        if not args.user:
            sys.exit("--api needs --user")
        if args.password_file:
            password = Path(args.password_file).read_text().strip()
        else:
            password = os.environ.get("FS_DEMO_PASSWORD", "")
        if not password:
            sys.exit("set FS_DEMO_PASSWORD, or pass --password-file")
        base = re.sub(r"/(w/api\.php)?$", "", args.api)
        step(f"log in to {base} as {args.user}", started)
        api = Api(base)
        api.login(args.user, password)
        server = None
    else:
        base = f"http://127.0.0.1:{args.port}"
        step(f"database {args.db}, password and .env", started)
        run("createdb", "-U", args.db_user, args.db, cwd=folder)
        pw = folder / "owner-test.pw"
        pw.write_text(secrets.token_urlsafe(18) + "\n")
        pw.chmod(0o600)
        (folder / ".env").write_text(
            f"TRIPLESPACE_DATABASE_URL=postgres://{args.db_user}@localhost/{args.db}\n"
            f"TRIPLESPACE_KEY_FILE={args.db}.key\nTRIPLESPACE_LISTEN=127.0.0.1:{args.port}\n"
            f"TRIPLESPACE_MODE=development\nTRIPLESPACE_DEV_TENANT={args.db}\n")

        step("instance", started)
        run(binaries / "triplespace", "instance", "create", "--farm-slug", args.db + "-farm", "--tenant", args.db,
            "--base", base, "--provider", "wikidata", "--owner-name", "Demo", "--owner-password-file", "owner-test.pw",
            cwd=folder)

        step("server", started)
        log = open(folder / "server.log", "w")
        server = subprocess.Popen([str(binaries / "triplespace-server")], cwd=folder, stdout=log, stderr=subprocess.STDOUT,
                                  start_new_session=True)
        (folder / "server.pid").write_text(f"{server.pid}\n")
        for _ in range(120):
            try:
                urllib.request.urlopen(base + "/w/api.php?action=query&meta=siteinfo&format=json", timeout=2)
                break
            except OSError:
                if server.poll() is not None:
                    sys.exit(f"the server stopped: see {folder / 'server.log'}")
                time.sleep(0.5)
        api = Api(base)
        api.login("Demo", pw.read_text().strip())

    properties = kept_properties(api)  # first, so that a clash stops the run before it changes anything

    ids = wanted_mirrors()
    step(f"mirror {len(ids)} Wikidata entities", started)
    left = missing(api, ids)  # asking for them queues them (0070 §2.1)
    if hosted and left:
        print(f"  {len(left)} asked for. On the server, run: triplespace follow --provider wikidata --once\n"
              f"  waiting up to {args.wait} minutes", flush=True)
    for attempt in range(args.wait * 2 if hosted else 20):
        if not left:
            break
        if hosted:
            time.sleep(30)
            left = missing(api, ids)
            continue
        out = subprocess.run([str(binaries / "triplespace"), "follow", "--provider", "wikidata", "--once"],
                             cwd=folder, capture_output=True, text=True)
        left = missing(api, ids)
        if left:
            reason = "Wikidata is lagging (maxlag)" if "maxlag" in out.stderr + out.stdout else "not yet fetched"
            print(f"  {len(left)} left: {reason}; retrying in 30s", flush=True)
            time.sleep(30)
    if left:
        why = (": does the tenant list Wikidata as a provider, and did its follower run? "
               "Run this again once it has; what is done already is kept") if hosted else ""
        sys.exit(f"still not mirrored: {' '.join(left)}{why}")

    step(f"local properties ({len(PROPERTIES)}) and items ({len(ITEMS)})", started)
    token = api.token()

    def string_claim(pid, value):
        return {"mainsnak": {"snaktype": "value", "property": pid, "datatype": "string",
                             "datavalue": {"type": "string", "value": value}}, "type": "statement", "rank": "normal"}

    def create(kind: str, label: str, data: dict) -> str:
        r = api.call(action="wbeditentity", new=kind, token=token, data=json.dumps(data))
        got = r.get("entity", {}).get("id")
        if not got:
            sys.exit(f"could not create {label}: {r.get('error', {}).get('info', r)}")
        return got

    local, kept = {}, []  # the vocabulary's ID -> the tenant's
    for n, (label, datatype, desc, formatter, pattern) in enumerate(PROPERTIES, 1):
        got = properties.get(label)
        if got:
            kept.append(got)
        else:
            claims = [string_claim("WDP1630", formatter)] if formatter else []
            if pattern:
                claims.append(string_claim("WDP8966", pattern))
            got = create("property", label, {
                "labels": {"en": {"language": "en", "value": label}},
                "descriptions": {"en": {"language": "en", "value": desc}}, "datatype": datatype, "claims": claims})
        local[f"P{n}"] = got
    for n, (label, desc) in enumerate(ITEMS, 1):
        got = next(iter(local_ids(api, "item", label)), None)
        if got:
            kept.append(got)
        else:
            got = create("item", label, {
                "labels": {"en": {"language": "en", "value": label}},
                "descriptions": {"en": {"language": "en", "value": "type of genealogical record: " + desc}}})
        local[f"Q{n}"] = got
    if kept:
        print(f"  kept, there already: {' '.join(kept)}")
    vocabulary = HERE / "vocabulary.toml"
    if any(k != v for k, v in local.items()):
        vocabulary = folder / "vocabulary.toml"
        vocabulary.write_text(renumbered((HERE / "vocabulary.toml").read_text(encoding="utf-8"), local), encoding="utf-8")
        print(f"  this tenant's IDs differ from the vocabulary's: use {vocabulary}\n  "
              + ", ".join(f"{k} is {v}" for k, v in local.items() if k != v))

    step("stand-in templates", started)
    pages = templates(HERE / "templates.wiki")
    there = existing(api, [title for title, _ in pages])
    for title, text in pages:
        if title in there:
            continue
        r = api.call(action="edit", title=title, text=text, token=token, summary="Stand-in template for the FamilySearch demo")
        if r.get("edit", {}).get("result") != "Success":
            sys.exit(f"could not create {title}: {r.get('error', {}).get('info', r)}")
    print(f"  {len(pages) - len(there)} templates created" + (f"; kept, there already: {', '.join(sorted(there))}" if there else ""))

    step("import the slice's pages", started)
    if hosted:
        export = Path(args.slice).resolve()
        r = api.upload("xml", export.name, export.read_bytes(), action="import", interwikiprefix="familysearch",
                       summary="Pages for the FamilySearch demo", token=token)
        if "error" in r:
            sys.exit(f"the import failed: {r['error'].get('info', r['error'])}")
        job = r.get("job", {})
        print(f"  {len(r.get('import', []))} pages; job {job.get('id')} {job.get('status', '')}".rstrip())
    else:
        print("  " + run(binaries / "triplespace", "import", "--tenant", args.db, "--file", str(Path(args.slice).resolve()),
                         "--source", "familysearch", cwd=folder).strip().splitlines()[-4].strip())

    step("done", started)
    where = f"{base}/wiki/Special:CreateEntitiesFromFile"
    print(f"set up in {time.monotonic() - t0:.0f}s: {where}; the line of a statement's reference is {local['P2']}; "
          f"the vocabulary is {vocabulary}")
    if not hosted:
        print(f"as Demo (password in {pw}); server PID {server.pid}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
