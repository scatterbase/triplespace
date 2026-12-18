#!/usr/bin/env bash
# The end-to-end suite (web-frontend plan §7, Phase 1): a database loaded from the server's
# test fixtures, the API with its site off, two web replicas, and an edge that splits the
# paths and alternates the replicas; then Playwright, with JavaScript off, and axe.
#
#   TRIPLESPACE_TEST_DATABASE_URL=postgres://… ui/e2e/run.sh [playwright args]
#
# Needs the binaries built (`cargo build -p triplespace-cli -p triplespace-server
# -p triplespace-web`; BIN overrides target/debug) and `ui/dist` built before them.
#
# `E2E_WORK` names the working directory and keeps it, with `api.log` and `web-*.log`.
# `E2E_PORT` moves the suite's ports, the edge's (18100 by default) and the others after
# it, and `E2E_DB` names its database (`tse2e_p` and the process ID otherwise), so that two
# runs can share a machine.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
bin="${BIN:-$root/target/debug}"
admin="${TRIPLESPACE_TEST_DATABASE_URL:?set TRIPLESPACE_TEST_DATABASE_URL}"
# The database is this run's own (`tse2e_p` and the process ID) unless E2E_DB names one, so that two
# runs on one server do not drop each other's.
db="${E2E_DB:-tse2e_p$$}"
edge="${E2E_PORT:-18100}"
# Another copy of this script on the same port would have this one talk to that one's server.
if (exec 3<>"/dev/tcp/127.0.0.1/$edge") 2>/dev/null; then
	echo "port $edge is in use, by another run of this script perhaps: set E2E_PORT to move this one" >&2
	exit 1
fi
api_port=$((edge + 80))
wiki_port=$((edge + 90))
url="${admin%/*}/$db"
work="${E2E_WORK:-$(mktemp -d)}"
# The instance key, which signs the command line's changes to the tenant (08 §8.1).
export TRIPLESPACE_KEY_FILE="$work/k.key"
mkdir -p "$work"
pids=()
cleanup() {
	for p in "${pids[@]}"; do kill "$p" 2>/dev/null || true; done
	[ -n "${E2E_WORK:-}" ] || rm -rf "$work"
}
trap cleanup EXIT

psql "$admin" -q -c "DROP DATABASE IF EXISTS $db WITH (FORCE)" -c "CREATE DATABASE $db" >/dev/null
fixtures="$root/crates/triplespace-server/tests/fixtures"
echo 'e2e-owner-secret-1234' > "$work/owner.pw"
export TRIPLESPACE_DATABASE_URL="$url"
"$bin/triplespace" instance create --farm-slug scatter --tenant librarybase --base https://librarybase.org \
	--key-file "$work/k.key" --provider internetdomains --adopt https://librarybase.org/ \
	--owner 7 --owner-name Alice --owner-password-file "$work/owner.pw" >/dev/null
# The specs register accounts, and the browser solves the challenge in JavaScript (0087
# §3): a cheap challenge that still rises, as tools/acl_check.sh sets, since what the suite
# tests is the form, not proof-of-work.
"$bin/triplespace" settings set --tenant librarybase challenge.bits 8 >/dev/null
"$bin/triplespace" settings set --tenant librarybase challenge.max_bits 10 >/dev/null
# A client credential for Wikimedia (ADR 0088 §3), so the login page offers it; its
# callback is registered as a prefix of the edge's, which the API sees as its base.
echo 'e2e-oauth-secret' > "$work/oauth.secret"
"$bin/triplespace" oauth-client set wikimedia-central --client-id e2e-client \
	--secret-file "$work/oauth.secret" --key-file "$work/k.key" \
	--callback http://127.0.0.1: >/dev/null
# The fixture's revisions are dated a day ago, to stay inside recent changes' 30-day window.
# Computed in Node, which the suite needs anyway: `date -d` is GNU's, and macOS's has none.
yesterday="$(node -e 'console.log(new Date(Date.now() - 864e5).toISOString().replace(/\.\d+Z$/, "Z"))')"
sed "s/2026-09-20T14:02:11Z/$yesterday/g" "$fixtures/site-entities.xml" > "$work/site-entities.xml"
"$bin/triplespace" adopt --tenant librarybase --dump "$work/site-entities.xml" \
	--source https://librarybase.org/ --version test --frozen --counters item=6,property=12 >/dev/null
