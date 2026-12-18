#!/usr/bin/env bash
# Records the skins' parity corpus (19 §5.10): a test instance on the server's
# fixtures (the e2e entities, Librarybase's own wikitext pages, the internetdomains sample),
# seeded by `tools/skin_corpus.py` with a week's worth of activity, then every page the site
# serves recorded as three viewers into `crates/triplespace-ui/tests/corpus/exchanges/` with
# their cases in `cases.recorded.json`.
#
#   TRIPLESPACE_TEST_DATABASE_URL=postgres://… tools/skin_corpus.sh
#
# Needs the binaries built (`cargo build -p triplespace-cli -p triplespace-server
# -p triplespace-web`; BIN overrides target/debug), `ui/dist` built before them, and the
# `requests` Python package (PYTHON overrides python3; dev_env.sh's .venv has it).
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/.." && pwd)"
bin="${BIN:-$root/target/debug}"
python="${PYTHON:-python3}"
admin="${TRIPLESPACE_TEST_DATABASE_URL:?set TRIPLESPACE_TEST_DATABASE_URL}"
# The database is this run's own (`tscorpus_p` and the process ID) unless DB names one, so that two
# runs on one server do not drop each other's.
db="${DB:-tscorpus_p$$}"
url="${admin%/*}/$db"
port="${PORT:-18380}"
# Another copy of this script on the same port would have this one talk to that one's server.
if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
	echo "port $port is in use, by another run of this script perhaps: set PORT to move this one" >&2
	exit 1
fi
api="http://127.0.0.1:$port"
tenant=librarybase
fixtures="$root/crates/triplespace-server/tests/fixtures"
out="$root/crates/triplespace-ui/tests/corpus"
work="$(mktemp -d)"
# The instance key, which signs the command line's changes to the tenant (08 §8.1).
export TRIPLESPACE_KEY_FILE="$work/k.key"
pids=()
cleanup() {
	status=$?
	for p in "${pids[@]}"; do kill "$p" 2>/dev/null || true; done
	if [ "$status" -ne 0 ] && [ -f "$work/api.log" ]; then
		echo "--- API log"
		tail -n 30 "$work/api.log"
	fi
	psql "$admin" -q -c "DROP DATABASE IF EXISTS $db WITH (FORCE)" >/dev/null 2>&1 || true
	rm -rf "$work"
	exit "$status"
}
trap cleanup EXIT

psql "$admin" -q -c "DROP DATABASE IF EXISTS $db WITH (FORCE)" -c "CREATE DATABASE $db" >/dev/null
export TRIPLESPACE_DATABASE_URL="$url"
echo 'corpus-owner-secret-1234' >"$work/owner.pw"
"$bin/triplespace" instance create --farm-slug scatter --tenant $tenant --base https://librarybase.org \
	--key-file "$work/k.key" --provider internetdomains --adopt https://librarybase.org/ \
	--owner 2 --owner-name Alice --owner-password-file "$work/owner.pw" >/dev/null
# Registration is real but cheap (0087 §4), as tools/acl_check.sh sets it.
"$bin/triplespace" settings set --tenant $tenant challenge.bits 10 >/dev/null
"$bin/triplespace" settings set --tenant $tenant challenge.max_bits 14 >/dev/null
# The fixture's revisions are dated a day ago, to stay inside recent changes' 30-day window.
# Its author Alice is user 7 there, which Librarybase's wikitext slice gives to `Example`;
# an adoption refuses a source account the tenant holds under another name (0035 A16), so
# the owner is Alice under user 2, which neither dump uses.
yesterday="$(date -u -d '1 day ago' +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || date -u -v-1d +%Y-%m-%dT%H:%M:%SZ)"
sed -e "s/2026-09-20T14:02:11Z/$yesterday/g" -e 's|<username>Alice</username><id>7</id>|<username>Alice</username><id>2</id>|g' \
	"$fixtures/site-entities.xml" >"$work/site-entities.xml"
"$bin/triplespace" adopt --tenant $tenant --dump "$work/site-entities.xml" \
	--source https://librarybase.org/ --version test --frozen --counters item=6,property=12 >/dev/null
"$bin/triplespace" adopt --tenant $tenant --dump "$root/docs/samples/librarybase/dump/librarybase-wikitext.xml.gz" \
	--source https://librarybase.org/ --version pages --frozen >/dev/null
"$bin/triplespace" sync --provider internetdomains --dump "$fixtures/internetdomains.json" \
	--version 20261001 >/dev/null
# A load writes no activity rows for its records (0013 §5.5): the `sync` rows a history shows
# are the follower's. So the follower reads one upstream edit from a stand-in for the wiki's
# api.php (ui/e2e/wiki.mjs), as the end-to-end suite does, and stops.
wikiport="${WIKI_PORT:-18390}"
node "$root/ui/e2e/wiki.mjs" "$wikiport" "$fixtures/internetdomains.json" &
wiki=$!
pids+=($wiki)
for _ in $(seq 50); do
	if curl -sf -o /dev/null "http://127.0.0.1:$wikiport/w/api.php?action=query&meta=siteinfo"; then break; fi
	sleep 0.2
done
"$bin/triplespace" follow --provider internetdomains --api "http://127.0.0.1:$wikiport/w/api.php" \
	--once --anonymous --key-file "$work/k.key" >"$work/follow.log" 2>&1 || {
	echo "--- follow log"
	cat "$work/follow.log"
	exit 1
}
kill "$wiki" 2>/dev/null || true

"$bin/triplespace-server" --listen "127.0.0.1:$port" --key-file "$work/k.key" --mode development \
	--dev-tenant $tenant --trusted-proxy 127.0.0.1 --ui off >"$work/api.log" 2>&1 &
pids+=($!)
for _ in $(seq 100); do
	if curl -sf -o /dev/null "$api/w/api.php?action=query&meta=siteinfo&format=json"; then break; fi
	sleep 0.2
done

mkdir -p "$out/exchanges"
"$python" "$here/skin_corpus.py" --api "$api" --db "$url" --cli "$bin/triplespace" \
	--web "$bin/triplespace-web" --owner-password-file "$work/owner.pw" --out "$out"
