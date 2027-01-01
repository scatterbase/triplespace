#!/usr/bin/env bash
# The permission model's attack battery (09 §4–§5; 0056) against a server it sets up itself:
# a database loaded from the Librarybase sample fixture, an instance whose owner is Alice,
# the API, and then tools/acl_check.py — every leak, escalation or false denial it finds
# fails the run.
#
#   TRIPLESPACE_TEST_DATABASE_URL=postgres://… tools/acl_check.sh
#
# The server serves the site too (`--ui embedded`), so the battery's site probes read real pages.
# WEB=1 runs it against the split deployment instead (0057): the API with its site off, two
# `triplespace-web` replicas and an edge that sends the API's paths to the API and the rest
# to the replicas in turn (ui/e2e/edge.mjs), so every site probe goes through the web
# tier's response cache (0057 §8), on a replica that may have answered someone else a
# moment before. That needs `triplespace-web` built too, and Node.
# Needs `cargo build -p triplespace-cli -p triplespace-server` (BIN overrides target/debug),
# psql, and a Python with `requests` (PYTHON overrides python3; requirements-compat.txt has
# it). Everything the run creates lives in a temporary directory removed on exit.
# The server is given a dumps directory there, which the battery's `dumps` section writes
# into with `triplespace dump`, and the battery the instance's key file, with which its
# `tlog` section signs a checkpoint, and the database, which its `lag` section reads.
# AUDIT=1 audits the battery itself (`acl_check.py --audit`): it fails when a leak probe cannot be
# shown able to fail and tools/probe_silent.txt does not list it, or lists one that now can.
# AUDIT=write rewrites that list.
# SECTIONS limits the run (`SECTIONS=leaks,positive`; `acl_check.py --list` names them);
# KEEP_DB=1 leaves the database. BENCH=1 runs tools/hidden_set_bench.py on the same setup
# instead of the battery (BENCH_ARGS passes its options; build with --release and set
# BIN=target/release for figures worth recording).
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/.." && pwd)"
bin="${BIN:-$root/target/debug}"
python="${PYTHON:-python3}"
admin="${TRIPLESPACE_TEST_DATABASE_URL:?set TRIPLESPACE_TEST_DATABASE_URL}"
# The database is this run's own (`tsacl_p` and the process ID) unless DB names one, so that two
# runs on one server do not drop each other's.
db="${DB:-tsacl_p$$}"
url="${admin%/*}/$db"
port="${PORT:-18290}"
# Another copy of this script on the same port would have this one talk to that one's server.
if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
	echo "port $port is in use, by another run of this script perhaps: set PORT to move this one" >&2
	exit 1
fi
api="http://127.0.0.1:$port"
tenant=librarybase
fixture="${FIXTURE:-$root/docs/samples/librarybase/dump/librarybase-sample.xml.gz}"
work="$(mktemp -d)"
# The instance key, which signs the command line's changes to the tenant (08 §8.1).
export TRIPLESPACE_KEY_FILE="$work/k.key"
pids=()
cleanup() {
	status=$?
	for p in "${pids[@]}"; do kill "$p" 2>/dev/null || true; done
	if [ "$status" -ne 0 ] && [ -f "$work/api.log" ]; then
		echo "--- API log"
		tail -n 50 "$work/api.log"
		for f in "$work"/web-*.log; do
			[ -f "$f" ] && { echo "--- $(basename "$f")"; tail -n 20 "$f"; }
		done
	fi
	if [ -z "${KEEP_DB:-}" ]; then
		psql "$admin" -q -c "DROP DATABASE IF EXISTS $db WITH (FORCE)" >/dev/null 2>&1 || true
	fi
	rm -rf "$work"
	exit "$status"
}
trap cleanup EXIT

step() { printf '\n== %s\n' "$*"; }

