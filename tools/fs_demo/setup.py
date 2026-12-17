#!/usr/bin/env python3
"""Set up a fresh local instance for the FamilySearch demo (SCA-639), in one command.

  setup.py --dir DIR --slice SLICE.xml [--db fsdemo] [--port 8090] [--bin target/release]

In DIR, a working folder of its own: creates the Postgres database, a test owner password
(`owner-test.pw`, mode 600, generated), `.env`, and the instance (`triplespace instance
create`, owner "Demo", tenant = the database's name); starts `triplespace-server` in the
background (its log `server.log`, its PID `server.pid`); mirrors every Wikidata entity
tools/fs_demo/vocabulary.toml names, with `triplespace follow --once`, retrying while
Wikidata's replication lag refuses it; creates the local properties P1-P9 and items Q1-Q6
the vocabulary uses, checking they get those IDs; and imports the slice's pages. Prints
how long each step took.

The database must not exist yet. Stop the server with `kill $(cat DIR/server.pid)`.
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
    def __init__(self, base: str, folder: Path):
        self.base = base
        self.jar = http.cookiejar.CookieJar()
        self.opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(self.jar))
        self.folder = folder

    def call(self, **params):
        params.setdefault("format", "json")
        data = urllib.parse.urlencode(params).encode()
        return json.loads(self.opener.open(self.base + "/w/api.php", data).read())

    def token(self, kind: str = "csrf") -> str:
        return self.call(action="query", meta="tokens", type=kind)["query"]["tokens"][kind + "token"]

    def login(self) -> None:
        password = (self.folder / "owner-test.pw").read_text().strip()
        r = self.call(action="clientlogin", username="Demo", password=password,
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
    args = p.parse_args()

    folder = Path(args.dir).resolve()
    folder.mkdir(parents=True, exist_ok=True)
    binaries = Path(args.bin)
    base = f"http://127.0.0.1:{args.port}"
    started: list = []
    t0 = time.monotonic()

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
    api = Api(base, folder)
    api.login()

    ids = wanted_mirrors()
    step(f"mirror {len(ids)} Wikidata entities", started)
    left = missing(api, ids)  # asking for them queues them (0070 §2.1)
    for attempt in range(20):
        if not left:
            break
        out = subprocess.run([str(binaries / "triplespace"), "follow", "--provider", "wikidata", "--once"],
                             cwd=folder, capture_output=True, text=True)
        left = missing(api, ids)
        if left:
            reason = "Wikidata is lagging (maxlag)" if "maxlag" in out.stderr + out.stdout else "not yet fetched"
            print(f"  {len(left)} left: {reason}; retrying in 30s", flush=True)
            time.sleep(30)
    if left:
        sys.exit(f"still not mirrored: {' '.join(left)}")

    step("local properties P1-P9 and items Q1-Q6", started)
    token = api.token()

    def string_claim(pid, value):
        return {"mainsnak": {"snaktype": "value", "property": pid, "datatype": "string",
                             "datavalue": {"type": "string", "value": value}}, "type": "statement", "rank": "normal"}

    for n, (label, datatype, desc, formatter, pattern) in enumerate(PROPERTIES, 1):
        claims = [string_claim("WDP1630", formatter)] if formatter else []
        if pattern:
            claims.append(string_claim("WDP8966", pattern))
        data = {"labels": {"en": {"language": "en", "value": label}}, "descriptions": {"en": {"language": "en", "value": desc}},
                "datatype": datatype, "claims": claims}
        got = api.call(action="wbeditentity", new="property", token=token, data=json.dumps(data)).get("entity", {}).get("id")
        if got != f"P{n}":
            sys.exit(f"{label} became {got}, not P{n}: the vocabulary expects a fresh tenant")
    for n, (label, desc) in enumerate(ITEMS, 1):
        data = {"labels": {"en": {"language": "en", "value": label}},
                "descriptions": {"en": {"language": "en", "value": "type of genealogical record: " + desc}}}
        got = api.call(action="wbeditentity", new="item", token=token, data=json.dumps(data)).get("entity", {}).get("id")
        if got != f"Q{n}":
            sys.exit(f"{label} became {got}, not Q{n}: the vocabulary expects a fresh tenant")

    step("stand-in templates", started)
    pages = templates(HERE / "templates.wiki")
    for title, text in pages:
        result = api.call(action="edit", title=title, text=text, token=token,
                          summary="Stand-in template for the FamilySearch demo").get("edit", {}).get("result")
        if result != "Success":
            sys.exit(f"could not create {title}")
    print(f"  {len(pages)} templates")

    step("import the slice's pages", started)
    print("  " + run(binaries / "triplespace", "import", "--tenant", args.db, "--file", str(Path(args.slice).resolve()),
                     "--source", "familysearch", cwd=folder).strip().splitlines()[-4].strip())

    step("done", started)
    print(f"set up in {time.monotonic() - t0:.0f}s: {base}/wiki/Special:CreateEntitiesFromFile, as Demo "
          f"(password in {pw}); server PID {server.pid}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