# The wiki's own "note" (P12) is what a deprecated value's reason is written with (ADR 0003
# §4, §7), which group-shapes.spec.js edits.
"$bin/triplespace" role set --tenant librarybase --role deprecation-reason --property P12 >/dev/null
# A talk page from another wiki, with its history, converted comment by comment (ADR 0090):
# what discussion.spec.js reads imported posts from. Dora signs her two comments
# as DD, so their bylines say so.
"$bin/triplespace" import --tenant librarybase --file "$here/talk-export.xml" --source harbourwiki >"$work/import.log" 2>&1 || {
	echo "--- import log"; cat "$work/import.log"
	exit 1
}
# The same pages under other names, as a job of its own that jobs.spec.js reverts.
"$bin/triplespace" import --tenant librarybase --file "$here/revert-export.xml" --source quaywiki >>"$work/import.log" 2>&1 || {
	echo "--- import log"; cat "$work/import.log"
	exit 1
}
"$bin/triplespace" sync --provider internetdomains --dump "$fixtures/internetdomains.json" \
	--version 20261001 >/dev/null
# A load writes no activity rows for its records (ADR 0013 §5.5); the follower's records are
# the `sync` rows the history tab and recent changes show. So the follower then reads one
# upstream edit from a stand-in for the wiki's api.php (wiki.mjs), and stops.
node "$here/wiki.mjs" "$wiki_port" "$fixtures/internetdomains.json" &
wiki=$!
pids+=($wiki)
for _ in $(seq 50); do
	if curl -sf -o /dev/null "http://127.0.0.1:$wiki_port/w/api.php?action=query&meta=siteinfo"; then break; fi
	sleep 0.2
done
"$bin/triplespace" follow --provider internetdomains --api "http://127.0.0.1:$wiki_port/w/api.php" \
	--once --anonymous --key-file "$work/k.key" >"$work/follow.log" 2>&1 || {
	echo "--- follow log"; cat "$work/follow.log"
	exit 1
}
kill "$wiki" 2>/dev/null || true

"$bin/triplespace-server" --listen "127.0.0.1:$api_port" --key-file "$work/k.key" --mode development \
	--dev-tenant librarybase --trusted-proxy 127.0.0.1 --ui off >"$work/api.log" 2>&1 &
pids+=($!)
# The worker, for what the site queues: a job's revert (ADR 0104 §3) and the projections a
# statement or a role binding asks for (ADR 0116 §5).
"$bin/triplespace" worker run --workers 1 --idle-ms 200 >"$work/worker.log" 2>&1 &
pids+=($!)
for port in $((edge + 81)) $((edge + 82)); do
	# Health, readiness and metrics on a listener of their own, two ports up (0057 §11).
	"$bin/triplespace-web" --api "http://127.0.0.1:$api_port" --listen "127.0.0.1:$port" \
		--admin-listen "127.0.0.1:$((port + 2))" >"$work/web-$port.log" 2>&1 &
	pids+=($!)
done
"$bin/triplespace-web" routes --format json >"$work/routes.json"
node "$here/edge.mjs" "$edge" "$work/routes.json" "http://127.0.0.1:$api_port" \
	"http://127.0.0.1:$((edge + 81))" "http://127.0.0.1:$((edge + 82))" &
pids+=($!)

for _ in $(seq 50); do
	if curl -sf -o /dev/null "http://127.0.0.1:$edge/wiki/Main_Page"; then break; fi
	sleep 0.2
done

cd "$here/.."
E2E_BIN="$bin" E2E_ADMIN="http://127.0.0.1:$((edge + 83))" E2E_ADMIN_2="http://127.0.0.1:$((edge + 84))" E2E_BASE="http://127.0.0.1:$edge" E2E_OWNER_PASSWORD="$(cat "$work/owner.pw")" npx playwright test "$@" || {
	status=$?
	echo "--- API log"; tail -n 50 "$work/api.log"
	exit $status
}