step "database $db"
psql "$admin" -q -c "DROP DATABASE IF EXISTS $db WITH (FORCE)" -c "CREATE DATABASE $db" >/dev/null
export TRIPLESPACE_DATABASE_URL="$url"
echo 'acl-owner-secret-1234' >"$work/owner.pw"
"$bin/triplespace" instance create --farm-slug scatter --tenant $tenant --base https://librarybase.org \
	--key-file "$work/k.key" --provider internetdomains --adopt https://librarybase.org/ \
	--owner 7 --owner-name Alice --owner-password-file "$work/owner.pw" >/dev/null

# The battery registers seven accounts from one address. The registration challenge rises
# a bit for each (0087 §4), so at the default 20 bits the last ones take minutes, and the
# default limit is six a day. Permissions are under test, not proof-of-work: a cheap
# challenge that still rises (10 to 14 bits: thousands of hashes, milliseconds), and room
# for the roster. Both are tenant settings an instance may set for itself.
"$bin/triplespace" settings set --tenant $tenant challenge.bits 10 >/dev/null
"$bin/triplespace" settings set --tenant $tenant challenge.max_bits 14 >/dev/null
"$bin/triplespace" settings set --tenant $tenant account.creation_limit 20 >/dev/null

step "adopt $(basename "$fixture")"
"$bin/triplespace" adopt --tenant $tenant --dump "$fixture" \
	--source https://librarybase.org/ --version sample --frozen 2>&1 | tail -n 3

ui=embedded
listen="$port"
if [ -n "${WEB:-}" ]; then
	# The edge takes the battery's port; the API and the replicas sit after it.
	ui=off
	listen=$((port + 1))
fi
step "server on http://127.0.0.1:$listen (--ui $ui)"
"$bin/triplespace-server" --listen "127.0.0.1:$listen" --key-file "$work/k.key" --mode development \
	--dev-tenant $tenant --trusted-proxy 127.0.0.1 --ui "$ui" \
	--mail-transport log --mail-from noreply@acl.example --mail-log-dir "$work/mail" \
	--blob-dir "$work/blobs" --dumps-dir "$work/dumps" \
	>"$work/api.log" 2>&1 &
pids+=($!)
if [ -n "${WEB:-}" ]; then
	step "two web replicas and an edge on $api"
	for p in $((port + 2)) $((port + 3)); do
		"$bin/triplespace-web" --api "http://127.0.0.1:$listen" --listen "127.0.0.1:$p" \
			>"$work/web-$p.log" 2>&1 &
		pids+=($!)
	done
	"$bin/triplespace-web" routes --format json >"$work/routes.json"
	node "$root/ui/e2e/edge.mjs" "$port" "$work/routes.json" "http://127.0.0.1:$listen" \
		"http://127.0.0.1:$((port + 2))" "http://127.0.0.1:$((port + 3))" &
	pids+=($!)
fi
ready() {
	curl -sf -o /dev/null "$api/w/api.php?action=query&meta=siteinfo&format=json" &&
		curl -sf -o /dev/null "$api/wiki/Special:SpecialPages"
}
for _ in $(seq 100); do
	if ready; then break; fi
	sleep 0.2
done
ready || {
	echo "server did not come up"
	exit 1
}

export HOME="$work/home"
mkdir -p "$HOME"
if [ -n "${BENCH:-}" ]; then
	step "hidden-set benchmark"
	# shellcheck disable=SC2086
	"$python" "$here/hidden_set_bench.py" --api "$api" --owner-password-file "$work/owner.pw" \
		--db "$url" ${BENCH_ARGS:-}
	exit 0
fi
write=()
if [ "${AUDIT:-}" = write ]; then write=(--write-known); fi
step "attack battery${AUDIT:+, audited}"
"$python" "$here/acl_check.py" --api "$api" --tenant $tenant --owner-password-file "$work/owner.pw" \
	--cli "$bin/triplespace" --db "$url" --mail-dir "$work/mail" --dumps-dir "$work/dumps" \
	--key-file "$work/k.key" ${WEB:+--replicas 2} ${SECTIONS:+--sections "$SECTIONS"} \
	${AUDIT:+--audit --known "$here/probe_silent.txt"} "${write[@]}"
